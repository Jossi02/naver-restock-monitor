"""Offline checks. No Modal API, storefront or messenger is contacted."""

import importlib
import json
import os
import sqlite3
import subprocess
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import Mock, patch

with patch.dict(os.environ, RESTOCK_LIMITS_CONFIRMED="yes", RESTOCK_MODE="smoke"):
    from deploy import modal_job as job

STORES = '[{"slug":"fixture","channel_id":"A","products":[{"name":"A","id":"1"}]}]'
ENV = {
    "RESTOCK_STORES_JSON": STORES,
    "DISCORD_WEBHOOK_URL": "https://discord.com/api/webhooks/123/fixture",
}


class ModalJobTests(unittest.TestCase):
    def setUp(self):
        self.state = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.volume = Mock()
        self.enterContext(patch.dict(os.environ, ENV))

    def test_deploy_requires_cost_and_access_confirmation(self):
        with patch.dict(os.environ, clear=True):
            with self.assertRaisesRegex(RuntimeError, "지출"):
                job.mode()
            os.environ["RESTOCK_LIMITS_CONFIRMED"] = "yes"
            self.assertEqual(job.mode(), "smoke")
            os.environ["RESTOCK_MODE"] = "scheduled"
            with self.assertRaisesRegex(RuntimeError, "권한"):
                job.mode()
            os.environ["RESTOCK_ACCESS_CONFIRMED"] = "yes"
            self.assertEqual(job.mode(), "scheduled")

    def test_scheduled_definition(self):
        with patch.dict(
            os.environ,
            RESTOCK_LIMITS_CONFIRMED="yes",
            RESTOCK_ACCESS_CONFIRMED="yes",
            RESTOCK_MODE="scheduled",
        ):
            module = importlib.reload(job)
            self.assertEqual(module.app.name, "restock-scheduled")
            self.assertEqual(module.CRON, "*/10 * * * *")
            self.assertEqual(module.resources["max_containers"], 1)
            self.assertEqual(module.resources["min_containers"], 0)
            self.assertEqual(module.resources["retries"], 0)
            self.assertTrue(module.resources["single_use_containers"])
            self.assertEqual(module.resources["timeout"], 180)

    def test_only_inventory_is_configurable(self):
        settings = job.config()
        self.assertEqual(settings["database"], "monitor.sqlite")
        self.assertEqual(settings["stores"], json.loads(STORES))
        self.assertEqual(settings["monitor"], {"headless": False, "page_options": True})
        self.assertNotIn("webhooks", json.dumps(settings))
        for invalid in ["", "[]", '{"monitor":{"headless":true}}']:
            with (
                patch.dict(os.environ, RESTOCK_STORES_JSON=invalid),
                self.assertRaises(ValueError),
            ):
                job.config()

    @patch("deploy.modal_job.shutil.chown")
    @patch("deploy.modal_job.subprocess.Popen")
    def test_process_environment(self, start, chown):
        with patch.dict(
            os.environ,
            CHROME_BINARY="chrome",
            CHROMEDRIVER_PATH="driver",
            MODAL_TOKEN_SECRET="sensitive",
        ):
            for smoke in (True, False):
                job.run_browser(self.state, smoke=smoke)
                args = start.call_args.args[0]
                options = start.call_args.kwargs
                self.assertEqual(args[0], "xvfb-run")
                self.assertEqual(options["user"], "restock")
                self.assertNotIn("MODAL_TOKEN_SECRET", options["env"])
                self.assertNotIn("RESTOCK_STORES_JSON", options["env"])
                self.assertEqual("DISCORD_WEBHOOK_URL" in options["env"], not smoke)
                self.assertIn(job.SMOKE if smoke else "--scheduled", args)

    @patch("deploy.modal_job.run_browser")
    def test_interruption_or_corruption_prevents_replay(self, run):
        run.side_effect = subprocess.TimeoutExpired("test", 130)
        with self.assertRaises(subprocess.TimeoutExpired):
            job.tick(self.volume, self.state)
        with self.assertRaisesRegex(RuntimeError, "중단"):
            job.tick(self.volume, self.state)
        (self.state / "running").unlink()
        (self.state / "monitor.sqlite").write_bytes(b"corrupt")
        with self.assertRaises(sqlite3.DatabaseError):
            job.tick(self.volume, self.state)
        run.assert_called_once()

    @patch("deploy.modal_job.run_browser")
    def test_volume_commit_must_succeed_before_browser(self, run):
        self.volume.commit.side_effect = OSError("volume unavailable")
        with self.assertRaises(OSError):
            job.tick(self.volume, self.state)
        run.assert_not_called()

    def test_checkpoint_includes_unmerged_wal(self):
        local = self.state / "active.sqlite"
        with closing(sqlite3.connect(local)) as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("CREATE TABLE pause(until_ms INTEGER)")
            db.execute("INSERT INTO pause VALUES(123456)")
            db.commit()
            self.assertTrue((self.state / "active.sqlite-wal").exists())
            job.checkpoint(local, self.state)
        with closing(sqlite3.connect(self.state / "monitor.sqlite")) as saved:
            self.assertEqual(saved.execute("SELECT * FROM pause").fetchone(), (123456,))

    @patch("deploy.modal_job.run_browser")
    def test_recovery_after_error_and_duplicate_slot(self, run):
        def limited(work, *, smoke):
            with closing(sqlite3.connect(work / "monitor.sqlite")) as db:
                db.execute("CREATE TABLE pause(until_ms INTEGER)")
                db.execute("INSERT INTO pause VALUES(123456)")
                db.commit()
            return 1

        def following(work, *, smoke):
            with closing(sqlite3.connect(work / "monitor.sqlite")) as db:
                self.assertEqual(
                    db.execute("SELECT * FROM pause").fetchone(), (123456,)
                )
            return 0

        run.side_effect = limited
        with patch("time.time", return_value=600):
            with self.assertRaisesRegex(RuntimeError, "exit 1"):
                job.tick(self.volume, self.state)
            self.assertEqual(job.tick(self.volume, self.state), "already checked")
        run.side_effect = following
        with patch("time.time", return_value=1200):
            self.assertEqual(job.tick(self.volume, self.state), "finished")
        self.assertEqual(run.call_count, 2)
        self.assertEqual(self.volume.reload.call_count, 3)

    @unittest.skipUnless(os.getenv("RESTOCK_TEST_BIN"), "requires compiled Rust CLI")
    def test_rust_cli_skips_browser_during_saved_cooldown(self):
        binary = Path(os.environ["RESTOCK_TEST_BIN"]).resolve()
        with closing(sqlite3.connect(self.state / "monitor.sqlite")) as db:
            db.execute("CREATE TABLE pause(scope TEXT PRIMARY KEY,until_ms INTEGER)")
            db.execute("INSERT INTO pause VALUES('stock',4102444800000)")
            db.commit()
        with patch.dict(os.environ, CHROMEDRIVER_PATH="must-not-launch"):
            (self.state / "config.yaml").write_text(json.dumps(job.config()))
            for flag, code in [
                ("--check-config", 0),
                ("--scheduled", 0),
                ("--once", 1),
            ]:
                res = subprocess.run(
                    [binary, flag],
                    cwd=self.state,
                    capture_output=True,
                    timeout=12,
                )
                self.assertEqual(res.returncode, code, res)
                if flag != "--check-config":
                    self.assertIn("조회 대기".encode(), res.stdout + res.stderr)

"""Headed Chrome on Modal. See deploy/Modal.md before starting either mode."""

import json
import os
import shutil
import signal
import sqlite3
import subprocess
import tempfile
import time
from contextlib import closing
from pathlib import Path

import modal

ROOT = Path(__file__).resolve().parents[1]
STATE = Path("/state")
CRON = "*/10 * * * *"
SMOKE = "browser::replay::headed_page_restock"
NOTIFIERS = ("DISCORD_WEBHOOK_URL", "TELEGRAM_BOT_TOKEN", "TELEGRAM_CHAT_ID")


def mode():
    # The Starter SDK cannot set or attest to the workspace's billing controls.
    if os.getenv("RESTOCK_LIMITS_CONFIRMED") != "yes":
        raise RuntimeError("먼저 Modal 사용량 예산과 실제 지출 한도를 확인하세요.")
    selected = os.getenv("RESTOCK_MODE", "smoke")
    if selected == "scheduled" and os.getenv("RESTOCK_ACCESS_CONFIRMED") != "yes":
        raise RuntimeError("예약 실행에는 상품 자동 조회 권한이 필요합니다.")
    if selected not in {"smoke", "scheduled"}:
        raise ValueError("RESTOCK_MODE must be smoke or scheduled")
    return selected


def config():
    # Accept inventory only. Paths, Chrome mode and cooldowns are not user inputs.
    try:
        stores = json.loads(os.environ["RESTOCK_STORES_JSON"])
    except (KeyError, ValueError):
        raise ValueError("RESTOCK_STORES_JSON 설정 오류") from None
    if not isinstance(stores, list) or not stores:
        raise ValueError("스토어 목록이 필요합니다.")
    return {
        "stores": stores,
        "monitor": {"headless": False, "page_options": True},
        "notifications": {
            "discord_enabled": bool(os.getenv("DISCORD_WEBHOOK_URL")),
            "telegram_enabled": bool(os.getenv("TELEGRAM_BOT_TOKEN")),
        },
        "database": "monitor.sqlite",
    }


def run_browser(work, *, smoke):
    # Keep Modal credentials, the product list and the mounted volume out of Chrome.
    env = {
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "HOME": str(work),
        "LANG": "C.UTF-8",
        "CHROME_BINARY": os.environ["CHROME_BINARY"],
        "CHROMEDRIVER_PATH": os.environ["CHROMEDRIVER_PATH"],
    }
    if smoke:
        args = ["replay", SMOKE, "--exact", "--ignored", "--nocapture"]
    else:
        env.update({k: os.environ[k] for k in NOTIFIERS if os.getenv(k)})
        args = ["restock-v2", "--scheduled", "--config", "config.yaml"]
    # Run Chrome as a non-root user with its normal sandbox. No visible display.
    for path in [work, *work.iterdir()]:
        shutil.chown(path, user="restock", group="restock")
    with subprocess.Popen(
        ["xvfb-run", "-a", "-s", "-screen 0 1280x800x24 -nolisten tcp", *args],
        cwd=work,
        env=env,
        user="restock",
        group="restock",
        extra_groups=[],
        start_new_session=True,
    ) as process:
        try:
            return process.wait(timeout=130)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
            raise


def check_db(connection):
    if connection.execute("PRAGMA quick_check").fetchone() != ("ok",):
        raise RuntimeError("SQLite integrity check failed")


def checkpoint(local, state):
    # SQLite WAL and file locking belong on local disk, never on a shared Volume.
    with closing(sqlite3.connect(local)) as db:
        check_db(db)
        with closing(sqlite3.connect(local.with_suffix(".backup"))) as backup:
            db.backup(backup)
            backup.execute("PRAGMA journal_mode=DELETE")
            check_db(backup)
    staging = state / "monitor.next"
    shutil.copyfile(local.with_suffix(".backup"), staging)
    staging.replace(state / "monitor.sqlite")


def tick(volume, state):
    settings = config()
    volume.reload()
    slot = int(time.time()) // 600
    running, last = state / "running", state / "last"
    if running.exists():
        raise RuntimeError("이전 작업이 중단됐습니다. 상태를 확인하세요.")
    if last.exists() and int(last.read_text()) >= slot:
        return "already checked"
    snapshot = state / "monitor.sqlite"
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        local = work / "monitor.sqlite"
        if snapshot.exists():
            shutil.copyfile(snapshot, local)
            if local.stat().st_size == 0:
                raise RuntimeError("empty snapshot")
            with closing(sqlite3.connect(local)) as db:
                check_db(db)
        elif last.exists():
            raise RuntimeError("missing snapshot")
        (work / "config.yaml").write_text(
            json.dumps(settings, ensure_ascii=False), encoding="utf-8"
        )
        # Reserve before outbound effects. On interruption, stop rather than replay
        # a possibly delivered alert or forget a newly observed Retry-After.
        running.write_text(str(slot))
        volume.commit()
        result = run_browser(work, smoke=False)
        if local.exists():
            checkpoint(local, state)
            volume.commit()
            running.replace(last)
        else:
            running.unlink()
            if result == 0:
                raise RuntimeError("monitor did not write state")
        volume.commit()
        if result != 0:
            raise RuntimeError(f"monitor failed (exit {result})")
    return "finished"


# Locally require explicit confirmation *before* starting an image build.
# On Modal only the chosen mode is needed to reconstruct the decorated function.
selected = mode() if modal.is_local() else os.environ["RESTOCK_MODE"]
app = modal.App("restock-" + selected)
image = modal.Image.from_dockerfile(
    ROOT / "deploy/Modal.Dockerfile",
    context_dir=ROOT,
    ignore=~modal.FilePatternMatcher(
        "config.example.yaml",
        "rust/Cargo.toml",
        "rust/Cargo.lock",
        "rust/build.rs",
        "rust/src/**/*.rs",
        "rust/src/**/*.js",
    ),
    platform="linux/amd64",
)
resources = dict(
    image=image,
    env={"RESTOCK_MODE": selected},
    cpu=(0.5, 1.0),
    memory=(1024, 2048),
    timeout=180,
    startup_timeout=120,
    min_containers=0,
    max_containers=1,
    single_use_containers=True,
    retries=0,
)

if selected == "smoke":

    @app.function(**resources, block_network=True)
    def smoke():
        with tempfile.TemporaryDirectory() as tmp:
            if run_browser(Path(tmp), smoke=True):
                raise RuntimeError("headed Chrome replay failed")

else:
    volume = modal.Volume.from_name("restock-state", create_if_missing=True)

    @app.function(
        **resources,
        schedule=modal.Cron(CRON),
        volumes={STATE: volume},
        secrets=[
            modal.Secret.from_name(
                "restock-settings", required_keys=["RESTOCK_STORES_JSON"]
            )
        ],
    )
    def monitor():
        return tick(volume, STATE)

"""Compare local, warm-browser polling cycles. Never contacts a store or notifier."""

import json
import os
import re
import statistics
import subprocess
import tempfile
import threading
import time
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from naver_restock_monitor.config import load_config
from naver_restock_monitor.monitor import RestockMonitor
from naver_restock_monitor.notifiers import NotificationDispatcher
from naver_restock_monitor.state_store import JsonStateStore
from naver_restock_monitor.stock_client import (
    SeleniumStockClient,
    default_driver_factory,
)

ROOT = Path(__file__).resolve().parents[1]
COUNT, ROUNDS = 12, 7
DELAY = 0.080


class Fixture(ThreadingHTTPServer):
    def reset(self, mode):
        self.mode = mode
        self.lock = threading.Lock()
        self.seen = Counter()
        self.active = self.peak = 0


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path.startswith("/fixture/products/"):
            number = int(self.path.rsplit("/", 1)[1])
            paths = {1: [("A", 1), ("B", 99)], 3: [("A", 3), ("B", 3)]}
            urls = [
                f"/n/v2/channels/{channel}/products/{n}?withWindow=false"
                for channel, n in paths.get(number, [])
            ]
            state = {
                "product": {
                    "A": {
                        "id": number if number in (2, 5) else 999,
                        "channel": {"channelUid": "B"},
                    }
                }
            }
            page = (
                '<!doctype html><meta charset="utf-8">'
                '<meta property="og:title" content="테스트 상품">'
                f"<script>window.__PRELOADED_STATE__={json.dumps(state)};"
                f"window.ready=Promise.all({json.dumps(urls)}.map(u=>fetch(u)"
                ".then(r=>r.text())));</script>"
            )
            self.respond(200, page.encode(), "text/html")
            return
        match = re.fullmatch(
            r"/n/v2/channels/([AB])/products/(\d+)\?withWindow=false", self.path
        )
        if not match:
            self.respond(200, b"<!doctype html>", "text/html")
            return
        store, number = match.groups()
        number = int(number)
        fixture = self.server
        with fixture.lock:
            fixture.seen[store, number] += 1
            fixture.active += 1
            fixture.peak = max(fixture.peak, fixture.active)
        status = 200
        if fixture.mode == "limits":
            status = 429 if store == "B" else 503 if number == 3 else 200
        if fixture.mode == "discover" and number == 5:
            status = 429
        sold = number % 2 == 0
        body = json.dumps(
            {"soldout": sold, "productStatusType": "OUTOFSTOCK" if sold else "SALE"}
        ).encode()
        # Force out-of-order completion within a group of three.
        time.sleep(DELAY + ((3 - number) % 3) * 0.005)
        with fixture.lock:
            fixture.active -= 1
        self.respond(status, body, "application/json")

    def respond(self, code, body, content_type):
        self.send_response(code)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if code == 429:
            self.send_header("Retry-After", "3600")
        self.end_headers()
        self.wfile.write(body)


def write_config(path, count, concurrency, *, limits=False):
    data = {
        "store": {"slug": "fixture", "channel_id": "A"},
        "products": [{"id": str(i), "name": f"item{i}"} for i in range(1, count + 1)],
        "monitor": {
            "concurrency": concurrency,
            "headless": True,
            "between_products_min_seconds": 0,
            "between_products_max_seconds": 0,
            "session_setup_wait_seconds": 0,
        },
        "notifications": {"discord_enabled": True},
    }
    if limits:
        first = data.pop("store")
        products = data.pop("products")
        data["stores"] = [
            {**first, "products": [products[0], products[2]]},
            {
                "slug": "second",
                "channel_id": "B",
                "products": [
                    {
                        "name": "same ID",
                        "url": "https://brand.naver.com/second/products/1",
                    },
                    *products[3:],
                ],
            },
        ]
    path.write_text(json.dumps(data), encoding="utf-8")


def python_cycles(path, port):
    config = load_config(path)
    client = SeleniumStockClient(config.store, config.monitor, config.products[0])
    monitor = RestockMonitor(
        config,
        client,
        NotificationDispatcher([], config.notifications),
        JsonStateStore(config.state_file),
    )
    driver = default_driver_factory(config.monitor)
    try:
        driver.get(f"http://127.0.0.1:{port}/")
        # Replace only the initial navigation so the production fetch uses loopback.
        client._driver = driver
        samples = []
        for i in range(ROUNDS + 1):
            start = time.perf_counter()
            result = monitor.run_cycle()
            elapsed = (time.perf_counter() - start) * 1000
            assert result.confirmed == COUNT
            if i:
                samples.append(round(elapsed, 3))
        return samples
    finally:
        driver.quit()


def rust_cycles(path, port, mode):
    run = subprocess.run(
        [
            "cargo",
            "test",
            "--locked",
            "--release",
            "local_benchmark",
            "--",
            "--ignored",
            "--nocapture",
        ],
        cwd=ROOT,
        text=True,
        encoding="utf-8",
        capture_output=True,
        env=dict(
            os.environ,
            RESTOCK_TEST_CONFIG=str(path),
            RESTOCK_TEST_MODE=mode,
            RESTOCK_TEST_ROUNDS=str(ROUNDS),
            RESTOCK_TEST_PORT=str(port),
        ),
    )
    if run.returncode or "1 passed" not in run.stdout:
        raise RuntimeError(run.stdout + run.stderr)
    return [float(x) for x in re.findall(r"CYCLE_MS ([\d.]+)", run.stdout)]


def compare(server, path):
    write_config(path, 1000, 1)
    assert len(load_config(path).products) == 1000
    print("Python accepted 1000 products (config only)", flush=True)
    for mode, cap in [
        ("python", 1),
        ("rust", 1),
        ("rust", 3),
        ("rust", 4),
        ("limits", 3),
    ]:
        server.reset(mode)
        write_config(path, COUNT, cap, limits=mode == "limits")
        if mode == "python":
            times = python_cycles(path, server.server_port)
        else:
            times = rust_cycles(path, server.server_port, mode)
        assert server.peak == cap, (mode, server.peak)
        if mode == "limits":
            assert server.seen == Counter([("A", 1), ("B", 1), ("A", 3)]), server.seen
            print("429 stopped later batches and 503 retry; peak=3")
            continue
        expected = Counter({("A", i): ROUNDS + 1 for i in range(1, COUNT + 1)})
        assert server.seen == expected, server.seen
        assert len(times) == ROUNDS
        print(
            f"{mode} peak={server.peak} median={statistics.median(times):.1f} ms"
            f" samples={times}",
            flush=True,
        )

    server.reset("discover")
    write_config(path, COUNT, 3)
    rust_cycles(path, server.server_port, "discover")
    assert server.seen == Counter(
        {("A", 1): 2, ("B", 99): 1, ("B", 2): 1, ("A", 3): 1, ("B", 3): 1, ("B", 5): 1}
    ), server.seen
    print("URL discovery, metadata, ambiguous/missing channel and 429 passed")


def main():
    os.environ["DISCORD_WEBHOOK_URL"] = "https://discord.com/api/webhooks/123/fixture"
    os.environ["NO_PROXY"] = "127.0.0.1,localhost"
    with tempfile.TemporaryDirectory() as tmp, Fixture(("127.0.0.1", 0), Handler) as s:
        thread = threading.Thread(target=s.serve_forever, daemon=True)
        thread.start()
        try:
            compare(s, Path(tmp) / "config.yaml")
        finally:
            s.shutdown()
            thread.join()


if __name__ == "__main__":
    main()

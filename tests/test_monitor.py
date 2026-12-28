from __future__ import annotations

import json
import logging
import threading
from datetime import datetime, timedelta
from pathlib import Path
from unittest.mock import patch
from zoneinfo import ZoneInfo

import pytest

from naver_restock_monitor.models import (
    Alert,
    FetchErrorKind,
    FetchResult,
    MonitorSettings,
    NotificationSettings,
    PendingAlert,
    ProductState,
    StateSnapshot,
    StockState,
)
from naver_restock_monitor.monitor import (
    CooldownActiveError,
    RestockMonitor,
    apply_observation,
)
from naver_restock_monitor.notifiers import NotificationDispatcher, NotificationError
from naver_restock_monitor.state_store import JsonStateStore

from .helpers import make_config

NOW = datetime(2026, 1, 1, 12, 0, tzinfo=ZoneInfo("Asia/Seoul"))


class FakeNotifier:
    def __init__(
        self,
        outcomes: list[Exception | None] | None = None,
        *,
        name: str = "discord",
    ) -> None:
        self.name = name
        self.outcomes = list(outcomes or [None])
        self.sent: list[Alert] = []
        self.closed = False

    def send(self, alert: Alert) -> None:
        self.sent.append(alert)
        outcome = self.outcomes.pop(0) if self.outcomes else None
        if outcome is not None:
            raise outcome

    def close(self) -> None:
        self.closed = True


class UnusedClient:
    def start(self) -> None: ...

    def restart(self) -> None: ...

    def close(self) -> None: ...

    def fetch(self, _product_id: str) -> FetchResult:
        raise AssertionError("not used")


class SequenceClient:
    def __init__(self, results: dict[str, FetchResult]) -> None:
        self.results = results
        self.closed = False
        self.start_count = 0

    def start(self) -> None:
        self.start_count += 1

    def restart(self) -> None: ...

    def close(self) -> None:
        self.closed = True

    def fetch(self, product_id: str) -> FetchResult:
        return self.results[product_id]


def make_monitor(
    path: Path,
    *notifiers: FakeNotifier,
    notify_initial: bool = False,
    settings: NotificationSettings | None = None,
    current_time: datetime = NOW,
) -> RestockMonitor:
    config = make_config(
        path,
        notify_initial=notify_initial,
        notifications=settings,
    )
    dispatcher = NotificationDispatcher(
        notifiers, config.notifications, sleep=lambda _seconds: None
    )
    return RestockMonitor(
        config,
        UnusedClient(),
        dispatcher,
        JsonStateStore(config.state_file),
        now=lambda: current_time,
    )


def observe(monitor: RestockMonitor, state: StockState) -> bool:
    return monitor.process_observation(
        monitor.config.products[0], FetchResult(state, "test"), NOW
    )


def observe_at(monitor: RestockMonitor, state: StockState, now: datetime) -> bool:
    return monitor.process_observation(
        monitor.config.products[0], FetchResult(state, "test"), now
    )


def test_default_settings_alert_each_genuine_restock_transition() -> None:
    settings = MonitorSettings()
    state = ProductState()
    assert (
        apply_observation(
            state,
            StockState.OUT_OF_STOCK,
            NOW,
            notify_initial_in_stock=settings.notify_initial_in_stock,
        )
        is False
    )
    assert (
        apply_observation(
            state,
            StockState.IN_STOCK,
            NOW + timedelta(seconds=1),
            notify_initial_in_stock=settings.notify_initial_in_stock,
        )
        is True
    )
    assert (
        apply_observation(
            state,
            StockState.OUT_OF_STOCK,
            NOW + timedelta(minutes=2),
            notify_initial_in_stock=settings.notify_initial_in_stock,
        )
        is False
    )
    assert (
        apply_observation(
            state,
            StockState.IN_STOCK,
            NOW + timedelta(minutes=2, seconds=1),
            notify_initial_in_stock=settings.notify_initial_in_stock,
        )
        is True
    )


def test_out_of_stock_to_in_stock_alerts_once(tmp_path: Path) -> None:
    notifier = FakeNotifier([None])
    monitor = make_monitor(tmp_path, notifier)
    assert observe(monitor, StockState.OUT_OF_STOCK) is False
    assert observe(monitor, StockState.IN_STOCK) is True
    assert observe(monitor, StockState.IN_STOCK) is False
    assert len(notifier.sent) == 1


def test_in_stock_to_in_stock_has_no_duplicate(tmp_path: Path) -> None:
    notifier = FakeNotifier()
    monitor = make_monitor(tmp_path, notifier)
    observe(monitor, StockState.IN_STOCK)
    observe(monitor, StockState.IN_STOCK)
    assert notifier.sent == []


def test_unknown_preserves_confirmed_out_of_stock(tmp_path: Path) -> None:
    notifier = FakeNotifier([None])
    monitor = make_monitor(tmp_path, notifier)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.UNKNOWN)
    state = monitor.snapshot.products["123"]
    assert state.confirmed_state is StockState.OUT_OF_STOCK
    assert observe(monitor, StockState.IN_STOCK) is True
    assert len(notifier.sent) == 1


def test_initial_in_stock_is_configurable(tmp_path: Path) -> None:
    silent = FakeNotifier()
    assert observe(make_monitor(tmp_path / "off", silent), StockState.IN_STOCK) is False
    enabled = FakeNotifier([None])
    assert (
        observe(
            make_monitor(tmp_path / "on", enabled, notify_initial=True),
            StockState.IN_STOCK,
        )
        is True
    )
    assert len(enabled.sent) == 1


def test_notification_retries_then_succeeds(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    settings = NotificationSettings(
        discord_enabled=True,
        max_immediate_attempts=3,
        max_total_attempts=5,
    )
    notifier = FakeNotifier([NotificationError("temporary"), None])
    monitor = make_monitor(tmp_path, notifier, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.IN_STOCK)
    assert len(notifier.sent) == 2
    assert monitor.snapshot.pending == {}
    assert "최종 실패" not in caplog.text


@pytest.mark.parametrize("attempts", [1, 3])
@pytest.mark.parametrize("level", [logging.WARNING, logging.ERROR])
def test_exhausted_immediate_attempts_log_final_failure_once_per_channel(
    tmp_path: Path, caplog: pytest.LogCaptureFixture, attempts: int, level: int
) -> None:
    settings = NotificationSettings(
        discord_enabled=True,
        telegram_enabled=True,
        max_immediate_attempts=attempts,
        max_total_attempts=attempts,
    )
    discord, telegram = (
        FakeNotifier(
            [NotificationError("private detail") for _ in range(attempts)], name=name
        )
        for name in ("discord", "telegram")
    )
    monitor = make_monitor(tmp_path, discord, telegram, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    with caplog.at_level(level):
        observe(monitor, StockState.IN_STOCK)

    assert len(discord.sent) == len(telegram.sent) == attempts
    assert monitor.snapshot.pending == monitor.store.load().pending == {}
    assert [record.levelno for record in caplog.records] == [logging.ERROR] * 2
    assert sorted(caplog.messages) == [
        f"알림 최종 실패: 테스트 상품 ({channel}, 총 {attempts}회)"
        for channel in ("discord", "telegram")
    ]


def test_non_retryable_notification_failure_is_not_pending(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    settings = NotificationSettings(
        discord_enabled=True,
        max_immediate_attempts=3,
        max_total_attempts=5,
    )
    notifier = FakeNotifier([NotificationError("permanent", retryable=False)])
    monitor = make_monitor(tmp_path, notifier, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.IN_STOCK)
    assert len(notifier.sent) == 1
    assert monitor.snapshot.pending == {}
    assert [record.levelno for record in caplog.records] == [logging.ERROR]
    assert "영구 실패" in caplog.text
    assert "최종 실패" not in caplog.text


def test_provider_retry_after_schedules_pending_at_least_120_seconds(
    tmp_path: Path,
) -> None:
    settings = NotificationSettings(
        discord_enabled=True,
        max_immediate_attempts=3,
        max_total_attempts=5,
    )
    notifier = FakeNotifier(
        [NotificationError("rate limited", retry_after_seconds=120)]
    )
    handled_at = NOW + timedelta(seconds=10)
    monitor = make_monitor(
        tmp_path,
        notifier,
        settings=settings,
        current_time=handled_at,
    )
    observe_at(monitor, StockState.OUT_OF_STOCK, NOW)
    observe_at(monitor, StockState.IN_STOCK, NOW + timedelta(seconds=1))
    retry_at = datetime.fromisoformat(
        monitor.snapshot.pending["123"].channel_next_attempt_at["discord"]
    )
    assert retry_at >= handled_at + timedelta(seconds=120)


def test_latest_restock_supersedes_existing_pending_for_same_product(
    tmp_path: Path,
) -> None:
    settings = NotificationSettings(
        discord_enabled=True,
        telegram_enabled=True,
        max_immediate_attempts=1,
        max_total_attempts=3,
    )
    config = make_config(tmp_path, notifications=settings)
    discord = FakeNotifier(
        [NotificationError("old discord failure"), None], name="discord"
    )
    telegram = FakeNotifier(
        [None, NotificationError("latest telegram failure")], name="telegram"
    )
    monitor = RestockMonitor(
        config,
        UnusedClient(),
        NotificationDispatcher(
            [discord, telegram], config.notifications, sleep=lambda _seconds: None
        ),
        JsonStateStore(config.state_file),
        now=lambda: NOW,
    )

    observe_at(monitor, StockState.OUT_OF_STOCK, NOW)
    observe_at(monitor, StockState.IN_STOCK, NOW + timedelta(seconds=1))
    first_occurred_at = monitor.snapshot.pending["123"].occurred_at
    observe_at(monitor, StockState.OUT_OF_STOCK, NOW + timedelta(minutes=2))
    observe_at(
        monitor,
        StockState.IN_STOCK,
        NOW + timedelta(minutes=2, seconds=1),
    )

    pending = monitor.snapshot.pending["123"]
    assert pending.occurred_at != first_occurred_at
    assert pending.occurred_at == (NOW + timedelta(minutes=2, seconds=1)).isoformat()
    assert pending.channel_attempts == {"telegram": 1}


def test_pending_alert_is_deduplicated_and_bounded(tmp_path: Path) -> None:
    settings = NotificationSettings(
        discord_enabled=True,
        max_immediate_attempts=1,
        max_total_attempts=3,
        max_pending_alerts=1,
    )
    notifier = FakeNotifier([NotificationError("fail"), NotificationError("fail")])
    monitor = make_monitor(tmp_path, notifier, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.IN_STOCK)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.IN_STOCK)
    assert list(monitor.snapshot.pending) == ["123"]


def test_pending_alert_stops_after_max_total_attempts(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    settings = NotificationSettings(
        discord_enabled=True,
        max_immediate_attempts=1,
        max_total_attempts=2,
    )
    notifier = FakeNotifier([NotificationError("first"), NotificationError("final")])
    monitor = make_monitor(tmp_path, notifier, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.IN_STOCK)
    assert len(notifier.sent) == 1
    assert monitor.store.load().pending["123"].channel_attempts == {"discord": 1}
    assert [record.levelno for record in caplog.records] == [logging.WARNING]
    assert "일시 실패" in caplog.text
    assert "최종 실패" not in caplog.text

    caplog.clear()
    monitor.retry_pending(NOW + timedelta(minutes=1))
    assert len(notifier.sent) == 2
    assert monitor.snapshot.pending == {}
    assert [record.levelno for record in caplog.records] == [logging.ERROR]
    assert "최종 실패" in caplog.text


@pytest.mark.parametrize("immediate,total", [(1, 1), (1, 2), (3, 3), (3, 6)])
def test_attempt_limit_is_respected_after_restart(
    tmp_path: Path, immediate: int, total: int
) -> None:
    settings = NotificationSettings(
        max_immediate_attempts=immediate, max_total_attempts=total
    )
    notifier = FakeNotifier([NotificationError("temporary") for _ in range(total + 1)])
    monitor = make_monitor(tmp_path, notifier, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.IN_STOCK)
    assert len(notifier.sent) == immediate
    queued_on_disk = bool(monitor.store.load().pending)

    monitor = make_monitor(tmp_path, notifier, settings=settings)
    for minute in range(10, 10 * (total + 2), 10):
        monitor.retry_pending(NOW + timedelta(minutes=minute))

    assert len(notifier.sent) == total
    assert queued_on_disk is (immediate < total)
    assert monitor.store.load().pending == {}


def test_legacy_pending_drops_exhausted_channel_and_sends_unattempted_channel(
    tmp_path: Path,
) -> None:
    discord = FakeNotifier(name="discord")
    telegram = FakeNotifier(name="telegram")
    settings = NotificationSettings(max_immediate_attempts=1, max_total_attempts=1)
    path = make_monitor(tmp_path, discord, telegram, settings=settings).store.path
    path.write_text(
        json.dumps(
            {
                "version": 1,
                "pending": {
                    "123": {
                        "product_id": "123",
                        "product_name": "상품",
                        "product_url": "https://example.invalid/123",
                        "occurred_at": NOW.isoformat(),
                        "channel_attempts": {"discord": 1, "telegram": 0},
                        "next_attempt_at": NOW.isoformat(),
                    }
                },
            }
        ),
        encoding="utf-8",
    )

    monitor = make_monitor(tmp_path, discord, telegram, settings=settings)
    monitor.retry_pending(NOW)

    assert discord.sent == []
    assert len(telegram.sent) == 1
    assert monitor.store.load().pending == {}


def test_pending_channels_keep_independent_retry_times_after_restart(
    tmp_path: Path,
) -> None:
    settings = NotificationSettings(max_immediate_attempts=1, max_total_attempts=3)
    discord = FakeNotifier(
        [NotificationError("rate limited", retry_after_seconds=600)], name="discord"
    )
    telegram = FakeNotifier(
        [
            NotificationError("temporary"),
            NotificationError("rate limited", retry_after_seconds=900),
        ],
        name="telegram",
    )
    monitor = make_monitor(tmp_path, discord, telegram, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    observe(monitor, StockState.IN_STOCK)

    monitor = make_monitor(tmp_path, discord, telegram, settings=settings)
    monitor.retry_pending(NOW + timedelta(seconds=120))
    assert (len(discord.sent), len(telegram.sent)) == (1, 2)

    monitor = make_monitor(tmp_path, discord, telegram, settings=settings)
    monitor.retry_pending(NOW + timedelta(seconds=599))
    assert (len(discord.sent), len(telegram.sent)) == (1, 2)
    monitor.retry_pending(NOW + timedelta(seconds=600))
    assert (len(discord.sent), len(telegram.sent)) == (2, 2)
    assert monitor.store.load().pending["123"].channel_attempts == {"telegram": 2}
    monitor.retry_pending(NOW + timedelta(seconds=1019))
    assert len(telegram.sent) == 2
    monitor.retry_pending(NOW + timedelta(seconds=1020))
    assert len(telegram.sent) == 3
    assert monitor.store.load().pending == {}


def test_stop_before_initial_send_preserves_channel_at_zero_attempts(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    notifier = FakeNotifier()
    settings = NotificationSettings(max_immediate_attempts=1, max_total_attempts=1)
    monitor = make_monitor(tmp_path, notifier, settings=settings)
    observe(monitor, StockState.OUT_OF_STOCK)
    stop_event = threading.Event()
    stop_event.set()
    monitor.process_observation(
        monitor.config.products[0],
        FetchResult(StockState.IN_STOCK, "test"),
        NOW,
        stop_event,
    )

    assert notifier.sent == []
    assert [record.levelno for record in caplog.records] == [logging.WARNING]
    assert "최종 실패" not in caplog.text
    monitor = make_monitor(tmp_path, notifier, settings=settings)
    assert monitor.snapshot.pending["123"].channel_attempts == {"discord": 0}
    monitor.retry_pending(NOW + timedelta(minutes=1))
    assert len(notifier.sent) == 1
    assert monitor.store.load().pending == {}


@pytest.mark.parametrize("retry_fails", [False, True])
def test_stop_during_pending_retry_saves_mutation_and_enters_final_cleanup(
    tmp_path: Path, retry_fails: bool
) -> None:
    stop_event = threading.Event()

    class StopAfterSendNotifier(FakeNotifier):
        def send(self, alert: Alert) -> None:
            super().send(alert)
            stop_event.set()
            if retry_fails:
                raise NotificationError("rate limited", retry_after_seconds=600)

    class TrackingClient(UnusedClient):
        def __init__(self) -> None:
            self.closed = False

        def close(self) -> None:
            self.closed = True

    snapshot = StateSnapshot(
        pending={
            "123": PendingAlert(
                "123",
                "첫 상품",
                "https://example.invalid/123",
                NOW.isoformat(),
                {"discord": 1, "telegram": 1},
                {"discord": NOW.isoformat(), "telegram": NOW.isoformat()},
            ),
            "456": PendingAlert(
                "456",
                "두 번째 상품",
                "https://example.invalid/456",
                NOW.isoformat(),
                {"discord": 1},
                {"discord": NOW.isoformat()},
            ),
        }
    )
    store = JsonStateStore(tmp_path / "state.json")
    store.save(snapshot)
    client = TrackingClient()
    discord = StopAfterSendNotifier([None], name="discord")
    telegram = FakeNotifier([None], name="telegram")
    config = make_config(
        tmp_path,
        notifications=NotificationSettings(
            discord_enabled=True,
            telegram_enabled=True,
            max_immediate_attempts=1,
            max_total_attempts=3,
        ),
    )
    monitor = RestockMonitor(
        config,
        client,
        NotificationDispatcher([discord, telegram], config.notifications),
        store,
        now=lambda: NOW,
    )

    with patch.object(store, "save", wraps=store.save) as save:
        monitor.run(once=True, stop_event=stop_event)

    assert len(discord.sent) == 1
    assert telegram.sent == []
    assert save.call_count >= 2
    if retry_fails:
        snapshot.pending["123"].channel_attempts["discord"] = 2
        snapshot.pending["123"].channel_next_attempt_at["discord"] = (
            NOW + timedelta(seconds=600)
        ).isoformat()
    else:
        del snapshot.pending["123"].channel_attempts["discord"]
        del snapshot.pending["123"].channel_next_attempt_at["discord"]
    assert store.load().pending == snapshot.pending
    assert client.closed is True
    assert discord.closed is True
    assert telegram.closed is True


def test_one_product_failure_is_not_cleared_by_another_success(tmp_path: Path) -> None:
    config = make_config(tmp_path)
    second = type(config.products[0])("456", "정상 상품")
    config = type(config)(
        store=config.store,
        products=(config.products[0], second),
        monitor=config.monitor,
        notifications=config.notifications,
        logging=config.logging,
        state_file=config.state_file,
        discord_webhook_url=config.discord_webhook_url,
    )
    client = SequenceClient(
        {
            "123": FetchResult(StockState.UNKNOWN, "failed"),
            "456": FetchResult(StockState.OUT_OF_STOCK, "ok"),
        }
    )
    notifier = FakeNotifier()
    monitor = RestockMonitor(
        config,
        client,
        NotificationDispatcher([notifier], config.notifications),
        JsonStateStore(config.state_file),
        sleep=lambda _seconds: None,
        now=lambda: NOW,
    )
    summary = monitor.run_cycle()
    assert summary.confirmed == 1
    assert monitor.snapshot.products["123"].consecutive_failures == 1
    assert monitor.snapshot.products["456"].consecutive_failures == 0


def test_run_closes_client_after_unexpected_fetch_exception(tmp_path: Path) -> None:
    class ExplodingClient(SequenceClient):
        def fetch(self, product_id: str) -> FetchResult:
            raise RuntimeError(product_id)

    config = make_config(tmp_path)
    client = ExplodingClient({})
    notifier = FakeNotifier()
    monitor = RestockMonitor(
        config,
        client,
        NotificationDispatcher([notifier], config.notifications),
        JsonStateStore(config.state_file),
    )
    with pytest.raises(RuntimeError):
        monitor.run(once=True)
    assert client.closed is True
    assert notifier.closed is True


def test_once_persists_rate_limit_and_reports_cooldown(tmp_path: Path) -> None:
    config = make_config(tmp_path)
    client = SequenceClient(
        {
            "123": FetchResult(
                StockState.UNKNOWN,
                "rate limited",
                FetchErrorKind.RATE_LIMITED,
                429,
            )
        }
    )
    notifier = FakeNotifier()
    monitor = RestockMonitor(
        config,
        client,
        NotificationDispatcher([notifier], config.notifications),
        JsonStateStore(config.state_file),
        now=lambda: NOW,
    )
    with pytest.raises(CooldownActiveError):
        monitor.run(once=True)
    assert monitor.snapshot.blocked_until == "2026-01-01T12:30:00+09:00"


def test_saved_rate_limit_prevents_new_browser_session(tmp_path: Path) -> None:
    config = make_config(tmp_path)
    store = JsonStateStore(config.state_file)
    snapshot = store.load()
    snapshot.blocked_until = "2026-01-01T12:30:00+09:00"
    store.save(snapshot)
    client = SequenceClient({})
    notifier = FakeNotifier()
    monitor = RestockMonitor(
        config,
        client,
        NotificationDispatcher([notifier], config.notifications),
        store,
        now=lambda: NOW,
    )
    with pytest.raises(CooldownActiveError):
        monitor.run(once=True)
    assert client.start_count == 0

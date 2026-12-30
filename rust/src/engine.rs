use crate::{
    browser::{Browser, PageDenied},
    config::{Config, Monitor},
    notify::{self, Sender},
    state::{State, ms, now},
};
use anyhow::{Result, ensure};
use std::{future::Future, time::Duration};
use tokio::sync::Notify;
use tracing::{info, warn};

#[derive(Clone, Copy, Default, serde::Serialize)]
pub struct Schedule {
    pub next_check_ms: Option<i64>,
    pub failures: u32,
}

/// Expected outcomes of a scheduled invocation. A manual --once stays strict.
#[derive(Debug)]
pub enum Incomplete {
    Waiting(i64),
    Partial,
}

impl std::fmt::Display for Incomplete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Waiting(ms) => write!(f, "조회 대기 중 (남은 시간 {ms}ms)"),
            Self::Partial => write!(f, "일부 상품의 재고를 확인하지 못했습니다"),
        }
    }
}

impl std::error::Error for Incomplete {}

fn check_coverage(confirmed: usize, total: usize) -> Result<()> {
    ensure!(confirmed > 0, "어떤 상품의 재고도 확인하지 못했습니다");
    ensure!(confirmed == total, Incomplete::Partial);
    Ok(())
}

fn next_delay(m: &Monitor, failures: u32) -> Duration {
    let interval = m.interval_min_seconds
        + (m.interval_max_seconds - m.interval_min_seconds) * fastrand::f64();
    let floor = if failures >= m.session_failure_threshold {
        m.cooldown_seconds
    } else if failures > 0 {
        (30. * f64::from(failures)).min(m.cooldown_seconds)
    } else {
        0.
    };
    Duration::from_secs_f64(interval.max(floor))
}

async fn close(session: &mut Option<Browser>) {
    if let Some(b) = session.take() {
        b.close().await
    }
}

pub(crate) async fn poll(
    c: &Config,
    db: &State,
    wakes: &[Notify; 2],
    session: &mut Option<Browser>,
    once: bool,
    report: &impl Fn(Schedule),
) -> Result<()> {
    let m = &c.monitor;
    let mut cycles = 0;
    let mut failures = 0;
    let mut page_denied = false;
    let mut started = session.is_some();
    loop {
        let remaining = db.blocked("stock").await? - now();
        if remaining > 0 {
            ensure!(!once, Incomplete::Waiting(remaining));
            tokio::time::sleep(Duration::from_millis(remaining.min(60_000) as u64)).await;
            continue;
        }
        report(Schedule {
            next_check_ms: None,
            failures,
        });
        let result = if session.is_none() {
            match Browser::start(c, db).await {
                Ok(None) => continue,
                Ok(Some(b)) => {
                    page_denied = false;
                    *session = Some(b);
                    cycles = 0;
                    started = true;
                    Ok(())
                }
                Err(e) => {
                    // A refused document is not a driver failure. A second refusal
                    // after the full cooldown requires a manual access check.
                    if e.is::<PageDenied>() {
                        if once || page_denied {
                            return Err(e);
                        }
                        page_denied = true;
                        continue;
                    }
                    crate::throttle::Pace::load(db).await?.interrupt(db).await?;
                    if started && transient(&e) {
                        Err(e)
                    } else if once || c.desktop || e.is::<sqlx::Error>() {
                        return Err(e);
                    } else {
                        warn!(error=%e,"브라우저 초기화 실패");
                        db.pause("stock", now() + ms(m.cooldown_seconds)).await?;
                        continue;
                    }
                }
            }
        } else {
            Ok(())
        };
        let result = match result {
            Ok(()) => {
                cycles += 1;
                session.as_ref().unwrap().cycle(c, db, wakes).await
            }
            Err(e) => Err(e),
        };
        match result {
            Ok(s) => {
                info!(
                    confirmed = s.confirmed,
                    total = c.products.len(),
                    "조회 완료"
                );
                if once {
                    return check_coverage(s.confirmed, c.products.len());
                }
                if s.paused {
                    close(session).await;
                    failures = 0;
                    continue;
                }
                if s.confirmed == 0 {
                    failures += 1
                } else {
                    failures = 0
                }
            }
            Err(e) if !once && transient(&e) => {
                warn!(error=%e,"Chrome 세션 오류");
                close(session).await;
                failures += 1;
            }
            Err(e) => return Err(e),
        }
        let delay = next_delay(m, failures);
        if cycles >= m.session_refresh_after_cycles
            || failures >= m.session_failure_threshold
            || delay >= Duration::from_secs(1800)
        {
            close(session).await;
        }
        let next = now() + delay.as_millis() as i64;
        report(Schedule {
            next_check_ms: Some(next),
            failures,
        });
        if failures >= m.session_failure_threshold {
            db.pause("stock", next).await?;
            failures = 0;
        } else {
            tokio::time::sleep(delay).await;
        }
    }
}

fn transient(e: &anyhow::Error) -> bool {
    e.is::<thirtyfour::error::WebDriverError>() || e.is::<tokio::time::error::Elapsed>()
}

async fn deliver(c: &Config, db: &State, wakes: &[Notify; 2], once: bool) -> Result<()> {
    // The desktop event loop handles local notifications. Without HTTP channels
    // the delivery branch must not win select! and cancel the poller.
    if !once && c.discord.is_none() && c.telegram.is_none() {
        return std::future::pending().await;
    }
    let channel = |kind, i| async move {
        if notify::channels(c).contains(&kind) {
            Sender::new(kind, c)?
                .run(db, &c.notifications, &wakes[i], once)
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(channel("discord", 0), channel("telegram", 1))?;
    Ok(())
}

pub async fn run(
    c: &Config,
    db: &State,
    once: bool,
    stop: impl Future<Output = Result<()>>,
) -> Result<()> {
    run_with_status(c, db, once, stop, |_| {}).await
}

pub async fn run_with_status(
    c: &Config,
    db: &State,
    once: bool,
    stop: impl Future<Output = Result<()>>,
    report: impl Fn(Schedule),
) -> Result<()> {
    db.retain(&c.products, &notify::channels(c)).await?;
    if !c.monitor.page_options {
        db.clear_options().await?;
    }
    let wakes = Default::default();
    let mut session = None;
    let result = tokio::select! {
        r = stop => r,
        r = async {
            if once {
                let checked = poll(c, db, &wakes, &mut session, true, &report).await;
                deliver(c, db, &wakes, true).await?;
                checked
            } else {
                tokio::select! {
                    r = poll(c, db, &wakes, &mut session, false, &report) => r,
                    r = deliver(c, db, &wakes, false) => r,
                }
            }
        } => r,
    };
    close(&mut session).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_stock_is_distinct_from_total_failure() {
        assert!(check_coverage(4, 4).is_ok());
        assert!(check_coverage(3, 4).unwrap_err().is::<Incomplete>());
        assert!(!check_coverage(0, 4).unwrap_err().is::<Incomplete>());
    }

    #[test]
    fn failure_delays_never_shorten_the_user_interval() {
        let mut m = Monitor {
            interval_min_seconds: 20.,
            interval_max_seconds: 20.,
            ..Default::default()
        };
        for (failures, seconds) in [(0, 20), (1, 30), (2, 60), (3, 900)] {
            assert_eq!(next_delay(&m, failures), Duration::from_secs(seconds));
        }
        m.interval_min_seconds = 1800.;
        m.interval_max_seconds = 3600.;
        for i in 0..10_000 {
            let wait = next_delay(&m, i % 4).as_secs_f64();
            assert!((1800.0..=3600.0).contains(&wait));
        }
        assert!(!transient(&sqlx::Error::PoolClosed.into()));
    }
}

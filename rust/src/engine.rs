use crate::{
    browser::{Browser, PageDenied, wait},
    config::Config,
    notify::{self, Sender},
    state::{State, ms, now},
};
use anyhow::{Result, ensure};
use std::{future::Future, time::Duration};
use tokio::sync::Notify;
use tracing::{info, warn};

async fn close(session: &mut Option<Browser>) {
    if let Some(b) = session.take() {
        b.close().await
    }
}

async fn poll(
    c: &Config,
    db: &State,
    wakes: &[Notify; 2],
    session: &mut Option<Browser>,
    once: bool,
) -> Result<()> {
    let m = &c.monitor;
    let mut cycles = 0;
    let mut failures = 0;
    let mut page_denied = false;
    loop {
        let remaining = db.blocked("stock").await? - now();
        if remaining > 0 {
            ensure!(!once, "조회 대기 중 (남은 시간 {remaining}ms)");
            tokio::time::sleep(Duration::from_millis(remaining.min(60_000) as u64)).await;
            continue;
        }
        if session.is_none() {
            match Browser::start(c, db).await {
                Ok(None) => continue,
                Ok(Some(b)) => {
                    page_denied = false;
                    *session = Some(b);
                    cycles = 0;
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
                    if once || c.desktop || e.is::<sqlx::Error>() {
                        return Err(e);
                    }
                    warn!(error=%e,"브라우저 초기화 실패");
                    db.pause("stock", now() + ms(m.cooldown_seconds)).await?;
                    continue;
                }
            }
        }
        let result = session.as_ref().unwrap().cycle(c, db, wakes).await;
        cycles += 1;
        match result {
            Ok(s) => {
                info!(
                    confirmed = s.confirmed,
                    total = c.products.len(),
                    "조회 완료"
                );
                if once {
                    ensure!(
                        s.confirmed == c.products.len(),
                        "일부 상품의 재고를 확인하지 못했습니다"
                    );
                    return Ok(());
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
            Err(e) if !once && !c.desktop && e.is::<thirtyfour::error::WebDriverError>() => {
                warn!(error=%e,"Chrome 세션 오류");
                close(session).await;
                failures += 1;
            }
            Err(e) => return Err(e),
        }
        if cycles >= m.session_refresh_after_cycles || failures >= m.session_failure_threshold {
            close(session).await;
        }
        if failures >= m.session_failure_threshold {
            db.pause("stock", now() + ms(m.cooldown_seconds)).await?;
            failures = 0;
        } else {
            wait(m.interval_min_seconds, m.interval_max_seconds).await
        }
    }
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
                let checked = poll(c, db, &wakes, &mut session, true).await;
                deliver(c, db, &wakes, true).await?;
                checked
            } else {
                tokio::select! {
                    r = poll(c, db, &wakes, &mut session, false) => r,
                    r = deliver(c, db, &wakes, false) => r,
                }
            }
        } => r,
    };
    close(&mut session).await;
    result
}

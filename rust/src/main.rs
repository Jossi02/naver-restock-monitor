mod browser;
mod config;
mod notify;
mod state;
#[cfg(test)]
mod tests;

use anyhow::{Result, ensure};
use browser::{Browser, wait};
use clap::Parser;
use config::Config;
use notify::Sender;
use state::{State, ms, now};
use std::{path::PathBuf, time::Duration};
use tokio::sync::Notify;
use tracing::{info, warn};

#[derive(Parser)]
#[command(version, about = "네이버 브랜드스토어 다중 상품 재입고 모니터")]
struct Args {
    #[arg(long, default_value = "config.yaml")]
    config: PathBuf,
    /// 한 주기만 조회하고 현재 전송 시각이 된 알림을 처리합니다.
    #[arg(long)]
    once: bool,
    /// 브라우저, DB, 외부 API 없이 설정만 검사합니다.
    #[arg(long, conflicts_with = "once")]
    check_config: bool,
}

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
    loop {
        let remaining = db.blocked("stock").await? - now();
        if remaining > 0 {
            ensure!(!once, "조회 대기 중 (남은 시간 {remaining}ms)");
            tokio::time::sleep(Duration::from_millis(remaining.min(60_000) as u64)).await;
            continue;
        }
        if session.is_none() {
            match Browser::start(c).await {
                Ok(b) => {
                    *session = Some(b);
                    cycles = 0;
                }
                Err(e) if once => return Err(e),
                Err(e) => {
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
            Err(e) if !once && e.is::<thirtyfour::error::WebDriverError>() => {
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

async fn shutdown() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            _=term.recv()=>{},
            r=tokio::signal::ctrl_c()=>r?,
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let args = Args::parse();
    let c = Config::load(&args.config)?;
    info!(
        products = c.products.len(),
        concurrency = c.monitor.concurrency,
        "설정 확인"
    );
    if args.check_config {
        return Ok(());
    }
    let db = State::open(&c.database).await?;
    db.retain(&c.products, &notify::channels(&c)).await?;
    let wakes = Default::default();
    let mut session = None;
    let result = tokio::select! {
        r=shutdown()=>r,
        r=async{
            if args.once{
                let checked=poll(&c,&db,&wakes,&mut session,true).await;
                deliver(&c,&db,&wakes,true).await?;
                checked
            }else{
                tokio::select!{
                    r=poll(&c,&db,&wakes,&mut session,false)=>r,
                    r=deliver(&c,&db,&wakes,false)=>r,
                }
            }
        }=>r,
    };
    close(&mut session).await;
    db.pool.close().await;
    result
}

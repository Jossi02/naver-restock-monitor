use anyhow::Result;
use clap::Parser;
use restock_v2::{config::Config, engine, state::State};
use std::path::PathBuf;
use tracing::info;

#[derive(Parser)]
#[command(version, about = "네이버 브랜드스토어 다중 상품 재입고 모니터")]
struct Args {
    #[arg(long, default_value = "config.yaml")]
    config: PathBuf,
    /// 한 주기만 조회하고 현재 전송 시각이 된 알림을 처리합니다.
    #[arg(long)]
    once: bool,
    /// 예약 작업 한 회. 일부 미확인과 저장된 대기는 경고로 남깁니다.
    #[arg(long, conflicts_with_all = ["once", "check_config"])]
    scheduled: bool,
    /// 브라우저, DB, 외부 API 없이 설정만 검사합니다.
    #[arg(long, conflicts_with = "once")]
    check_config: bool,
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
    let result = engine::run(&c, &db, args.once || args.scheduled, shutdown()).await;
    db.pool.close().await;
    if args.scheduled
        && let Err(e) = &result
        && e.is::<engine::Incomplete>()
    {
        tracing::warn!("{e}");
        return Ok(());
    }
    result
}

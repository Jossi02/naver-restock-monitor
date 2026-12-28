use crate::{
    config::{Config, Link, Monitor, Product},
    notify::{backoff, channels, retry_ms},
    state::{State, Stock, ms, now},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::TcpListener, process::Stdio, time::Duration};
use thirtyfour::prelude::*;
use tokio::{
    process::{Child, Command},
    sync::Notify,
    time::{sleep, timeout},
};
use tracing::{info, warn};

pub struct Browser {
    driver: WebDriver,
    child: Child,
    origin: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reply {
    status: u16,
    retry: Option<String>,
    #[serde(default)]
    soldout: Value,
    #[serde(default)]
    product_status_type: Value,
}
impl Reply {
    fn stock(&self) -> Stock {
        if !(200..300).contains(&self.status) {
            return Stock::Unknown;
        }
        match (self.soldout.as_bool(), self.product_status_type.as_str()) {
            (Some(true), Some("OUTOFSTOCK")) => Stock::Out,
            (Some(false), Some("SALE")) => Stock::In,
            _ => Stock::Unknown,
        }
    }
    fn cooldown(&self, m: &Monitor) -> Option<i64> {
        let floor = match self.status {
            401 | 403 => m.cooldown_seconds,
            429 => m.rate_limit_cooldown_seconds,
            _ => return None,
        };
        Some(ms(floor).max(self.retry.as_deref().and_then(retry_ms).unwrap_or(0)))
    }
}

#[derive(Default, Debug)]
pub struct Summary {
    pub confirmed: usize,
    pub paused: bool,
}

pub async fn wait(min: f64, max: f64) {
    sleep(Duration::from_secs_f64(min + (max - min) * fastrand::f64())).await;
}

impl Browser {
    pub async fn start(c: &Config) -> Result<Self> {
        Self::launch(&c.monitor, &c.products[0].url, "https://brand.naver.com").await
    }
    async fn launch(m: &Monitor, page: &str, origin: &str) -> Result<Self> {
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let mut driver_cmd = Command::new(m.chromedriver_path.as_deref().unwrap_or("chromedriver"));
        #[cfg(windows)]
        driver_cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut child = driver_cmd
            .arg(format!("--port={port}"))
            .kill_on_drop(true)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("ChromeDriver 실행 실패. CHROMEDRIVER_PATH를 확인하세요")?;
        timeout(Duration::from_secs(10), async {
            loop {
                ensure!(
                    child.try_wait()?.is_none(),
                    "ChromeDriver가 조기 종료됐습니다"
                );
                if tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .is_ok()
                {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("ChromeDriver 시작 시간 초과")??;
        let mut caps = DesiredCapabilities::chrome();
        if m.headless {
            caps.add_arg("--headless=new")?
        }
        if let Some(path) = &m.chrome_binary {
            caps.set_binary(path)?
        }
        for flag in [
            "--disable-extensions",
            "--disable-background-networking",
            "--no-first-run",
            "--disable-gpu",
            "--window-size=1280,800",
        ] {
            caps.add_arg(flag)?
        }
        let driver = WebDriver::new(format!("http://127.0.0.1:{port}"), caps).await?;
        let b = Self {
            driver,
            child,
            origin: origin.to_string(),
        };
        let setup = async {
            b.driver
                .set_script_timeout(Duration::from_secs_f64(m.api_timeout_seconds + 5.))
                .await?;
            b.driver
                .set_page_load_timeout(Duration::from_secs_f64(m.api_timeout_seconds + 15.))
                .await?;
            b.driver.goto(page).await?;
            wait(m.session_setup_wait_seconds, m.session_setup_wait_seconds).await;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(e) = setup {
            b.close().await;
            return Err(e);
        }
        Ok(b)
    }

    pub async fn discover(m: &Monitor, link: &Link, db: &State) -> Result<(String, String, Stock)> {
        ensure!(
            db.blocked("stock").await? <= now(),
            "현재 조회 제한 중입니다. 잠시 후 다시 시도하세요."
        );
        let b = Self::launch(m, &link.url(), "https://brand.naver.com")
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "Chrome을 열지 못했습니다. Chrome과 ChromeDriver 경로 및 버전을 확인하세요."
                )
            })?;
        let result = b.inspect(m, link, db).await;
        b.close().await;
        result
    }

    async fn inspect(
        &self,
        m: &Monitor,
        link: &Link,
        db: &State,
    ) -> Result<(String, String, Stock)> {
        let value: Value = self
            .driver
            .execute(
                include_str!("discover.js"),
                vec![json!(self.origin), json!(link.slug), json!(link.id)],
            )
            .await?
            .convert()?;
        if let Some(status) = value["blocked"].as_u64() {
            let delay = if status == 429 {
                m.rate_limit_cooldown_seconds
            } else {
                m.cooldown_seconds
            };
            db.pause("stock", now() + ms(delay)).await?;
            anyhow::bail!("스토어가 조회를 제한했습니다. 대기 시간이 지난 뒤 다시 시도하세요.");
        }
        let channel = value["channel"].as_str().context(
            "이 상품의 스토어 채널을 확인할 수 없습니다. 공개된 상품 상세 주소인지 확인하세요.",
        )?;
        let title = value["title"]
            .as_str()
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let name = if title.is_empty() {
            format!("{} · {}", link.slug, link.id)
        } else {
            title.chars().take(512).collect()
        };
        let p = link.product(channel, &name)?;
        // Confirm the endpoint and establish the initial state before subscribing.
        let reply = self.fetch(&[&p], m).await?.remove(0);
        if let Some(delay) = reply.cooldown(m) {
            db.pause("stock", now().saturating_add(delay)).await?;
            anyhow::bail!("스토어가 조회를 제한했습니다. 대기 시간이 지난 뒤 다시 시도하세요.");
        }
        ensure!(
            reply.stock() != Stock::Unknown,
            "현재 이 상품의 재고 응답을 확인할 수 없습니다. 잠시 후 다시 시도하세요."
        );
        Ok((channel.into(), name, reply.stock()))
    }

    pub async fn close(mut self) {
        if self.driver.quit().await.is_err() {
            warn!("Chrome 세션 종료 실패")
        }
        let _ = self.child.kill().await;
    }

    async fn fetch(&self, items: &[&Product], m: &Monitor) -> Result<Vec<Reply>> {
        let paths: Vec<_> = items.iter().map(|p| &p.path).collect();
        let replies: Vec<Reply> = self
            .driver
            .execute_async(
                include_str!("fetch.js"),
                vec![
                    json!(paths),
                    json!(ms(m.api_timeout_seconds)),
                    json!(self.origin),
                ],
            )
            .await?
            .convert()?;
        ensure!(replies.len() == items.len(), "일괄 응답 길이 오류");
        Ok(replies)
    }

    pub async fn cycle(&self, c: &Config, db: &State, wakes: &[Notify; 2]) -> Result<Summary> {
        let m = &c.monitor;
        let channels = channels(c);
        let mut summary = Summary::default();
        for (index, batch) in c.products.chunks(m.concurrency).enumerate() {
            if index != 0 {
                wait(
                    m.between_products_min_seconds,
                    m.between_products_max_seconds,
                )
                .await;
            }
            let mut items: Vec<_> = batch.iter().collect();
            for attempt in 1..=m.api_max_attempts {
                let replies = self.fetch(&items, m).await?;
                if let Some(delay) = replies.iter().filter_map(|r| r.cooldown(m)).max() {
                    db.pause("stock", now().saturating_add(delay)).await?;
                    summary.paused = true;
                    warn!(
                        delay,
                        "세션 접근 제한으로 다음 묶음과 재시도를 중단합니다 (ms)"
                    );
                }
                let mut retry = vec![];
                for (p, r) in items.into_iter().zip(replies) {
                    if !summary.paused
                        && attempt < m.api_max_attempts
                        && (r.status == 0 || r.status >= 500)
                    {
                        retry.push(p);
                        continue;
                    }
                    let stock = r.stock();
                    if db
                        .record(p, stock, m.notify_initial_in_stock, &channels, now())
                        .await?
                    {
                        for wake in wakes {
                            wake.notify_one()
                        }
                    }
                    if stock != Stock::Unknown {
                        summary.confirmed += 1;
                        info!(product=%p.key,?stock);
                    } else {
                        warn!(product=%p.key,status=r.status,"재고 미확인")
                    }
                }
                if summary.paused {
                    return Ok(summary);
                }
                if retry.is_empty() {
                    break;
                }
                items = retry;
                sleep(Duration::from_secs_f64(backoff(
                    m.backoff_base_seconds,
                    m.backoff_max_seconds,
                    attempt,
                )))
                .await;
            }
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only this ignored test accepts a local origin. Production uses brand.naver.com.
    #[tokio::test]
    #[ignore = "run via bench/compare.py with a loopback server and ChromeDriver"]
    async fn local_benchmark() -> Result<()> {
        let port: u16 = std::env::var("RESTOCK_TEST_PORT")?.parse()?;
        let origin = format!("http://127.0.0.1:{port}");
        let c = Config::load(std::path::Path::new(&std::env::var("RESTOCK_TEST_CONFIG")?))?;
        let tmp = tempfile::tempdir()?;
        let db = State::open(&tmp.path().join("fixture.sqlite")).await?;
        let wakes = Default::default();
        let b = Browser::launch(&c.monitor, &origin, &origin).await?;
        let mode = std::env::var("RESTOCK_TEST_MODE")?;
        if mode == "discover" {
            for i in 1..=5 {
                b.driver
                    .goto(format!("{origin}/fixture/products/{i}"))
                    .await?;
                b.driver
                    .execute_async(
                        "const done=arguments[0]; window.ready.then(()=>done(true));",
                        vec![],
                    )
                    .await?;
                let link = Link::parse(&format!(
                    "https://m.brand.naver.com/fixture/products/{i}?ref=share"
                ))?;
                let result = b.inspect(&c.monitor, &link, &db).await;
                match i {
                    1 => assert_eq!(result?, ("A".into(), "테스트 상품".into(), Stock::In)),
                    2 => assert_eq!(result?, ("B".into(), "테스트 상품".into(), Stock::Out)),
                    3 | 4 => assert!(result.is_err()),
                    _ => {
                        assert!(result.is_err());
                        assert!(db.blocked("stock").await? > now() + 3_500_000);
                    }
                }
            }
        } else if mode == "limits" {
            // Two different channels with the same item ID. One returns 429.
            let summary = b.cycle(&c, &db, &wakes).await?;
            assert!(summary.paused);
            assert_eq!(summary.confirmed, 1);
            assert!(db.blocked("stock").await? > now() + 3_500_000);
            let rows: Vec<(String, Option<bool>)> =
                sqlx::query_as("SELECT product,confirmed FROM stock ORDER BY product")
                    .fetch_all(&db.pool)
                    .await?;
            assert_eq!(
                rows,
                vec![
                    ("A/1".into(), Some(true)),
                    ("A/3".into(), None),
                    ("B/1".into(), None)
                ]
            );
        } else {
            let rounds: usize = std::env::var("RESTOCK_TEST_ROUNDS")?.parse()?;
            for i in 0..=rounds {
                let start = std::time::Instant::now();
                let summary = b.cycle(&c, &db, &wakes).await?;
                let elapsed = start.elapsed().as_secs_f64() * 1000.;
                assert_eq!(summary.confirmed, c.products.len());
                let rows: Vec<(String, bool)> =
                    sqlx::query_as("SELECT product,observed FROM stock")
                        .fetch_all(&db.pool)
                        .await?;
                assert_eq!(rows.len(), c.products.len());
                for (key, stock) in rows {
                    let id: usize = key.split_once('/').unwrap().1.parse()?;
                    assert_eq!(stock, id % 2 == 1);
                }
                if i > 0 {
                    println!("CYCLE_MS {elapsed:.3}")
                }
            }
        }
        b.close().await;
        db.pool.close().await;
        Ok(())
    }

    #[test]
    fn strict_payload() {
        for (status, soldout, kind, expected) in [
            (200, json!(true), "OUTOFSTOCK", Stock::Out),
            (200, json!(false), "SALE", Stock::In),
            (200, json!("false"), "SALE", Stock::Unknown),
            (200, json!(true), "SALE", Stock::Unknown),
            (200, json!(false), "HIDDEN", Stock::Unknown),
            (500, json!(false), "SALE", Stock::Unknown),
        ] {
            let r: Reply = serde_json::from_value(
                json!({"status":status,"soldout":soldout,"productStatusType":kind}),
            )
            .unwrap();
            assert_eq!(r.stock(), expected);
        }
    }

    #[test]
    fn session_limits() {
        let m = Monitor::default();
        for (status, retry, delay) in [
            (403, "", Some(900000)),
            (401, "2", Some(900000)),
            (429, "2", Some(1800000)),
            (429, "7200", Some(7200000)),
            (500, "2", None),
        ] {
            let r: Reply = serde_json::from_value(json!({"status":status,"retry":retry})).unwrap();
            assert_eq!(r.cooldown(&m), delay);
        }
    }
}

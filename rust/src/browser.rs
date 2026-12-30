#[cfg(windows)]
mod background;
mod navigation;
#[cfg(test)]
mod replay;

use crate::{
    config::{Config, Link, Monitor, Product},
    notify::{backoff, channels, retry_ms},
    options::{Snapshot, product_stock},
    state::{State, Stock, ms, now},
    throttle::Pace,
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
    #[cfg(windows)]
    _driver_job: std::os::windows::io::OwnedHandle,
    #[cfg(windows)]
    background: Option<background::Chrome>,
    origin: String,
}

#[cfg(windows)]
impl Drop for Browser {
    fn drop(&mut self) {
        // Cancellation can also drop a partially initialized session. The job
        // handles close its processes without waiting for a synchronous HTTP quit.
        let _ = self.driver.clone().leak();
    }
}

const CHROME_ARGS: &[&str] = &[
    "--disable-extensions",
    "--disable-background-networking",
    "--no-first-run",
    "--disable-gpu",
    "--window-size=1280,800",
];

#[derive(Debug)]
pub(crate) struct PageDenied(u64);

impl std::fmt::Display for PageDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "상품 상세 페이지 접근이 제한됐습니다(HTTP {}). 재고 조회 전에 중단했습니다. 자동 조회 허용 여부를 확인하세요.",
            self.0
        )
    }
}

impl std::error::Error for PageDenied {}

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
        product_stock(&self.soldout, &self.product_status_type)
    }
    fn cooldown(&self, m: &Monitor) -> Option<i64> {
        let floor = match self.status {
            401 | 403 | 419 => m.cooldown_seconds,
            429 => m.rate_limit_cooldown_seconds,
            503 => return self.retry.as_deref().and_then(retry_ms).filter(|n| *n > 0),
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
    pub async fn start(c: &Config, db: &State) -> Result<Option<Self>> {
        if db.blocked("stock").await? > now() {
            return Ok(None);
        }
        if c.monitor.page_options {
            return Self::launch(&c.monitor, "about:blank", "https://brand.naver.com")
                .await
                .map(Some);
        }
        let link = Link::parse(&c.products[0].url)?;
        let b = Self::launch(&c.monitor, &link.url(), "https://brand.naver.com").await?;
        match b.page_info(&c.monitor, &link, db).await {
            Ok(Some(_)) => Ok(Some(b)),
            other => {
                b.close().await;
                other.map(|_| None)
            }
        }
    }
    async fn launch(m: &Monitor, page: &str, origin: &str) -> Result<Self> {
        ensure!(
            !m.background_chrome || (cfg!(windows) && !m.headless),
            "백그라운드 Chrome 설정을 확인하세요."
        );
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let mut driver_cmd = Command::new(m.chromedriver_path.as_deref().unwrap_or("chromedriver"));
        // Neither ChromeDriver nor its Chrome children need notification credentials.
        for key in [
            "DISCORD_WEBHOOK_URL",
            "TELEGRAM_BOT_TOKEN",
            "TELEGRAM_CHAT_ID",
        ] {
            driver_cmd.env_remove(key);
        }
        #[cfg(windows)]
        driver_cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut child = driver_cmd
            .arg(format!("--port={port}"))
            .kill_on_drop(true)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("ChromeDriver 실행 실패. CHROMEDRIVER_PATH를 확인하세요")?;
        #[cfg(windows)]
        let driver_job = background::driver_job(&child)
            .context("ChromeDriver 프로세스를 관리할 수 없어 실행을 중단했습니다.")?;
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
        caps.set_base_capability("goog:loggingPrefs", json!({"performance":"ALL"}))?;
        caps.add_experimental_option(
            "perfLoggingPrefs",
            json!({"enablePage":false,"enableNetwork":true}),
        )?;
        #[cfg(test)]
        if origin.starts_with("https://127.0.0.1:") {
            // Only trust this run's ephemeral loopback certificate in the test profile.
            let pin = std::env::var("RESTOCK_TEST_PIN")?;
            caps.add_arg(&format!("--ignore-certificate-errors-spki-list={pin}"))?;
        }
        #[cfg(windows)]
        let background = if m.background_chrome {
            let (chrome, address) = background::Chrome::start(m.chrome_binary.as_deref()).await?;
            // Attach only to our own verified session. Never let ChromeDriver start a visible fallback.
            caps.add_experimental_option("debuggerAddress", json!(address))?;
            Some(chrome)
        } else {
            None
        };
        if !m.background_chrome {
            if m.headless {
                caps.add_arg("--headless=new")?
            }
            if let Some(path) = &m.chrome_binary {
                caps.set_binary(path)?
            }
            for flag in CHROME_ARGS {
                caps.add_arg(flag)?
            }
        }
        // Allow the page/script deadlines to fire first. Also bound a hung driver transport.
        let config = thirtyfour::common::config::WebDriverConfig::builder()
            .reqwest_timeout(Duration::from_secs_f64(m.api_timeout_seconds + 30.))
            .build()?;
        let driver =
            WebDriver::new_with_config(format!("http://127.0.0.1:{port}"), caps, config).await?;
        let b = Self {
            driver,
            child,
            #[cfg(windows)]
            _driver_job: driver_job,
            #[cfg(windows)]
            background,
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
            if !m.page_options {
                let devtools =
                    thirtyfour::extensions::cdp::ChromeDevTools::new(b.driver.handle.clone());
                devtools.execute_cdp("Network.disable").await?;
            }
            if page != "about:blank" {
                wait(m.session_setup_wait_seconds, m.session_setup_wait_seconds).await;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(e) = setup {
            b.close().await;
            return Err(e);
        }
        Ok(b)
    }

    pub async fn discover(
        m: &Monitor,
        link: &Link,
        db: &State,
    ) -> Result<(String, String, Snapshot)> {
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

    async fn page_info(&self, m: &Monitor, link: &Link, db: &State) -> Result<Option<Value>> {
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
            let document = value["document"] == true;
            let url = if document {
                self.page_url(link)
            } else {
                format!(
                    "{}{}",
                    self.origin,
                    value["blockedPath"].as_str().unwrap_or_default()
                )
            };
            let retry = navigation::retry_delay(&self.driver, &url, status, document).await;
            Pace::load(db)
                .await?
                .pause(
                    db,
                    m.concurrency,
                    status == 429,
                    ms(delay).max(retry.unwrap_or(0)),
                )
                .await?;
            if document {
                warn!(status, retry_ms=?retry, "상품 상세 페이지 접근 제한");
                return Err(PageDenied(status).into());
            }
            ensure!(
                !m.page_options,
                "상품 정보 응답이 제한됐습니다(HTTP {status}). 자동 조회를 중단했습니다."
            );
            return Ok(None);
        }
        ensure!(
            value["error"] != "redirect",
            "상품 페이지가 다른 주소로 이동해 조회를 중단했습니다."
        );
        Ok(Some(value))
    }

    async fn inspect(
        &self,
        m: &Monitor,
        link: &Link,
        db: &State,
    ) -> Result<(String, String, Snapshot)> {
        let value = self
            .page_info(m, link, db)
            .await?
            .context("스토어가 조회를 제한했습니다. 대기 시간이 지난 뒤 다시 시도하세요.")?;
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
        if m.page_options {
            let snapshot=self.read_options(link,channel).await
                .context("페이지의 상품·옵션 데이터를 확인할 수 없습니다. 판매 상태와 접근 권한을 확인하세요.")?;
            return Ok((channel.into(), name, snapshot));
        }
        // Confirm the endpoint and establish the initial state before subscribing.
        let reply = self.fetch(&[&p], m).await?.remove(0);
        if let Some(delay) = reply.cooldown(m) {
            Pace::load(db)
                .await?
                .pause(db, m.concurrency, reply.status == 429, delay)
                .await?;
            anyhow::bail!("스토어가 조회를 제한했습니다. 대기 시간이 지난 뒤 다시 시도하세요.");
        }
        ensure!(
            reply.stock() != Stock::Unknown,
            "현재 이 상품의 재고 응답을 확인할 수 없습니다. 잠시 후 다시 시도하세요."
        );
        Ok((channel.into(), name, reply.stock().into()))
    }

    fn page_url(&self, link: &Link) -> String {
        format!("{}/{}/products/{}", self.origin, link.slug, link.id)
    }

    async fn read_options(&self, link: &Link, channel: &str) -> Option<Snapshot> {
        let endpoint = format!(
            "{}/n/v2/channels/{}/products/{}",
            self.origin, channel, link.id
        );
        navigation::product(&self.driver, &self.page_url(link), &endpoint, &link.id).await
    }

    async fn page_cycle(&self, c: &Config, db: &State, wakes: &[Notify; 2]) -> Result<Summary> {
        let m = &c.monitor;
        let mut summary = Summary::default();
        let channels = channels(c);
        for (index, p) in c.products.iter().enumerate() {
            if index > 0 {
                wait(
                    m.between_products_min_seconds,
                    m.between_products_max_seconds,
                )
                .await;
            }
            if db.blocked("stock").await? > now() {
                summary.paused = true;
                break;
            }
            let link = Link::parse(&p.url)?;
            let (channel, _) = p.key.split_once('/').context("상품 식별자 오류")?;
            self.driver.goto(self.page_url(&link)).await?;
            wait(m.session_setup_wait_seconds, m.session_setup_wait_seconds).await;
            let Some(info) = self.page_info(m, &link, db).await? else {
                summary.paused = true;
                break;
            };
            let observation = if info["channel"] == channel {
                self.read_options(&link, channel).await
            } else {
                navigation::discard(&self.driver).await;
                None
            };
            let observation = observation.unwrap_or_else(|| Stock::Unknown.into());
            if observation.stock != Stock::Unknown {
                summary.confirmed += 1;
                info!(product=%p.key,variants=observation.variants.len(),"페이지 재고 확인");
            } else {
                warn!(product=%p.key,"상품 페이지에서 재고를 확인할 수 없습니다");
            }
            if db
                .record_snapshot(p, &observation, m.notify_initial_in_stock, &channels, now())
                .await?
            {
                for wake in wakes {
                    wake.notify_one();
                }
            }
        }
        Ok(summary)
    }

    pub async fn close(mut self) {
        if !matches!(
            timeout(Duration::from_secs(3), self.driver.clone().quit()).await,
            Ok(Ok(()))
        ) {
            // Do not let thirtyfour synchronously retry DELETE on drop. We own the process.
            let _ = self.driver.clone().leak();
            warn!("Chrome 세션 종료 실패. 전용 드라이버를 종료합니다.");
        }
        let _ = self.child.kill().await;
        #[cfg(windows)]
        if let Some(chrome) = self.background.take() {
            chrome.close().await;
        }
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
        if m.page_options {
            return self.page_cycle(c, db, wakes).await;
        }
        let channels = channels(c);
        let mut summary = Summary::default();
        if db.blocked("stock").await? > now() {
            summary.paused = true;
            return Ok(summary);
        }
        let mut pace = Pace::load(db).await?;
        let limit = pace.limit(m.concurrency);
        info!(effective = limit, ceiling = m.concurrency, "동시 조회 상한");
        // After an interrupted cycle, give the untouched tail its turn first.
        let mut ordered: Vec<_> = c.products.iter().collect();
        if let Some(key) = &pace.next
            && let Some(offset) = ordered.iter().position(|p| &p.key == key)
        {
            ordered.rotate_left(offset);
        }
        let mut clean = true;
        for (index, batch) in ordered.chunks(limit).enumerate() {
            if index != 0 {
                wait(
                    m.between_products_min_seconds,
                    m.between_products_max_seconds,
                )
                .await;
            }
            let mut items = batch.to_vec();
            for attempt in 1..=m.api_max_attempts {
                let replies = match self.fetch(&items, m).await {
                    Ok(replies) => replies,
                    Err(e) => {
                        pace.interrupt(db).await?;
                        return Err(e);
                    }
                };
                if let Some(delay) = replies.iter().filter_map(|r| r.cooldown(m)).max() {
                    let throttled = replies.iter().any(|r| r.status == 429);
                    let next_index = ((index + 1) * limit).min(ordered.len()) % ordered.len();
                    pace.next = Some(ordered[next_index].key.clone());
                    pace.pause(db, m.concurrency, throttled, delay).await?;
                    summary.paused = true;
                }
                let mut retry = vec![];
                for (p, r) in items.into_iter().zip(replies) {
                    if !summary.paused
                        && attempt < m.api_max_attempts
                        && (r.status == 0 || r.status >= 500)
                    {
                        clean = false;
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
        pace.finish(
            db,
            m.concurrency,
            clean && summary.confirmed == ordered.len() && ordered.len() >= limit,
        )
        .await?;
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
        let scheme = if std::env::var("RESTOCK_TEST_PIN").is_ok_and(|s| !s.is_empty()) {
            "https"
        } else {
            "http"
        };
        let origin = format!("{scheme}://127.0.0.1:{port}");
        let c = Config::load(std::path::Path::new(&std::env::var("RESTOCK_TEST_CONFIG")?))?;
        let tmp = tempfile::tempdir()?;
        let db = State::open(&tmp.path().join("fixture.sqlite")).await?;
        let wakes = Default::default();
        let b = Browser::launch(&c.monitor, &origin, &origin).await?;
        let mode = std::env::var("RESTOCK_TEST_MODE")?;
        if mode == "adaptive" {
            let path = tmp.path().join("fixture.sqlite");
            let mut db = db;
            for (expected, delay) in [(10, 7_200_000), (5, 3_600_000)] {
                let start = now();
                assert!(b.cycle(&c, &db, &wakes).await?.paused);
                db.pool.close().await;
                drop(db);
                db = State::open(&path).await?;
                assert!(db.blocked("stock").await? >= start + delay);
                assert_eq!(Pace::load(&db).await?.limit(20), expected);
                assert!(b.cycle(&c, &db, &wakes).await?.paused);
                // Expire only the disposable test clock's deadline. The server verifies
                // that the paused call above sent no traffic.
                sqlx::query("UPDATE pause SET until_ms=0 WHERE scope='stock'")
                    .execute(&db.pool)
                    .await?;
            }
            for expected in [5, 5, 6] {
                assert_eq!(b.cycle(&c, &db, &wakes).await?.confirmed, c.products.len());
                assert_eq!(Pace::load(&db).await?.limit(20), expected);
            }
            b.close().await;
            db.pool.close().await;
            return Ok(());
        }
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
                    1 => assert_eq!(
                        result?,
                        ("A".into(), "테스트 상품".into(), Stock::In.into())
                    ),
                    2 => assert_eq!(
                        result?,
                        ("B".into(), "테스트 상품".into(), Stock::Out.into())
                    ),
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

    // No config, credentials or external site required. Exercise an actual initial navigation.
    #[tokio::test]
    #[ignore = "requires Chrome and ChromeDriver, uses loopback only"]
    async fn document_429_before_stock() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", server.local_addr()?);
        let responder = tokio::spawn(async move {
            let mut pages = 0;
            loop {
                let (mut client, _) = server.accept().await.unwrap();
                let mut buf = [0; 2048];
                let n = client.read(&mut buf).await.unwrap();
                if n == 0 {
                    continue;
                }
                let response = if buf.starts_with(b"GET /fixture/products/1 ") {
                    pages += 1;
                    assert_eq!(pages, 1, "must not re-request the document to read headers");
                    "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 5400\r\nContent-Type: text/html\r\nContent-Length: 7\r\nConnection: close\r\n\r\nlimited"
                } else {
                    assert!(
                        !buf.starts_with(b"GET /n/v2/"),
                        "no stock fetch during a page block"
                    );
                    "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"
                };
                client.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("page.sqlite");
        let db = State::open(&path).await?;
        let link = Link::parse("https://brand.naver.com/fixture/products/1")?;
        let mut c = Config::desktop(
            vec![link.product("A", "fixture")?],
            path.clone(),
            3,
            false,
            false,
        )?;
        c.monitor.session_setup_wait_seconds = 0.;
        assert!(c.monitor.headless);
        let before = now();
        let b =
            Browser::launch(&c.monitor, &format!("{origin}/fixture/products/1"), &origin).await?;
        let result = b.inspect(&c.monitor, &link, &db).await;
        b.close().await;
        responder.abort();
        assert!(responder.await.unwrap_err().is_cancelled());
        db.pool.close().await;
        drop(db);
        let db = State::open(&path).await?;
        let deadline = db.blocked("stock").await?;
        assert!(
            deadline >= before + 5_400_000,
            "saved {}ms",
            deadline - before
        );
        assert_eq!(Pace::load(&db).await?.limit(3), 1);
        let denied = result.unwrap_err();
        assert!(denied.is::<PageDenied>());
        let message = denied.to_string();
        assert!(
            message.contains("상세 페이지") && message.contains("429"),
            "{message}"
        );
        c.monitor.chromedriver_path = Some("must-not-run".into());
        assert!(Browser::start(&c, &db).await?.is_none());
        assert!(
            Browser::discover(&c.monitor, &link, &db)
                .await
                .unwrap_err()
                .to_string()
                .contains("제한")
        );
        for table in ["stock", "pending"] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&db.pool)
                .await?;
            assert_eq!(count, 0);
        }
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
            (419, "", Some(900000)),
            (403, "", Some(900000)),
            (401, "2", Some(900000)),
            (429, "2", Some(1800000)),
            (429, "7200", Some(7200000)),
            (500, "2", None),
            (503, "3600", Some(3600000)),
            (503, "invalid", None),
        ] {
            let r: Reply = serde_json::from_value(json!({"status":status,"retry":retry})).unwrap();
            assert_eq!(r.cooldown(&m), delay);
        }
    }
}

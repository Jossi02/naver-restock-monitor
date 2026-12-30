//! End-to-end test on loopback only, with a normal page load and a local alert receiver.
use super::*;
use crate::{catalog::Catalog, notify::Sender};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn fixtures() -> Result<Vec<Value>> {
    if let Ok(path) = std::env::var("RESTOCK_REPLAY_FILE") {
        return Ok(serde_json::from_slice(&std::fs::read(path)?)?);
    }
    let mut items: Vec<_> = (1..=3)
        .map(|id| {
            json!({
                "id":id.to_string(),"productStatusType":"SALE","soldout":false,
                "optionCombinations":[
                    {"id":11,"optionName1":"Blue","optionName2":"240","stockQuantity":0},
                    {"id":12,"optionName1":"Blue","optionName2":"250","stockQuantity":1}
                ]
            })
        })
        .collect();
    items.push(json!({"id":"4","productStatusType":"SUSPENSION"}));
    Ok(items)
}

#[tokio::test]
#[ignore = "requires Chrome and ChromeDriver, uses loopback only"]
async fn page_restock() -> Result<()> {
    replay(false, false, true).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires a Linux display, Chrome and ChromeDriver, uses loopback only"]
async fn headed_page_restock() -> Result<()> {
    replay(false, true, false).await
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires Windows, Chrome and ChromeDriver, opens only a blank page"]
async fn background_driver_crash_cleanup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("test.sqlite");
    let db = State::open(&path).await?;
    let product =
        Link::parse("https://brand.naver.com/fixture/products/1")?.product("A", "fixture")?;
    let mut c = Config::desktop(vec![product], path, 1, false, false)?;
    c.monitor.page_options = true;
    c.monitor.background_chrome = true;
    c.monitor.headless = false;
    let mut b = Browser::launch(&c.monitor, "about:blank", "http://127.0.0.1").await?;
    let profile = b.background.as_ref().unwrap().profile.path().to_owned();
    b.child.kill().await?;
    // Only the dead session is exercised. Stop at the recovery timer, before a new launch.
    c.monitor.chromedriver_path = Some("disabled-for-test".into());
    let mut session = Some(b);
    let wakes = Default::default();
    let retry = Notify::new();
    let report = |s: crate::engine::Schedule| {
        if let Some(next) = s.next_check_ms {
            assert_eq!(s.failures, 1);
            assert!(next > now());
            retry.notify_one();
        }
    };
    tokio::select! {
        r = crate::engine::poll(&c, &db, &wakes, &mut session, false, &report) =>
            anyhow::bail!("monitor stopped after a driver crash: {r:?}"),
        r = timeout(Duration::from_secs(8), retry.notified()) => r?,
    }
    assert!(session.is_none());
    assert!(!profile.exists());
    assert!(db.next("desktop").await?.is_none());
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires Windows, Chrome and ChromeDriver, uses loopback only"]
async fn background_page_restock() -> Result<()> {
    replay(true, false, false).await
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires Windows, Chrome and ChromeDriver, uses loopback only"]
async fn background_selected_restock() -> Result<()> {
    replay(true, true, false).await
}

async fn replay(background: bool, selected_only: bool, headless: bool) -> Result<()> {
    let mut items = fixtures()?;
    let count = items.len();
    assert_eq!(count, 4);
    let rounds = std::env::var("RESTOCK_REPLAY_ROUNDS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(3);
    assert!(rounds >= 3);
    let ids = items
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let products = ids
        .iter()
        .map(|id| {
            Link::parse(&format!("https://brand.naver.com/fixture/products/{id}"))?
                .product("A", "fixture")
        })
        .collect::<Result<Vec<_>>>()?;
    let root = tempfile::tempdir()?;
    let app = Catalog::open(&root.path().join("test.sqlite")).await?;
    let db = &app.db;
    let mut c = Config::desktop(products, root.path().join("test.sqlite"), 3, false, false)?;
    c.monitor.page_options = true;
    c.monitor.background_chrome = background;
    c.monitor.headless = headless;
    c.monitor.session_setup_wait_seconds = 0.35;
    c.monitor.between_products_min_seconds = 0.;
    c.monitor.between_products_max_seconds = 0.;
    if selected_only {
        let mut settings = app.settings().await?;
        settings.page_options = true;
        app.configure(settings).await?;
        let product = &c.products[0];
        sqlx::query("INSERT INTO items VALUES(?,?,?,'A')")
            .bind(&product.key)
            .bind(&product.url)
            .bind(&product.name)
            .execute(&db.pool)
            .await?;
        items[0]["optionCombinations"][1]["stockQuantity"] = json!(0);
    }
    let target = &items[0]["optionCombinations"][0];
    assert_eq!(target["stockQuantity"], 0);
    let combinations = items
        .iter()
        .filter_map(|v| v["optionCombinations"].as_array())
        .flatten();
    let available = combinations
        .clone()
        .filter(|v| v["stockQuantity"].as_u64().unwrap() > 0)
        .count();
    let total = combinations.count();
    let expected = format!(
        "fixture · {} / {}",
        target["optionName1"].as_str().unwrap(),
        target["optionName2"].as_str().unwrap()
    );
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", server.local_addr()?);
    c.discord = Some(format!("{origin}/notify"));
    let sender = Sender::new("discord", &c)?;
    let alerts = Arc::new(AtomicUsize::new(0));
    let sent = alerts.clone();
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let responder = tokio::spawn(async move {
        loop {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut buf = vec![0u8; 16384];
            let mut len = 0;
            let req = loop {
                let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf[len..]))
                    .await;
                let Ok(Ok(n)) = n else { break None };
                if n == 0 {
                    break None;
                }
                len += n;
                let request = String::from_utf8_lossy(&buf[..len]);
                if let Some((headers, body)) = request.split_once("\r\n\r\n") {
                    let size = headers
                        .lines()
                        .find_map(|s| {
                            s.to_ascii_lowercase()
                                .strip_prefix("content-length: ")?
                                .parse()
                                .ok()
                        })
                        .unwrap_or(0usize);
                    if body.len() >= size {
                        break Some(request.into_owned());
                    }
                }
            };
            let Some(req) = req else { continue };
            let path = req.split_whitespace().nth(1).unwrap();
            let (mime, body) = if path == "/notify" {
                assert!(req.starts_with("POST "));
                assert!(req.contains(&expected));
                sent.fetch_add(1, Ordering::SeqCst);
                ("application/json", "{}".to_owned())
            } else if let Some(id) = path.strip_prefix("/fixture/products/") {
                assert!(ids.iter().any(|v| v == id));
                (
                    "text/html",
                    format!(
                        r#"<meta property="og:title" content="fixture"><script>fetch('/n/v2/channels/A/products/{id}').then(r=>r.json())</script>"#
                    ),
                )
            } else if let Some(id) = path.strip_prefix("/n/v2/channels/A/products/") {
                let idx = ids.iter().position(|i| i == id).unwrap();
                let iteration = seen.fetch_add(1, Ordering::SeqCst);
                assert_eq!(idx, iteration % count);
                if iteration == count {
                    items[0]["optionCombinations"][0]["stockQuantity"] = json!(1);
                    if selected_only {
                        items[0]["optionCombinations"][1]["stockQuantity"] = json!(1);
                    }
                }
                ("application/json", items[idx].to_string())
            } else {
                ("text/plain", String::new())
            };
            let message = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(message.as_bytes()).await;
        }
    });
    let b = Browser::launch(&c.monitor, "about:blank", &origin).await?;
    #[cfg(windows)]
    let profile = b
        .background
        .as_ref()
        .map(|chrome| chrome.profile.path().to_owned());
    let wakes = Default::default();
    let start = std::time::Instant::now();
    let result = async {
        if !headless {
            let devtools =
                thirtyfour::extensions::cdp::ChromeDevTools::new(b.driver.handle.clone());
            let cmd = devtools
                .execute_cdp("Browser.getBrowserCommandLine")
                .await?;
            let args = cmd["arguments"]
                .as_array()
                .context("missing Chrome arguments")?;
            assert!(args.iter().any(|a| a == "--enable-automation"));
            assert!(
                !args
                    .iter()
                    .any(|a| a.as_str().unwrap().starts_with("--headless"))
            );
        }
        for round in 0..rounds {
            let summary = b.cycle(&c, db, &wakes).await?;
            ensure!(
                summary.confirmed == 3 && !summary.paused,
                "round {round}: {summary:?}"
            );
            if selected_only && round == 0 {
                let row = app.list().await?.remove(0);
                let v = &row.variants[0];
                app.set_variant_alerts(&row.key, Some([(v.id.clone(), v.label.clone())].into()))
                    .await?;
            }
            sender
                .run(db, &c.notifications, &Notify::new(), true)
                .await?;
            let expected = usize::from(round > 0);
            assert_eq!(requests.load(Ordering::SeqCst), count * (round + 1));
            assert_eq!(alerts.load(Ordering::SeqCst), expected);
            assert_eq!(app.history().await?.len(), expected);
            assert!(db.next("discord").await?.is_none());
            if round == 1 {
                let job = db.next("desktop").await?.unwrap();
                assert_eq!(job.name, app.history().await?[0].1);
                db.remove(job.id).await?;
            }
            assert!(db.next("desktop").await?.is_none());
            let totals: (i64, i64) = sqlx::query_as(
                "SELECT count(*),sum(json_extract(j.value,'$.available'))
                 FROM option_stock, json_each(variants) j",
            )
            .fetch_one(&db.pool)
            .await?;
            let restocked = expected * if selected_only { 2 } else { 1 };
            assert_eq!(totals, (total as i64, (available + restocked) as i64));
            if round < 3 || (round + 1) % 10 == 0 || round + 1 == rounds {
                println!(
                    "round={} options={} available={} alerts={} elapsed={:.1}s",
                    round + 1,
                    totals.0,
                    totals.1,
                    expected,
                    start.elapsed().as_secs_f64()
                );
            }
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    b.close().await;
    #[cfg(windows)]
    if background {
        assert!(
            !profile.unwrap().exists(),
            "temporary profile left behind after close"
        );
    }
    responder.abort();
    assert!(responder.await.unwrap_err().is_cancelled());
    db.pool.close().await;
    result
}

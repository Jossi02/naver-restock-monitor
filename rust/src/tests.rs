use crate::{
    config::{Config, Product},
    state::{State, Stock, now},
};
use anyhow::Result;
use std::fs;
use tempfile::tempdir;

fn config(yaml: &str) -> Result<Config> {
    let dir = tempdir()?;
    let path = dir.path().join("test.yaml");
    fs::write(&path, yaml)?;
    fs::write(
        dir.path().join(".env"),
        "DISCORD_WEBHOOK_URL=https://discord.com/api/webhooks/123/fixture",
    )?;
    Config::load(&path)
}

const MULTI: &str = r#"
stores:
  - slug: alpha
    channel_id: A
    products:
      - name: 가
        url: https://m.brand.naver.com/alpha/products/123?src=app
  - slug: beta
    channel_id: B
    products:
      - {name: 나, id: '123'}
notifications: {discord_enabled: true}
"#;

#[test]
fn multi_store_identity_and_urls() -> Result<()> {
    let c = config(MULTI)?;
    assert_eq!(
        c.products[0].url,
        "https://brand.naver.com/alpha/products/123"
    );
    assert_eq!(
        c.products[1].path,
        "/n/v2/channels/B/products/123?withWindow=false"
    );
    assert_eq!(c.products[0].key, "A/123");
    assert_eq!(c.products[1].key, "B/123");
    assert_eq!(c.monitor.concurrency, 3);
    assert!(!c.monitor.page_options);
    assert!(
        config(&format!("{MULTI}monitor: {{page_options: true}}"))?
            .monitor
            .page_options
    );
    assert!(config(&MULTI.replace("channel_id: B", "channel_id: A")).is_err());
    for bad in [
        "brand.naver.com.evil",
        "user@brand.naver.com",
        "other.example",
    ] {
        assert!(config(&MULTI.replace("m.brand.naver.com", bad)).is_err());
    }
    assert!(config(&MULTI.replace("/alpha/", "/beta/")).is_err());
    assert!(config(&MULTI.replace("/123?", "/../123?")).is_err());
    Ok(())
}

#[test]
fn limits_and_v1_yaml() -> Result<()> {
    let base = include_str!("../../config.example.yaml");
    let c = config(base)?;
    assert!(c.database.ends_with("var/state.json.rust.sqlite"));
    for n in [1, 4, 10, 20] {
        let c = config(&format!("{MULTI}monitor: {{concurrency: {n}}}"))?;
        assert_eq!(c.monitor.concurrency, n);
    }
    for n in [0, 21] {
        assert!(config(&format!("{MULTI}monitor: {{concurrency: {n}}}")).is_err());
    }
    assert!(config(&format!("{MULTI}monitor: {{interval_min_seconds: 19}}")).is_err());
    let items = (1..=1000)
        .map(|i| format!("  - {{name: example, id: '{i}'}}\n"))
        .collect::<String>();
    let large = format!(
        "store: {{slug: alpha, channel_id: A}}\nproducts:\n{items}notifications: {{discord_enabled: true}}\n"
    );
    assert_eq!(config(&large)?.products.len(), 1000);
    Ok(())
}

pub fn item(key: &str) -> Product {
    Product {
        key: key.into(),
        name: key.into(),
        url: format!("https://brand.naver.com/{key}"),
        path: String::new(),
    }
}

#[tokio::test]
async fn transition_and_delivery_identity() -> Result<()> {
    let d = tempdir()?;
    let db = State::open(&d.path().join("state.sqlite")).await?;
    let a = item("A/123");
    let b = item("B/123");
    let channels = &["discord", "telegram"];
    let record = |p, stock| db.record(p, stock, false, channels, now());
    assert!(!record(&a, Stock::Out).await?);
    assert!(!record(&b, Stock::In).await?);
    assert!(!record(&a, Stock::Unknown).await?);
    assert!(record(&a, Stock::In).await?);
    assert!(!record(&a, Stock::In).await?);
    let old = db.next("discord").await?.unwrap();
    assert_eq!(old.name, a.name);
    assert!(!record(&a, Stock::Out).await?);
    assert!(db.next("discord").await?.is_none());
    assert!(record(&a, Stock::In).await?);
    assert!(!db.reserve(&old, now()).await?);
    db.remove(old.id).await?;
    assert_ne!(db.next("discord").await?.unwrap().id, old.id);
    db.retain(&[a], &["telegram"]).await?;
    assert!(db.next("discord").await?.is_none());
    assert!(db.next("telegram").await?.is_some());
    db.retain(&[b], channels).await?;
    assert!(db.next("telegram").await?.is_none());
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn lock_restart_and_deadlines() -> Result<()> {
    let d = tempdir()?;
    let path = d.path().join("db.sqlite");
    let db = State::open(&path).await?;
    assert!(State::open(&path).await.is_err());
    let product = item("A/1");
    assert!(
        db.record(&product, Stock::In, true, &["discord", "telegram"], now())
            .await?
    );
    let deadline = now() + 30000;
    db.pause("discord", deadline).await?;
    db.pause("stock", deadline + 500).await?;
    db.pause("stock", deadline).await?;
    let job = db.next("discord").await?.unwrap();
    assert!(db.reserve(&job, deadline - 200).await?);
    assert!(!db.reserve(&job, deadline).await?);
    db.pool.close().await;
    drop(db);
    let db = State::open(&path).await?;
    let job = db.next("discord").await?.unwrap();
    assert_eq!(job.attempt, 1);
    assert_eq!(job.due, deadline);
    assert!(db.next("telegram").await?.unwrap().due < deadline);
    assert_eq!(db.blocked("stock").await?, deadline + 500);
    assert!(
        !db.record(&product, Stock::In, true, &["discord"], now())
            .await?
    );
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn stock_and_notifications_rollback_together() -> Result<()> {
    let d = tempdir()?;
    let db = State::open(&d.path().join("db.sqlite")).await?;
    let product = item("A/1");
    db.record(&product, Stock::Out, false, &[], now()).await?;
    sqlx::query(
        "CREATE TRIGGER reject BEFORE INSERT ON pending WHEN NEW.channel='telegram'
        BEGIN SELECT RAISE(ABORT,'fixture'); END",
    )
    .execute(&db.pool)
    .await?;
    assert!(
        db.record(&product, Stock::In, false, &["discord", "telegram"], now())
            .await
            .is_err()
    );
    assert!(db.next("discord").await?.is_none());
    assert!(
        db.record(&product, Stock::In, false, &["discord"], now())
            .await?
    );
    db.pool.close().await;
    Ok(())
}

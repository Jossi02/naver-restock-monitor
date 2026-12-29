use crate::{
    browser::Browser,
    config::{Config, Link, Product},
    state::{State, Stock, now},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub struct Catalog {
    pub db: State,
    path: PathBuf,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Settings {
    pub concurrency: usize,
    pub discord: bool,
    pub telegram: bool,
}

#[derive(Serialize)]
pub struct Row {
    pub key: String,
    pub name: String,
    pub url: String,
    pub available: Option<bool>,
    pub checked: Option<i64>,
}

impl Catalog {
    pub async fn open(path: &Path) -> Result<Self> {
        let db = State::open(path).await?;
        sqlx::raw_sql("
            CREATE TABLE IF NOT EXISTS items(
                product TEXT PRIMARY KEY,url TEXT UNIQUE NOT NULL,name TEXT NOT NULL,channel TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS preferences(
                id INTEGER PRIMARY KEY, concurrency INTEGER NOT NULL, discord INTEGER NOT NULL, telegram INTEGER NOT NULL);
            INSERT OR IGNORE INTO preferences VALUES(1,3,0,0);
            CREATE TABLE IF NOT EXISTS history(id INTEGER PRIMARY KEY,name TEXT NOT NULL,at INTEGER NOT NULL);
            CREATE TRIGGER IF NOT EXISTS desktop_alert AFTER INSERT ON pending WHEN NEW.channel='desktop'
            BEGIN
                INSERT INTO history VALUES(NEW.id,NEW.name,NEW.due);
                DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY id DESC LIMIT 50);
            END;
        ").execute(&db.pool).await?;
        Ok(Self {
            db,
            path: path.into(),
        })
    }

    pub async fn settings(&self) -> Result<Settings> {
        let (concurrency, discord, telegram) = sqlx::query_as::<_, (u32, bool, bool)>(
            "SELECT concurrency,discord,telegram FROM preferences WHERE id=1",
        )
        .fetch_one(&self.db.pool)
        .await?;
        Ok(Settings {
            concurrency: concurrency as usize,
            discord,
            telegram,
        })
    }

    pub async fn configure(&self, s: Settings) -> Result<()> {
        self.config(vec![], s)?;
        sqlx::query("UPDATE preferences SET concurrency=?, discord=?,telegram=? WHERE id=1")
            .bind(s.concurrency as i64)
            .bind(s.discord)
            .bind(s.telegram)
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }
    fn config(&self, items: Vec<Product>, s: Settings) -> Result<Config> {
        Config::desktop(
            items,
            self.path.clone(),
            s.concurrency,
            s.discord,
            s.telegram,
        )
    }
    pub async fn monitor(&self) -> Result<Config> {
        let rows = sqlx::query_as::<_, (String, String, String)>(
            "SELECT url,channel,name FROM items ORDER BY rowid",
        )
        .fetch_all(&self.db.pool)
        .await?;
        ensure!(!rows.is_empty(), "상품을 먼저 등록하세요.");
        let products = rows
            .into_iter()
            .map(|(url, channel, name)| Link::parse(&url)?.product(&channel, &name))
            .collect::<Result<Vec<_>>>()?;
        self.config(products, self.settings().await?)
    }
    pub async fn list(&self) -> Result<Vec<Row>> {
        let rows = sqlx::query_as::<_, (String, String, String, Option<bool>, Option<i64>)>(
            "SELECT items.product,name,url,observed,checked_ms
            FROM items LEFT JOIN stock USING(product) ORDER BY items.rowid DESC",
        )
        .fetch_all(&self.db.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(key, name, url, available, checked)| Row {
                key,
                name,
                url,
                available,
                checked,
            })
            .collect())
    }
    pub async fn history(&self) -> Result<Vec<(i64, String, i64)>> {
        Ok(
            sqlx::query_as("SELECT id,name,at FROM history ORDER BY id DESC")
                .fetch_all(&self.db.pool)
                .await?,
        )
    }

    pub async fn register(&self, raw: &str) -> Result<String> {
        let link = Link::parse(raw)?;
        let duplicate: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM items WHERE url=?)")
            .bind(link.url())
            .fetch_one(&self.db.pool)
            .await?;
        ensure!(!duplicate, "이미 등록된 상품입니다.");
        let mut settings = self.settings().await?;
        settings.discord = false;
        settings.telegram = false;
        let monitor = self.config(vec![], settings)?.monitor;
        let (channel, name, stock) = Browser::discover(&monitor, &link, &self.db).await?;
        self.insert(&link, &channel, &name, stock).await?;
        Ok(name)
    }

    async fn insert(&self, link: &Link, channel: &str, name: &str, stock: Stock) -> Result<()> {
        let product = link.product(channel, name)?;
        ensure!(stock != Stock::Unknown, "재고 미확인");
        let mut tx = self.db.pool.begin().await?;
        let result =
            sqlx::query("INSERT OR IGNORE INTO items(product,url,name,channel) VALUES(?,?,?,?)")
                .bind(&product.key)
                .bind(product.url)
                .bind(product.name)
                .bind(channel)
                .execute(&mut *tx)
                .await?;
        ensure!(result.rows_affected() == 1, "이미 등록된 상품입니다.");
        sqlx::query("INSERT INTO stock(product,confirmed,observed,checked_ms) VALUES(?,?,?,?)")
            .bind(&product.key)
            .bind(stock == Stock::In)
            .bind(stock == Stock::In)
            .bind(now())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    pub async fn remove(&self, key: &str) -> Result<()> {
        let mut tx = self.db.pool.begin().await?;
        for sql in [
            "DELETE FROM items WHERE product=?",
            "DELETE FROM pending WHERE product=?",
            "DELETE FROM stock WHERE product=?",
        ] {
            sqlx::query(sql).bind(key).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_canonical_brand_product_links_are_used() -> Result<()> {
        let target = "https://brand.naver.com/shop-name/products/42";
        assert_eq!(
            Link::parse(" https://m.brand.naver.com/shop-name/products/42/?ref=x#frag ")?.url(),
            target
        );
        for url in [
            "http://brand.naver.com/shop/products/42",
            "https://brand.naver.com.example.com/shop/products/42",
            "https://brand.naver.com@host/shop/products/42",
            "https://brand.naver.com/shop/products/42/extra",
            "https://brand.naver.com/shop/products/%2f",
            "https://brand.naver.com/../products/42",
            "https://127.0.0.1/shop/products/42",
        ] {
            assert!(Link::parse(url).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn subscriptions_persist_until_removed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.sqlite");
        let c = Catalog::open(&path).await?;
        assert!(c.monitor().await.is_err());
        let mut s = c.settings().await?;
        s.concurrency = 21;
        assert!(c.configure(s).await.is_err());
        s.concurrency = 10;
        c.configure(s).await?;
        assert_eq!(c.settings().await?.concurrency, 10);
        s.concurrency = 20;
        c.configure(s).await?;
        let link = Link::parse("https://m.brand.naver.com/example/products/123?ref=1")?;
        c.insert(&link, "A", "이름", Stock::Out).await?;
        assert!(c.register(&link.url()).await.is_err());
        assert!(c.insert(&link, "B", "duplicate", Stock::In).await.is_err());
        assert!(c.history().await?.is_empty());
        let config = c.monitor().await?;
        c.db.pause("stock", now() + 60000).await?;
        let stopped = std::sync::atomic::AtomicBool::new(false);
        crate::engine::run(&config, &c.db, false, async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            stopped.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        })
        .await?;
        assert!(stopped.load(std::sync::atomic::Ordering::Relaxed));
        let p = &config.products[0];
        assert_eq!(config.monitor.concurrency, 20);
        assert_eq!(p.url, "https://brand.naver.com/example/products/123");
        assert!(
            c.db.record(
                p,
                Stock::In,
                false,
                &crate::notify::channels(&config),
                now()
            )
            .await?
        );
        assert!(
            !c.db
                .record(p, Stock::In, false, &["desktop"], now())
                .await?
        );
        c.db.pool.close().await;
        drop(c);
        let c = Catalog::open(&path).await?;
        assert_eq!(c.list().await?[0].available, Some(true));
        assert_eq!(c.history().await?.len(), 1);
        assert_eq!(c.settings().await?.concurrency, 20);
        assert_eq!(c.db.next("desktop").await?.unwrap().name, "이름");
        c.remove(&p.key).await?;
        assert!(c.list().await?.is_empty());
        assert!(c.db.next("desktop").await?.is_none());
        c.insert(&link, "A", "이름", Stock::In).await?;
        assert_eq!(c.history().await?.len(), 1);
        c.db.pool.close().await;
        Ok(())
    }
}

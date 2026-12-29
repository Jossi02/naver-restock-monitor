use crate::{
    browser::Browser,
    config::{Config, Link, Monitor, Product},
    options::{AlertSelection, Snapshot, Variant},
    state::{State, Stock, now},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub struct Catalog {
    pub db: State,
    path: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Interval {
    pub min_seconds: u32,
    pub max_seconds: u32,
}

impl Default for Interval {
    fn default() -> Self {
        let m = Monitor::default();
        Self {
            min_seconds: m.interval_min_seconds as u32,
            max_seconds: m.interval_max_seconds as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub interval: Interval,
    #[serde(default)]
    pub page_options: bool,
    #[serde(default)]
    pub background_chrome: bool,
    pub concurrency: usize,
    pub discord: bool,
    pub telegram: bool,
}

#[derive(Serialize)]
pub struct Row {
    pub variants: Vec<Variant>,
    pub selected: Option<AlertSelection>,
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
            CREATE TABLE IF NOT EXISTS polling_interval(
                id INTEGER PRIMARY KEY CHECK(id=1), min_seconds INTEGER NOT NULL, max_seconds INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS page_mode(id INTEGER PRIMARY KEY CHECK(id=1));
            CREATE TABLE IF NOT EXISTS background_chrome(id INTEGER PRIMARY KEY CHECK(id=1));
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
        let (concurrency, discord, telegram, min, max, background_chrome, page_options) =
            sqlx::query_as::<_, (u32, bool, bool, Option<u32>, Option<u32>, bool, bool)>(
                "SELECT concurrency,discord,telegram,min_seconds,max_seconds,
                EXISTS(SELECT 1 FROM background_chrome), EXISTS(SELECT 1 FROM page_mode)
             FROM preferences LEFT JOIN polling_interval USING(id) WHERE id=1",
            )
            .fetch_one(&self.db.pool)
            .await?;
        Ok(Settings {
            interval: min
                .zip(max)
                .map(|(min_seconds, max_seconds)| Interval {
                    min_seconds,
                    max_seconds,
                })
                .unwrap_or_default(),
            background_chrome,
            page_options,
            concurrency: concurrency as usize,
            discord,
            telegram,
        })
    }

    pub async fn configure(&self, s: Settings) -> Result<()> {
        self.config(vec![], s)?;
        let mut tx = self.db.pool.begin().await?;
        sqlx::query("INSERT OR REPLACE INTO polling_interval VALUES(1,?,?)")
            .bind(s.interval.min_seconds)
            .bind(s.interval.max_seconds)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE preferences SET concurrency=?, discord=?,telegram=? WHERE id=1")
            .bind(s.concurrency as i64)
            .bind(s.discord)
            .bind(s.telegram)
            .execute(&mut *tx)
            .await?;
        sqlx::query(if s.background_chrome {
            "INSERT OR IGNORE INTO background_chrome VALUES(1)"
        } else {
            "DELETE FROM background_chrome"
        })
        .execute(&mut *tx)
        .await?;
        if s.page_options {
            sqlx::query("INSERT OR IGNORE INTO page_mode VALUES(1)")
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("DELETE FROM page_mode")
                .execute(&mut *tx)
                .await?;
            State::clear_options_in(&mut tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    fn config(&self, items: Vec<Product>, s: Settings) -> Result<Config> {
        let mut c = Config::desktop(
            items,
            self.path.clone(),
            s.concurrency,
            s.discord,
            s.telegram,
        )?;
        c.monitor.interval_min_seconds = f64::from(s.interval.min_seconds);
        c.monitor.interval_max_seconds = f64::from(s.interval.max_seconds);
        c.monitor.validate_interval()?;
        c.monitor.page_options = s.page_options;
        ensure!(
            !s.background_chrome || cfg!(windows),
            "일반 Chrome 백그라운드 실행은 Windows에서만 지원합니다."
        );
        c.monitor.background_chrome = s.background_chrome;
        c.monitor.headless = !s.background_chrome;
        Ok(c)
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
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                Option<bool>,
                Option<i64>,
                Option<String>,
                Option<String>,
            ),
        >(
            "SELECT items.product,name,url,observed,checked_ms,variants,selected
            FROM items LEFT JOIN stock USING(product) LEFT JOIN option_stock USING(product)
            LEFT JOIN option_alerts USING(product) ORDER BY items.rowid DESC",
        )
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter()
            .map(|(key, name, url, available, checked, variants, selected)| {
                Ok(Row {
                    selected: selected.as_deref().map(serde_json::from_str).transpose()?,
                    variants: if available.is_some() {
                        serde_json::from_str(variants.as_deref().unwrap_or("[]"))?
                    } else {
                        vec![]
                    },
                    key,
                    name,
                    url,
                    available,
                    checked,
                })
            })
            .collect()
    }
    pub async fn set_variant_alerts(
        &self,
        key: &str,
        selected: Option<AlertSelection>,
    ) -> Result<()> {
        let mut tx = self.db.pool.begin().await?;
        let variants = sqlx::query_scalar::<_, Option<String>>(
            "SELECT CASE WHEN observed IS NOT NULL AND EXISTS(SELECT 1 FROM page_mode)
                    THEN variants END FROM items JOIN stock USING(product)
                    LEFT JOIN option_stock USING(product) WHERE product=?",
        )
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| anyhow::anyhow!("등록된 상품을 찾을 수 없습니다."))?;
        if let Some(selection) = selected {
            ensure!(!selection.is_empty(), "알림을 받을 옵션을 선택하세요.");
            let current: Vec<Variant> = serde_json::from_str(variants.as_deref().unwrap_or("[]"))?;
            let keep: Vec<_> = current
                .iter()
                .filter(|v| selection.get(&v.id) == Some(&v.label))
                .map(|v| format!("{key}#{}", v.id))
                .collect();
            ensure!(
                keep.len() == selection.len(),
                "옵션 목록이 변경됐습니다. 재고를 확인한 뒤 다시 선택하세요."
            );
            sqlx::query("INSERT INTO option_alerts VALUES(?,?) ON CONFLICT(product) DO UPDATE SET selected=excluded.selected")
                .bind(key).bind(serde_json::to_string(&selection)?).execute(&mut *tx).await?;
            State::retain_variant_jobs(&mut tx, key, &keep).await?;
        } else {
            sqlx::query("DELETE FROM option_alerts WHERE product=?")
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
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

    async fn insert(
        &self,
        link: &Link,
        channel: &str,
        name: &str,
        observation: impl Into<Snapshot>,
    ) -> Result<()> {
        let Snapshot { stock, variants } = observation.into();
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
        if !variants.is_empty() {
            sqlx::query("INSERT INTO option_stock VALUES(?,?)")
                .bind(&product.key)
                .bind(serde_json::to_string(&variants)?)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
    pub async fn remove(&self, key: &str) -> Result<()> {
        let mut tx = self.db.pool.begin().await?;
        sqlx::query("DELETE FROM pending WHERE instr(product,?||'#')=1")
            .bind(key)
            .execute(&mut *tx)
            .await?;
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
    fn observed(a: bool, b: bool) -> Snapshot {
        Snapshot {
            stock: Stock::In,
            variants: vec![
                Variant {
                    id: "10".into(),
                    label: "블랙 / 240".into(),
                    available: a,
                },
                Variant {
                    id: "20".into(),
                    label: "블랙 / 250".into(),
                    available: b,
                },
                Variant {
                    id: "30".into(),
                    label: "화이트 / 230".into(),
                    available: true,
                },
            ],
        }
    }

    #[tokio::test]
    async fn interval_defaults_persist_and_invalid_edits_are_atomic() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("interval.sqlite");
        let app = Catalog::open(&path).await?;
        let mut settings = app.settings().await?;
        assert_eq!(
            settings.interval,
            Interval {
                min_seconds: 300,
                max_seconds: 600
            }
        );
        settings.interval = Interval {
            min_seconds: 60,
            max_seconds: 60,
        };
        settings.page_options = true;
        app.configure(settings).await?;
        app.db.pool.close().await;
        drop(app);
        let app = Catalog::open(&path).await?;
        let saved = app.settings().await?;
        assert_eq!(saved.interval, settings.interval);
        let m = app.config(vec![], saved)?.monitor;
        assert_eq!((m.interval_min_seconds, m.interval_max_seconds), (60., 60.));
        for (min_seconds, max_seconds) in [(19, 60), (120, 60), (60, 31_536_001)] {
            settings.interval = Interval {
                min_seconds,
                max_seconds,
            };
            settings.page_options = false;
            assert!(app.configure(settings).await.is_err());
            assert_eq!(app.settings().await?.interval, saved.interval);
            assert!(app.settings().await?.page_options);
        }
        settings.interval = Interval {
            min_seconds: 20,
            max_seconds: 90,
        };
        app.configure(settings).await?;
        let m = app.config(vec![], app.settings().await?)?.monitor;
        assert_eq!((m.interval_min_seconds, m.interval_max_seconds), (20., 90.));
        Ok(())
    }

    #[tokio::test]
    async fn background_chrome_is_opt_in_and_independent_of_page_mode() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("desktop.sqlite");
        let app = Catalog::open(&path).await?;
        let mut s: Settings = serde_json::from_value(serde_json::json!({
            "concurrency": 3, "discord": false, "telegram": false
        }))?;
        assert!(!s.background_chrome && !app.settings().await?.background_chrome);
        assert_eq!(s.interval, Interval::default());
        assert!(app.config(vec![], s)?.monitor.headless);
        s.background_chrome = true;
        if !cfg!(windows) {
            assert!(app.configure(s).await.is_err());
            assert!(!app.settings().await?.background_chrome);
            return Ok(());
        }
        app.configure(s).await?;
        app.db.pool.close().await;
        drop(app);
        let app = Catalog::open(&path).await?;
        let mut s = app.settings().await?;
        let m = app.config(vec![], s)?.monitor;
        assert!(m.background_chrome && !m.headless && !m.page_options);
        s.page_options = true;
        s.background_chrome = false;
        app.configure(s).await?;
        let m = app.config(vec![], app.settings().await?)?.monitor;
        assert!(m.page_options && m.headless && !m.background_chrome);
        Ok(())
    }

    async fn with_variants(path: &Path) -> Result<(Catalog, Product)> {
        let app = Catalog::open(path).await?;
        let mut settings = app.settings().await?;
        settings.page_options = true;
        app.configure(settings).await?;
        let link = Link::parse("https://brand.naver.com/shop/products/123")?;
        app.insert(&link, "A", "상품", observed(false, false))
            .await?;
        let product = app.monitor().await?.products.remove(0);
        Ok((app, product))
    }

    #[tokio::test]
    async fn selected_variants_persist_and_filter_every_channel() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("alerts.sqlite");
        let (app, p) = with_variants(&path).await?;
        assert!(app.list().await?[0].selected.is_none());
        let selection = AlertSelection::from([
            ("10".into(), "블랙 / 240".into()),
            ("30".into(), "화이트 / 230".into()),
        ]);
        app.set_variant_alerts(&p.key, Some(selection.clone()))
            .await?;
        app.db.pool.close().await;
        drop(app);
        let app = Catalog::open(&path).await?;
        assert_eq!(app.list().await?[0].selected.as_ref(), Some(&selection));
        let channels = ["desktop", "discord", "telegram"];
        let observe = async |s: Snapshot| {
            app.db
                .record_snapshot(&p, &s, false, &channels, now())
                .await
        };
        assert!(!observe(observed(false, true)).await?);
        assert!(app.history().await?.is_empty());
        assert!(app.list().await?[0].variants[1].available);
        let mut both = observed(true, true);
        both.variants.reverse();
        assert!(observe(both).await?);
        assert!(!observe(observed(true, true)).await?);
        for channel in channels {
            let job = app.db.next(channel).await?.unwrap();
            assert_eq!(job.name, "상품 · 블랙 / 240");
            app.db.remove(job.id).await?;
            assert!(app.db.next(channel).await?.is_none());
        }
        assert_eq!(app.history().await?.len(), 1);
        app.set_variant_alerts(&p.key, None).await?;
        assert!(!observe(observed(true, true)).await?);
        assert!(!observe(observed(true, false)).await?);
        assert!(observe(observed(true, true)).await?);
        assert_eq!(
            app.db.next("telegram").await?.unwrap().name,
            "상품 · 블랙 / 250"
        );
        Ok(())
    }

    #[tokio::test]
    async fn changing_selection_prunes_only_that_products_pending_jobs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (app, p) = with_variants(&dir.path().join("jobs.sqlite")).await?;
        let link = Link::parse("https://brand.naver.com/other/products/123")?;
        app.insert(&link, "B", "다른 상품", observed(false, false))
            .await?;
        let other = link.product("B", "다른 상품")?;
        let channels = ["desktop", "discord", "telegram"];
        for product in [&p, &other] {
            assert!(
                app.db
                    .record_snapshot(product, &observed(true, true), false, &channels, now())
                    .await?
            );
        }
        let selected = AlertSelection::from([("20".into(), "블랙 / 250".into())]);
        app.set_variant_alerts(&p.key, Some(selected.clone()))
            .await?;
        for bad in [
            AlertSelection::new(),
            [("10".into(), "잘못된 이름".into())].into(),
            [("99".into(), "블랙 / 250".into())].into(),
        ] {
            assert!(app.set_variant_alerts(&p.key, Some(bad)).await.is_err());
        }
        assert!(
            app.set_variant_alerts("missing", Some(selected.clone()))
                .await
                .is_err()
        );
        let rows = app.list().await?;
        assert!(rows[0].selected.is_none());
        assert_eq!(rows[1].selected.as_ref(), Some(&selected));
        for channel in channels {
            let names: Vec<String> =
                sqlx::query_scalar("SELECT name FROM pending WHERE channel=? ORDER BY id")
                    .bind(channel)
                    .fetch_all(&app.db.pool)
                    .await?;
            assert_eq!(
                names,
                [
                    "상품 · 블랙 / 250",
                    "다른 상품 · 블랙 / 240",
                    "다른 상품 · 블랙 / 250"
                ]
            );
        }
        app.remove(&p.key).await?;
        app.insert(&Link::parse(&p.url)?, "A", "재등록", observed(false, false))
            .await?;
        assert!(app.list().await?.iter().all(|row| row.selected.is_none()));
        Ok(())
    }

    #[tokio::test]
    async fn selected_alerts_never_expand_when_options_change_or_disappear() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (app, p) = with_variants(&dir.path().join("changed.sqlite")).await?;
        let selected = AlertSelection::from([("10".into(), "블랙 / 240".into())]);
        app.set_variant_alerts(&p.key, Some(selected.clone()))
            .await?;
        let observe = async |s: Snapshot| {
            app.db
                .record_snapshot(&p, &s, false, &["desktop"], now())
                .await
        };
        assert!(!observe(Stock::Unknown.into()).await?);
        assert!(
            app.set_variant_alerts(&p.key, Some(selected.clone()))
                .await
                .is_err()
        );
        for available in [false, true] {
            let mut replaced = observed(available, available);
            replaced.variants[0].label = "그린 / 240".into();
            replaced.variants[1].label = "블랙 / 240".into();
            assert!(!observe(replaced).await?);
        }
        assert!(!observe(Stock::Out.into()).await?);
        assert!(!observe(Stock::In.into()).await?);
        assert!(!observe(observed(false, false)).await?);
        let mut settings = app.settings().await?;
        settings.page_options = false;
        app.configure(settings).await?;
        assert_eq!(app.list().await?[0].selected.as_ref(), Some(&selected));
        assert!(!observe(Stock::Out.into()).await?);
        assert!(!observe(Stock::In.into()).await?);
        settings.page_options = true;
        app.configure(settings).await?;
        assert!(!observe(observed(false, false)).await?);
        assert!(app.history().await?.is_empty());
        assert!(observe(observed(true, true)).await?);
        assert_eq!(app.history().await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn variant_jobs_survive_restart_and_are_cancelled_individually() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("legacy.sqlite");
        let app = Catalog::open(&path).await?;
        let mut s = app.settings().await?;
        assert!(!s.page_options);
        s.page_options = true;
        app.configure(s).await?;
        let link = Link::parse("https://brand.naver.com/demo/products/123")?;
        app.insert(&link, "A", "상품", observed(false, false))
            .await?;
        let c = app.monitor().await?;
        assert!(c.monitor.page_options);
        let p = &c.products[0];
        let channels = ["desktop", "discord", "telegram"];
        assert_eq!(app.list().await?[0].variants.len(), 3);
        assert!(app.history().await?.is_empty());
        app.db
            .record(p, Stock::Unknown, false, &channels, now())
            .await?;
        assert!(app.list().await?[0].variants.is_empty());
        app.db.pool.close().await;
        drop(app);
        let app = Catalog::open(&path).await?;
        assert!(app.settings().await?.page_options);
        let mut both = observed(true, true);
        both.variants.reverse();
        assert!(
            app.db
                .record_snapshot(p, &both, false, &channels, now())
                .await?
        );
        app.db.retain(&c.products, &channels).await?;
        let count =
            || sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM pending").fetch_one(&app.db.pool);
        assert_eq!(count().await?, 6);
        assert_eq!(app.history().await?.len(), 2);
        assert!(
            !app.db
                .record_snapshot(p, &both, false, &channels, now())
                .await?
        );
        assert_eq!(count().await?, 6);
        app.db
            .record_snapshot(p, &observed(false, true), false, &channels, now())
            .await?;
        assert_eq!(count().await?, 3);
        assert_eq!(
            app.db.next("discord").await?.unwrap().name,
            "상품 · 블랙 / 250"
        );
        app.remove(&p.key).await?;
        assert_eq!(count().await?, 0);
        app.insert(&link, "A", "상품", observed(false, true))
            .await?;
        assert!(
            app.db
                .record_snapshot(p, &both, false, &channels, now())
                .await?
        );
        s.page_options = false;
        app.configure(s).await?;
        assert!(app.list().await?[0].variants.is_empty());
        assert_eq!(count().await?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn changed_labels_and_deleted_variants_are_new_baselines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = Catalog::open(&dir.path().join("test.sqlite")).await?;
        let p = crate::tests::item("A/1");
        let observe = async |snapshot: &Snapshot| {
            app.db
                .record_snapshot(&p, snapshot, true, &["desktop"], now())
                .await
        };
        assert!(!observe(&observed(false, false)).await?);
        let mut updated = observed(true, true);
        updated.variants[0].label = "레드 / 240".into();
        updated.variants.remove(1);
        assert!(!observe(&updated).await?);
        assert!(!observe(&observed(true, true)).await?);
        assert!(app.history().await?.is_empty());
        Ok(())
    }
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

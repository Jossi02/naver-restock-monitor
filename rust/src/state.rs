use crate::config::Product;
use crate::options::{AlertSelection, Snapshot, Variant};
use anyhow::{Context, Result};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use std::{
    fs::File,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub fn ms(seconds: f64) -> i64 {
    (seconds * 1000.).ceil() as i64
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stock {
    Out,
    In,
    Unknown,
}

pub fn transition(before: Option<bool>, after: Stock, initial: bool) -> bool {
    after == Stock::In && (before == Some(false) || (before.is_none() && initial))
}

pub struct State {
    pub pool: SqlitePool,
    _lock: File,
}

#[derive(Debug)]
pub struct Job {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub attempt: u32,
    pub due: i64,
}

impl State {
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let lock = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path.with_extension("sqlite.lock"))?;
        lock.try_lock()
            .context("같은 DB를 사용하는 모니터가 실행 중이거나 잠금 실패")?;
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::raw_sql("
          CREATE TABLE IF NOT EXISTS stock (
            product TEXT PRIMARY KEY, confirmed INTEGER, observed INTEGER, checked_ms INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS option_stock(
            product TEXT PRIMARY KEY REFERENCES stock(product) ON DELETE CASCADE,
            variants TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS option_alerts(
            product TEXT PRIMARY KEY REFERENCES stock(product) ON DELETE CASCADE,
            selected TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS pending (
            id INTEGER PRIMARY KEY AUTOINCREMENT, product TEXT NOT NULL, channel TEXT NOT NULL,
            name TEXT NOT NULL, url TEXT NOT NULL, attempt INTEGER NOT NULL DEFAULT 0, due INTEGER NOT NULL,
            UNIQUE(product,channel));
          CREATE INDEX IF NOT EXISTS due_jobs ON pending(channel,due);
          CREATE TABLE IF NOT EXISTS stock_pace (
            id INTEGER PRIMARY KEY CHECK(id=1), reduced INTEGER CHECK(reduced BETWEEN 1 AND 20),
            healthy INTEGER NOT NULL, next_product TEXT);
          CREATE TABLE IF NOT EXISTS pause (scope TEXT PRIMARY KEY, until_ms INTEGER NOT NULL);
        ").execute(&pool).await?;
        Ok(Self { pool, _lock: lock })
    }

    // A removed product or disabled channel must not send stale notifications on restart.
    pub async fn retain(&self, products: &[Product], channels: &[&str]) -> Result<()> {
        let keys: Vec<_> = products.iter().map(|p| &p.key).collect();
        sqlx::query(
            "DELETE FROM pending WHERE substr(product,1,instr(product||'#','#')-1) NOT IN (SELECT value FROM json_each(?))
                       OR channel NOT IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&keys)?)
        .bind(serde_json::to_string(channels)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn blocked(&self, scope: &str) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT until_ms FROM pause WHERE scope=?")
                .bind(scope)
                .fetch_optional(&self.pool)
                .await?
                .unwrap_or_default(),
        )
    }

    pub async fn clear_options(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::clear_options_in(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn clear_options_in(conn: &mut sqlx::SqliteConnection) -> Result<()> {
        sqlx::query("DELETE FROM option_stock")
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM pending WHERE instr(product,'#')>0")
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn pause(&self, scope: &str, until: i64) -> Result<()> {
        sqlx::query("INSERT INTO pause VALUES(?,?) ON CONFLICT(scope) DO UPDATE SET until_ms=max(until_ms,excluded.until_ms)")
            .bind(scope).bind(until).execute(&self.pool).await?;
        Ok(())
    }

    // A crash cannot leave an updated stock value without its corresponding notifications.
    pub async fn record(
        &self,
        p: &Product,
        stock: Stock,
        initial: bool,
        channels: &[&str],
        at: i64,
    ) -> Result<bool> {
        self.record_snapshot(p, &stock.into(), initial, channels, at)
            .await
    }

    pub(crate) async fn retain_variant_jobs(
        conn: &mut sqlx::SqliteConnection,
        product: &str,
        keep: &[String],
    ) -> Result<()> {
        sqlx::query(
            "DELETE FROM pending WHERE product=? OR (instr(product,?||'#')=1
              AND product NOT IN (SELECT value FROM json_each(?)))",
        )
        .bind(product)
        .bind(product)
        .bind(serde_json::to_string(keep)?)
        .execute(conn)
        .await?;
        Ok(())
    }

    pub async fn record_snapshot(
        &self,
        p: &Product,
        snapshot: &Snapshot,
        initial: bool,
        channels: &[&str],
        at: i64,
    ) -> Result<bool> {
        let stock = snapshot.stock;
        let mut tx = self.pool.begin().await?;
        let (before, selected) = sqlx::query_as::<_, (Option<bool>, Option<String>)>(
            "SELECT confirmed, selected FROM stock LEFT JOIN option_alerts USING(product) WHERE product=?",
        )
        .bind(&p.key)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or_default();
        let observed = match stock {
            Stock::In => Some(true),
            Stock::Out => Some(false),
            Stock::Unknown => None,
        };
        sqlx::query("INSERT INTO stock VALUES(?,?,?,?) ON CONFLICT(product) DO UPDATE SET
              confirmed=excluded.confirmed, observed=excluded.observed, checked_ms=excluded.checked_ms")
            .bind(&p.key).bind(observed.or(before)).bind(observed).bind(at).execute(&mut *tx).await?;
        if stock == Stock::Unknown {
            tx.commit().await?;
            return Ok(false);
        }
        let mut alerts = vec![];
        let variants = &snapshot.variants;
        if variants.is_empty() {
            sqlx::query("DELETE FROM option_stock WHERE product=?")
                .bind(&p.key)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM pending WHERE instr(product,?||'#')=1")
                .bind(&p.key)
                .execute(&mut *tx)
                .await?;
            if stock == Stock::Out || selected.is_some() {
                sqlx::query("DELETE FROM pending WHERE product=?")
                    .bind(&p.key)
                    .execute(&mut *tx)
                    .await?;
            }
            // Never substitute a product-wide alert for a selected combination.
            if selected.is_none() && transition(before, stock, initial) {
                alerts.push((p.key.clone(), p.name.clone()));
            }
        } else {
            let old: Option<String> =
                sqlx::query_scalar("SELECT variants FROM option_stock WHERE product=?")
                    .bind(&p.key)
                    .fetch_optional(&mut *tx)
                    .await?;
            let previous: Vec<Variant> = serde_json::from_str(old.as_deref().unwrap_or("[]"))?;
            let by_id: std::collections::HashMap<_, _> =
                previous.iter().map(|v| (&v.id, v)).collect();
            let selection = selected
                .as_deref()
                .map(serde_json::from_str::<AlertSelection>)
                .transpose()?;
            let mut keep = vec![];
            for v in variants.iter().filter(|v| v.available) {
                if selection
                    .as_ref()
                    .is_some_and(|s| s.get(&v.id) != Some(&v.label))
                {
                    continue;
                }
                let key = format!("{}#{}", p.key, v.id);
                // A new or relabelled option establishes a baseline. Never infer a restock.
                if let Some(last) = by_id.get(&v.id).filter(|last| last.label == v.label) {
                    keep.push(key.clone());
                    if !last.available {
                        alerts.push((key, format!("{} · {}", p.name, v.label)));
                    }
                }
            }
            // Cancel stale jobs on removal or sell-out, without cancelling siblings.
            Self::retain_variant_jobs(&mut tx, &p.key, &keep).await?;
            sqlx::query("INSERT INTO option_stock VALUES(?,?) ON CONFLICT(product)
                         DO UPDATE SET variants=excluded.variants WHERE variants<>excluded.variants")
                .bind(&p.key).bind(serde_json::to_string(variants)?).execute(&mut *tx).await?;
        }
        for (key, name) in &alerts {
            for channel in channels {
                // A fresh row ID makes completion of an older HTTP call harmless.
                sqlx::query("INSERT OR REPLACE INTO pending(product,channel,name,url,due) VALUES (?,?,?,?,?)")
                  .bind(key).bind(channel).bind(name).bind(&p.url).bind(at).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(!alerts.is_empty())
    }

    pub async fn next(&self, channel: &str) -> Result<Option<Job>> {
        let row = sqlx::query_as::<_, (i64, String, String, u32, i64)>(
            "SELECT id,name,url,attempt,due FROM pending WHERE channel=? ORDER BY due,id LIMIT 1",
        )
        .bind(channel)
        .fetch_optional(&self.pool)
        .await?;
        let Some((id, name, url, attempt, due)) = row else {
            return Ok(None);
        };
        Ok(Some(Job {
            id,
            name,
            url,
            attempt,
            due: due.max(self.blocked(channel).await?),
        }))
    }

    pub async fn remove(&self, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM pending WHERE id=?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn reserve(&self, job: &Job, until: i64) -> Result<bool> {
        let r = sqlx::query("UPDATE pending SET attempt=attempt+1,due=? WHERE id=? AND attempt=?")
            .bind(until)
            .bind(job.id)
            .bind(job.attempt)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() == 1)
    }

    pub async fn defer(&self, id: i64, until: i64) -> Result<()> {
        sqlx::query("UPDATE pending SET due=? WHERE id=?")
            .bind(until)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

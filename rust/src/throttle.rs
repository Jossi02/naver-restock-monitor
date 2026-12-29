//! One origin, one adaptive limit shared across all stores in this database.
use crate::state::{State, now};
use anyhow::Result;
use tracing::{info, warn};

const RECOVERY_CYCLES: u32 = 3;

#[derive(Debug, Default)]
pub struct Pace {
    reduced: Option<u32>,
    healthy: u32,
    pub next: Option<String>,
}

impl Pace {
    pub async fn load(db: &State) -> Result<Self> {
        let row = sqlx::query_as::<_, (Option<u32>, u32, Option<String>)>(
            "SELECT reduced, healthy, next_product FROM stock_pace WHERE id=1",
        )
        .fetch_optional(&db.pool)
        .await?;
        Ok(match row {
            Some((reduced, healthy, next)) => Self {
                reduced,
                healthy,
                next,
            },
            None => Self::default(),
        })
    }

    pub fn limit(&self, ceiling: usize) -> usize {
        self.reduced
            .map_or(ceiling, |n| ceiling.min(n as usize))
            .max(1)
    }

    // Store the cooldown and the next limit together, even if the app stops mid-batch.
    pub async fn pause(
        &mut self,
        db: &State,
        ceiling: usize,
        rate_limited: bool,
        delay: i64,
    ) -> Result<()> {
        let previous = self.limit(ceiling);
        if rate_limited {
            self.reduced = Some((previous / 2).max(1) as u32);
        }
        self.healthy = 0;
        self.save(db, Some(now().saturating_add(delay))).await?;
        warn!(
            previous,
            effective = self.limit(ceiling),
            ceiling,
            delay_ms = delay,
            rate_limited,
            "추가 조회를 멈추고 서버 응답에 따라 대기합니다"
        );
        Ok(())
    }

    pub async fn finish(&mut self, db: &State, ceiling: usize, clean: bool) -> Result<()> {
        if self.reduced.is_none() && self.next.is_none() {
            return Ok(());
        }
        self.next = None;
        let current = self.limit(ceiling);
        if clean && current < ceiling {
            self.healthy += 1;
            if self.healthy >= RECOVERY_CYCLES {
                let next = current + 1;
                self.reduced = (next < ceiling).then_some(next as u32);
                self.healthy = 0;
                info!(effective = next, ceiling, "동시 조회 수를 한 개 늘렸습니다");
            }
        } else {
            self.healthy = 0;
        }
        self.save(db, None).await
    }

    pub async fn interrupt(&mut self, db: &State) -> Result<()> {
        if self.healthy > 0 {
            self.healthy = 0;
            self.save(db, None).await?;
        }
        Ok(())
    }

    async fn save(&self, db: &State, until: Option<i64>) -> Result<()> {
        let mut tx = db.pool.begin().await?;
        if let Some(until) = until {
            sqlx::query(
                "INSERT INTO pause VALUES('stock',?) ON CONFLICT(scope)
                DO UPDATE SET until_ms=max(until_ms,excluded.until_ms)",
            )
            .bind(until)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "INSERT OR REPLACE INTO stock_pace(id,reduced,healthy,next_product) VALUES(1,?,?,?)",
        )
        .bind(self.reduced)
        .bind(self.healthy)
        .bind(&self.next)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn halve_once_then_require_three_clean_cycles() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("pace.sqlite");
        let db = State::open(&path).await?;
        let mut p = Pace::load(&db).await?;
        assert_eq!(p.limit(20), 20);
        p.next = Some("A/21".into());
        p.pause(&db, 20, true, 90000).await?;
        assert_eq!(p.limit(20), 10);
        let until = db.blocked("stock").await?;
        db.pool.close().await;
        drop(db);
        let db = State::open(&path).await?;
        let mut p = Pace::load(&db).await?;
        assert_eq!(p.next.as_deref(), Some("A/21"));
        assert_eq!(p.limit(20), 10);
        assert_eq!(p.limit(3), 3);
        p.pause(&db, 20, false, 1000).await?;
        assert_eq!(db.blocked("stock").await?, until);
        assert_eq!(p.limit(20), 10);
        assert_eq!(db.blocked("discord").await?, 0);
        for expected in [5, 2, 1, 1] {
            p.pause(&db, 20, true, 1000).await?;
            assert_eq!(p.limit(20), expected);
        }
        for clean in [true, true, false, true, true] {
            p.finish(&db, 3, clean).await?;
            assert_eq!(p.limit(3), 1);
        }
        p.interrupt(&db).await?;
        for expected in [1, 1, 2, 2, 2, 3, 3] {
            let mut p = Pace::load(&db).await?;
            p.finish(&db, 3, true).await?;
            assert_eq!(p.limit(3), expected);
            assert!(p.next.is_none());
        }
        db.pool.close().await;
        Ok(())
    }
}

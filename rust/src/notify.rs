use crate::config::{Config, Notifications};
use crate::state::{Job, State, ms, now};
use anyhow::Result;
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime};
use tokio::sync::Notify;
use tracing::{error, info, warn};

pub fn retry_ms(raw: &str) -> Option<i64> {
    if let Ok(n) = raw.parse::<f64>() {
        return (n.is_finite() && n >= 0.).then(|| ms(n));
    }
    httpdate::parse_http_date(raw).ok().map(|at| {
        at.duration_since(SystemTime::now())
            .unwrap_or_default()
            .as_millis() as i64
    })
}

pub fn backoff(base: f64, cap: f64, attempt: u32) -> f64 {
    let delay = (base * 2f64.powi(attempt.saturating_sub(1).min(32) as i32)).min(cap);
    delay * (1. + fastrand::f64() * 0.25)
}

pub fn channels(c: &Config) -> Vec<&'static str> {
    let mut names = vec![];
    if c.desktop {
        names.push("desktop")
    }
    if c.discord.is_some() {
        names.push("discord")
    }
    if c.telegram.is_some() {
        names.push("telegram")
    }
    names
}

pub struct Sender {
    kind: &'static str,
    url: String,
    chat: Option<String>,
    client: Client,
}

#[derive(PartialEq, Debug)]
enum Delivery {
    Sent,
    Retry(Option<i64>),
    Permanent,
}

fn classify(status: u16, header: Option<i64>, body: &Value, telegram: bool) -> Delivery {
    if (200..300).contains(&status) && (!telegram || body["ok"] == true) {
        return Delivery::Sent;
    }
    let code = if telegram && (200..300).contains(&status) {
        body["error_code"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(500)
    } else {
        status
    };
    if code == 429 || code == 408 || code >= 500 {
        let after = if telegram {
            &body["parameters"]["retry_after"]
        } else {
            &body["retry_after"]
        };
        let seconds = after.as_f64().filter(|n| *n >= 0.).map(ms);
        let wait = header.max(seconds);
        Delivery::Retry(if code == 429 && wait.is_none() {
            Some(1000)
        } else {
            wait
        })
    } else {
        Delivery::Permanent
    }
}

impl Sender {
    pub fn new(kind: &'static str, config: &Config) -> Result<Self> {
        let (url, chat) = match kind {
            "discord" => (config.discord.clone().unwrap(), None),
            "telegram" => {
                let (token, chat) = config.telegram.as_ref().unwrap();
                (
                    format!("https://api.telegram.org/bot{token}/sendMessage"),
                    Some(chat.clone()),
                )
            }
            _ => unreachable!(),
        };
        Ok(Self {
            kind,
            url,
            chat,
            client: Client::builder()
                .redirect(Policy::none())
                .timeout(Duration::from_secs(10))
                .build()?,
        })
    }
    async fn send(&self, j: &Job) -> Delivery {
        let payload = match &self.chat {
            Some(chat) => {
                json!({"chat_id":chat,"text":format!("재입고 알림\n{}\n{}",j.name,j.url)})
            }
            None => {
                json!({"allowed_mentions":{"parse":[]},"embeds":[{"title":"재입고 알림","description":j.name,"url":j.url}]})
            }
        };
        // reqwest errors may contain webhook URLs or bot tokens.
        let Ok(response) = self.client.post(&self.url).json(&payload).send().await else {
            return Delivery::Retry(None);
        };
        let header = response
            .headers()
            .get("retry-after")
            .and_then(|h| h.to_str().ok())
            .and_then(retry_ms);
        let status = response.status().as_u16();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        classify(status, header, &body, self.chat.is_some())
    }

    async fn deliver(&self, db: &State, settings: &Notifications, job: Job) -> Result<()> {
        let limit = settings.max_total_attempts;
        if job.attempt >= limit {
            error!(channel = self.kind, job = job.id, "시도 한도 소진");
            return db.remove(job.id).await;
        }
        let attempt = job.attempt + 1;
        let delay = ms(backoff(
            settings.retry_base_seconds,
            settings.retry_max_seconds,
            attempt,
        ));
        // Persist the attempt before I/O. A restart cannot grant another full retry budget.
        if !db.reserve(&job, now() + delay).await? {
            return Ok(());
        }
        let result = self.send(&job).await;
        let at = now();
        if let Delivery::Retry(Some(wait)) = result {
            db.pause(self.kind, at.saturating_add(wait)).await?;
        }
        match result {
            Delivery::Sent => info!(channel = self.kind, job = job.id, attempt, "전송 완료"),
            Delivery::Retry(after) if attempt < limit => {
                warn!(channel = self.kind, job = job.id, attempt, "재시도 예약");
                return db
                    .defer(job.id, at.saturating_add(delay.max(after.unwrap_or(0))))
                    .await;
            }
            _ => error!(channel = self.kind, job = job.id, attempt, "알림 최종 실패"),
        }
        db.remove(job.id).await
    }

    // One ordered consumer per channel. Stock polling and other channels never
    // sleep for this provider's Retry-After. Notify coalesces wakeups, not jobs.
    pub async fn run(
        &self,
        db: &State,
        settings: &Notifications,
        wake: &Notify,
        once: bool,
    ) -> Result<()> {
        let cutoff = now();
        loop {
            let job = db.next(self.kind).await?;
            if once && job.as_ref().is_none_or(|j| j.due > cutoff) {
                return Ok(());
            }
            match job {
                Some(j) if j.due <= now() => self.deliver(db, settings, j).await?,
                Some(j) => {
                    let wait = (j.due - now()).clamp(1, 60_000) as u64;
                    tokio::select! {
                        _=tokio::time::sleep(Duration::from_millis(wait))=>{},
                        _=wake.notified()=>{}
                    }
                }
                None => wake.notified().await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{state::Stock, tests::item};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::{sleep, timeout};

    async fn fixture(responses: Vec<&'static str>) -> Result<Sender> {
        let server = TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://{}/", server.local_addr()?);
        tokio::spawn(async move {
            for response in responses {
                let (mut conn, _) = server.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let len = conn.read(&mut buf).await.unwrap();
                assert!(buf[..len].starts_with(b"POST / "));
                conn.write_all(
                    format!(
                        "HTTP/1.1 {response}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            }
        });
        Ok(Sender {
            kind: "discord",
            url,
            chat: None,
            client: Client::builder().no_proxy().build()?,
        })
    }

    #[tokio::test]
    async fn retry_while_polling_paused() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = State::open(&temp.path().join("jobs.sqlite")).await?;
        db.pause("stock", now() + 300_000).await?;
        db.record(&item("A/1"), Stock::In, true, &["discord"], now())
            .await?;
        let sender = fixture(vec!["503 Busy", "204 OK"]).await?;
        let n = Notifications {
            retry_base_seconds: 0.1,
            ..Default::default()
        };
        let wake = Notify::new();
        let start = now();
        let verify = async {
            let mut scheduled = false;
            while let Some(j) = db.next("discord").await? {
                if j.attempt == 1 {
                    scheduled = true;
                }
                sleep(Duration::from_millis(5)).await;
            }
            assert!(scheduled && now() - start >= 100);
            assert!(db.blocked("stock").await? > now());
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            r=sender.run(&db,&n,&wake,false)=>panic!("worker exited: {r:?}"),
            r=timeout(Duration::from_secs(4),verify)=>r??,
        }
        db.pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn provider_wait_persists_even_after_final_attempt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = State::open(&temp.path().join("jobs.sqlite")).await?;
        for id in ["A/1", "A/2"] {
            db.record(&item(id), Stock::In, true, &["discord", "telegram"], now())
                .await?;
        }
        let sender = fixture(vec!["429 Busy\r\nRetry-After: 90"]).await?;
        let n = Notifications {
            max_total_attempts: 1,
            ..Default::default()
        };
        let start = now();
        sender.run(&db, &n, &Notify::new(), true).await?;
        let job = db.next("discord").await?.unwrap();
        assert_eq!(job.attempt, 0);
        assert_eq!(job.name, "A/2");
        assert!(job.due >= start + 90_000);
        assert!(db.next("telegram").await?.unwrap().due <= now());
        db.pool.close().await;
        Ok(())
    }

    #[test]
    fn provider_rules() {
        assert_eq!(classify(204, None, &Value::Null, false), Delivery::Sent);
        assert_eq!(
            classify(200, None, &json!({"ok":true}), true),
            Delivery::Sent
        );
        assert_eq!(
            classify(200, None, &json!({"ok":false,"error_code":403}), true),
            Delivery::Permanent
        );
        assert_eq!(
            classify(429, Some(5000), &json!({"retry_after":0.5}), false),
            Delivery::Retry(Some(5000))
        );
        assert_eq!(
            classify(429, None, &json!({"parameters":{"retry_after":18}}), true),
            Delivery::Retry(Some(18000))
        );
        assert_eq!(
            classify(302, None, &Value::Null, false),
            Delivery::Permanent
        );
        assert_eq!(
            classify(502, None, &Value::Null, false),
            Delivery::Retry(None)
        );
        assert_eq!(retry_ms("NaN"), None);
    }
}

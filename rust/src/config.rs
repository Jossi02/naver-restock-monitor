use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

pub const MAX_CONCURRENCY: usize = 20;

#[derive(Deserialize)]
struct FileConfig {
    store: Option<Store>,
    #[serde(default)]
    products: Vec<Item>,
    #[serde(default)]
    stores: Vec<Group>,
    #[serde(default)]
    monitor: Monitor,
    #[serde(default)]
    notifications: Notifications,
    state_file: Option<String>,
    database: Option<String>,
}

#[derive(Deserialize)]
struct Group {
    #[serde(flatten)]
    store: Store,
    products: Vec<Item>,
}

#[derive(Deserialize)]
struct Store {
    slug: String,
    channel_id: String,
}

#[derive(Deserialize)]
struct Item {
    id: Option<String>,
    url: Option<String>,
    name: String,
}

#[derive(Clone, Debug)]
pub struct Product {
    pub key: String,
    pub name: String,
    pub url: String,
    pub path: String,
}

#[derive(Deserialize)]
#[serde(default)]
pub struct Monitor {
    pub page_options: bool,
    pub concurrency: usize,
    pub interval_min_seconds: f64,
    pub interval_max_seconds: f64,
    pub between_products_min_seconds: f64,
    pub between_products_max_seconds: f64,
    pub api_timeout_seconds: f64,
    pub api_max_attempts: u32,
    pub backoff_base_seconds: f64,
    pub backoff_max_seconds: f64,
    pub session_setup_wait_seconds: f64,
    pub headless: bool,
    // Only Catalog can select a separate Windows desktop. CLI headless:false stays visible.
    #[serde(skip)]
    pub background_chrome: bool,
    pub chrome_binary: Option<String>,
    pub chromedriver_path: Option<String>,
    pub session_refresh_after_cycles: u32,
    pub session_failure_threshold: u32,
    pub cooldown_seconds: f64,
    pub rate_limit_cooldown_seconds: f64,
    pub notify_initial_in_stock: bool,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            page_options: false,
            concurrency: 3,
            interval_min_seconds: 300.,
            interval_max_seconds: 600.,
            between_products_min_seconds: 2.,
            between_products_max_seconds: 5.,
            api_timeout_seconds: 15.,
            api_max_attempts: 2,
            backoff_base_seconds: 2.,
            backoff_max_seconds: 30.,
            session_setup_wait_seconds: 4.,
            headless: true,
            background_chrome: false,
            chrome_binary: None,
            chromedriver_path: None,
            session_refresh_after_cycles: 100,
            session_failure_threshold: 3,
            cooldown_seconds: 900.,
            rate_limit_cooldown_seconds: 1800.,
            notify_initial_in_stock: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub struct Notifications {
    pub discord_enabled: bool,
    pub telegram_enabled: bool,
    pub max_total_attempts: u32,
    pub retry_base_seconds: f64,
    pub retry_max_seconds: f64,
}
impl Default for Notifications {
    fn default() -> Self {
        Self {
            discord_enabled: false,
            telegram_enabled: false,
            max_total_attempts: 6,
            retry_base_seconds: 2.,
            retry_max_seconds: 60.,
        }
    }
}

pub struct Config {
    pub products: Vec<Product>,
    pub monitor: Monitor,
    pub notifications: Notifications,
    pub database: PathBuf,
    pub desktop: bool,
    pub discord: Option<String>,
    pub telegram: Option<(String, String)>,
}
fn token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub slug: String,
    pub id: String,
}
impl Link {
    pub fn parse(raw: &str) -> Result<Self> {
        ensure!(raw.len() <= 8192, "너무 긴 상품 주소입니다.");
        let path = raw
            .trim()
            .split(['?', '#'])
            .next()
            .unwrap()
            .trim_end_matches('/');
        let parts: Vec<_> = path.split('/').collect();
        let [
            "https:",
            "",
            "brand.naver.com" | "m.brand.naver.com",
            slug,
            "products",
            id,
        ] = parts.as_slice()
        else {
            bail!("네이버 브랜드스토어 상품 URL을 입력하세요.");
        };
        ensure!(
            token(slug) && digits(id),
            "스토어 이름이나 상품 번호를 확인하세요."
        );
        Ok(Self {
            slug: slug.to_string(),
            id: id.to_string(),
        })
    }
    pub fn url(&self) -> String {
        format!("https://brand.naver.com/{}/products/{}", self.slug, self.id)
    }

    pub fn product(&self, channel: &str, name: &str) -> Result<Product> {
        ensure!(token(channel), "유효한 스토어 채널을 확인하지 못했습니다.");
        let name = name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 512,
            "상품 이름은 1~512자여야 합니다"
        );
        Ok(Product {
            key: format!("{channel}/{}", self.id),
            name: name.into(),
            url: self.url(),
            path: format!(
                "/n/v2/channels/{channel}/products/{}?withWindow=false",
                self.id
            ),
        })
    }
}

fn products(groups: Vec<Group>) -> Result<Vec<Product>> {
    let mut items = vec![];
    let mut seen = HashSet::new();
    let mut channels = HashMap::new();
    for Group {
        store: Store { slug, channel_id },
        products,
    } in groups
    {
        ensure!(
            token(&slug) && token(&channel_id) && !products.is_empty(),
            "스토어 이름, 채널 ID, 상품 목록을 확인하세요"
        );
        ensure!(
            channels.insert(slug.clone(), channel_id.clone()).is_none(),
            "중복 스토어: {slug}"
        );
        for item in products {
            let link = match (item.id, item.url) {
                (Some(id), None) if digits(&id) => Link {
                    slug: slug.clone(),
                    id,
                },
                (None, Some(url)) => Link::parse(&url)?,
                _ => bail!("상품별로 숫자 id 또는 url 하나를 지정하세요"),
            };
            ensure!(link.slug == slug, "스토어와 상품 URL이 일치하지 않습니다.");
            let p = link.product(&channel_id, &item.name)?;
            ensure!(seen.insert(p.key.clone()), "중복 상품: {}", link.url());
            items.push(p);
        }
    }
    ensure!(!items.is_empty(), "감시할 상품이 없습니다");
    Ok(items)
}

fn valid_discord(s: &str) -> bool {
    let mut p = s.split('/');
    p.next() == Some("https:")
        && p.next() == Some("")
        && matches!(p.next(), Some("discord.com" | "discordapp.com"))
        && p.next() == Some("api")
        && p.next() == Some("webhooks")
        && p.next().is_some_and(digits)
        && p.next().is_some_and(|x| token(&x.replace('.', "")))
        && p.next().is_none()
}

fn range(min: f64, max: f64, floor: f64) -> bool {
    min >= floor && min <= max && max <= 31_536_000.
}

impl Monitor {
    pub(crate) fn validate_interval(&self) -> Result<()> {
        ensure!(
            range(self.interval_min_seconds, self.interval_max_seconds, 20.),
            "조회 대기 시간은 20초~31,536,000초 범위에서 최소가 최대보다 작거나 같아야 합니다."
        );
        Ok(())
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let path = path.canonicalize().context("설정 파일 경로 오류")?;
        let root = path.parent().context("설정 폴더 오류")?;
        let mut vars = HashMap::new();
        let file = root.join(".env");
        if file.try_exists()? {
            for entry in dotenvy::from_path_iter(file)? {
                let (k, v) = entry.map_err(|_| anyhow::anyhow!(".env 파일 형식 오류"))?;
                vars.insert(k, v);
            }
        }
        let get = |k: &str| {
            env::var(k)
                .ok()
                .or_else(|| vars.get(k).cloned())
                .filter(|x| !x.is_empty())
        };
        let FileConfig {
            store,
            products: single,
            mut stores,
            monitor: m,
            notifications: n,
            state_file,
            database,
        } = serde_yaml_ng::from_str(&fs::read_to_string(&path)?).map_err(|e| {
            anyhow::anyhow!(
                "YAML 설정 형식 오류 (행 {:?})",
                e.location().map(|l| l.line())
            )
        })?;
        if let Some(store) = store {
            ensure!(
                stores.is_empty(),
                "store와 stores를 동시에 사용할 수 없습니다"
            );
            stores.push(Group {
                store,
                products: single,
            });
        } else {
            ensure!(single.is_empty(), "products에는 store가 필요합니다");
        }
        let products = products(stores)?;
        ensure!(
            (1..=MAX_CONCURRENCY).contains(&m.concurrency),
            "monitor.concurrency는 1~{MAX_CONCURRENCY}입니다"
        );
        m.validate_interval()?;
        ensure!(
            range(
                m.between_products_min_seconds,
                m.between_products_max_seconds,
                0.
            ) && range(m.backoff_base_seconds, m.backoff_max_seconds, 0.001)
                && range(n.retry_base_seconds, n.retry_max_seconds, 0.001)
                && range(
                    m.session_setup_wait_seconds,
                    m.session_setup_wait_seconds,
                    0.
                )
                && range(m.api_timeout_seconds, m.api_timeout_seconds, 0.001)
                && range(m.cooldown_seconds, m.cooldown_seconds, 1.)
                && range(
                    m.rate_limit_cooldown_seconds,
                    m.rate_limit_cooldown_seconds,
                    1.
                ),
            "설정된 시간 범위 오류"
        );
        ensure!(
            m.api_max_attempts > 0
                && m.session_refresh_after_cycles > 0
                && m.session_failure_threshold > 0
                && n.max_total_attempts > 0,
            "시도 횟수는 1 이상이어야 합니다"
        );
        let database = root.join(database.unwrap_or_else(|| {
            format!(
                "{}.rust.sqlite",
                state_file.unwrap_or_else(|| "var/state.json".into())
            )
        }));
        ensure!(
            database
                .extension()
                .is_some_and(|x| x == "sqlite" || x == "sqlite3"),
            "database는 .sqlite 또는 .sqlite3 파일이어야 합니다"
        );
        Self::complete(products, m, n, database, get, false)
    }

    pub fn desktop(
        products: Vec<Product>,
        database: PathBuf,
        concurrency: usize,
        discord: bool,
        telegram: bool,
    ) -> Result<Self> {
        ensure!(
            (1..=MAX_CONCURRENCY).contains(&concurrency),
            "동시 조회 수는 1~{MAX_CONCURRENCY}입니다."
        );
        let m = Monitor {
            concurrency,
            ..Default::default()
        };
        let n = Notifications {
            discord_enabled: discord,
            telegram_enabled: telegram,
            ..Default::default()
        };
        Self::complete(
            products,
            m,
            n,
            database,
            |key| env::var(key).ok().filter(|s| !s.is_empty()),
            true,
        )
    }

    fn complete(
        products: Vec<Product>,
        mut m: Monitor,
        n: Notifications,
        database: PathBuf,
        get: impl Fn(&str) -> Option<String>,
        desktop: bool,
    ) -> Result<Self> {
        m.chrome_binary = m.chrome_binary.or_else(|| get("CHROME_BINARY"));
        m.chromedriver_path = m.chromedriver_path.or_else(|| get("CHROMEDRIVER_PATH"));
        ensure!(
            desktop || n.discord_enabled || n.telegram_enabled,
            "알림 채널이 필요합니다"
        );
        let discord = if n.discord_enabled {
            Some(
                get("DISCORD_WEBHOOK_URL")
                    .filter(|s| valid_discord(s))
                    .context("DISCORD_WEBHOOK_URL 오류")?,
            )
        } else {
            None
        };
        let telegram = if n.telegram_enabled {
            let bot = get("TELEGRAM_BOT_TOKEN").context("TELEGRAM_BOT_TOKEN 누락")?;
            ensure!(
                bot.split_once(':').is_some_and(|(id, secret)| digits(id)
                    && (6..=12).contains(&id.len())
                    && secret.len() >= 20
                    && token(secret)),
                "TELEGRAM_BOT_TOKEN 오류"
            );
            let chat = get("TELEGRAM_CHAT_ID").context("TELEGRAM_CHAT_ID 누락")?;
            ensure!(
                digits(chat.strip_prefix('-').unwrap_or(&chat))
                    || chat
                        .strip_prefix('@')
                        .is_some_and(|s| s.len() >= 5 && token(s) && !s.contains('-')),
                "TELEGRAM_CHAT_ID 오류"
            );
            Some((bot, chat))
        } else {
            None
        };
        Ok(Self {
            products,
            monitor: m,
            notifications: n,
            database,
            desktop,
            discord,
            telegram,
        })
    }
}

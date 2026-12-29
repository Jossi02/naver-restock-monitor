#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use restock_v2::{
    catalog::{Catalog, Row, Settings},
    engine,
    options::AlertSelection,
};
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{Manager, State};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::{Mutex as AsyncMutex, oneshot};

type Reply<T> = Result<T, String>;

#[derive(Default)]
struct Session {
    schedule: engine::Schedule,
    phase: Option<&'static str>,
    stop: Option<oneshot::Sender<()>>,
    issue: Option<String>,
}

struct Desktop {
    catalog: Catalog,
    // Only one registration, edit or monitor can own Chrome and its watch list.
    gate: Arc<AsyncMutex<()>>,
    session: Mutex<Session>,
}

impl Desktop {
    fn reserve(&self) -> Reply<tokio::sync::OwnedMutexGuard<()>> {
        self.gate
            .clone()
            .try_lock_owned()
            .map_err(|_| "진행 중인 작업을 먼저 중지하세요.".into())
    }
    fn cancel(&self) {
        let mut s = self.session.lock().unwrap();
        if let Some(stop) = s.stop.take() {
            s.phase = Some("stopping");
            let _ = stop.send(());
        }
    }
}

#[derive(Serialize)]
struct Snapshot {
    schedule: engine::Schedule,
    rows: Vec<Row>,
    history: Vec<(i64, String, i64)>,
    settings: Settings,
    supports_background_chrome: bool,
    phase: Option<&'static str>,
    issue: Option<String>,
    paused_until: i64,
    effective: usize,
}

fn message(e: anyhow::Error) -> String {
    if e.is::<thirtyfour::error::WebDriverError>() {
        return "상품 페이지에 연결할 수 없습니다. 잠시 후 다시 시도하세요.".into();
    }
    if e.is::<sqlx::Error>() {
        return "목록을 저장하거나 불러올 수 없습니다.".into();
    }
    e.to_string()
}

#[tauri::command]
async fn snapshot(app: State<'_, Arc<Desktop>>) -> Reply<Snapshot> {
    let c = &app.catalog;
    let rows = c.list().await.map_err(message)?;
    let history = c.history().await.map_err(message)?;
    let settings = c.settings().await.map_err(message)?;
    let effective = restock_v2::throttle::Pace::load(&c.db)
        .await
        .map_err(message)?
        .limit(if settings.page_options {
            1
        } else {
            settings.concurrency
        });
    let paused_until = c.db.blocked("stock").await.map_err(message)?;
    let s = app.session.lock().unwrap();
    Ok(Snapshot {
        schedule: s.schedule,
        rows,
        history,
        settings,
        supports_background_chrome: cfg!(windows),
        paused_until,
        effective,
        phase: s.phase,
        issue: s.issue.clone(),
    })
}

#[tauri::command]
async fn add_product(url: String, app: State<'_, Arc<Desktop>>) -> Reply<String> {
    let _guard = app.reserve()?;
    app.catalog.register(&url).await.map_err(message)
}

#[tauri::command]
async fn remove_product(key: String, app: State<'_, Arc<Desktop>>) -> Reply<()> {
    let _guard = app.reserve()?;
    app.catalog.remove(&key).await.map_err(message)
}

#[tauri::command]
async fn set_variant_alerts(
    key: String,
    selected: Option<AlertSelection>,
    app: State<'_, Arc<Desktop>>,
) -> Reply<()> {
    let _guard = app.reserve()?;
    app.catalog
        .set_variant_alerts(&key, selected)
        .await
        .map_err(message)
}

#[tauri::command]
async fn configure(settings: Settings, app: State<'_, Arc<Desktop>>) -> Reply<()> {
    let _guard = app.reserve()?;
    app.catalog.configure(settings).await.map_err(message)
}

#[tauri::command]
async fn start(once: bool, app: State<'_, Arc<Desktop>>) -> Reply<()> {
    let guard = app.reserve()?;
    let app = app.inner().clone();
    let config = app.catalog.monitor().await.map_err(message)?;
    let (stop, rx) = oneshot::channel();
    *app.session.lock().unwrap() = Session {
        schedule: Default::default(),
        phase: Some(if once { "checking" } else { "running" }),
        stop: Some(stop),
        issue: None,
    };
    tauri::async_runtime::spawn(async move {
        let _guard = guard;
        let result = engine::run_with_status(
            &config,
            &app.catalog.db,
            once,
            async {
                let _ = rx.await;
                Ok(())
            },
            |schedule| app.session.lock().unwrap().schedule = schedule,
        )
        .await;
        let mut session = app.session.lock().unwrap();
        session.phase = None;
        session.schedule = Default::default();
        session.stop = None;
        if let Err(e) = result {
            session.issue = Some(message(e))
        }
    });
    Ok(())
}

#[tauri::command]
fn stop(app: State<'_, Arc<Desktop>>) {
    app.cancel()
}

async fn notifications(app: tauri::AppHandle, desktop: Arc<Desktop>) {
    let db = &desktop.catalog.db;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        match db.next("desktop").await {
            Ok(Some(job)) => {
                // History is written with the stock change, even if the OS mutes notifications.
                let result = app
                    .notification()
                    .builder()
                    .title("재입고 알림")
                    .body(&job.name)
                    .show();
                if result.is_err() {
                    desktop.session.lock().unwrap().issue =
                        Some("PC 알림을 표시하지 못했습니다. 알림 기록을 확인하세요.".into());
                }
                if db.remove(job.id).await.is_ok() {
                    continue;
                }
            }
            Ok(None) => continue,
            Err(_) => {}
        }
        desktop.session.lock().unwrap().issue = Some("알림 대기 목록에 접근할 수 없습니다.".into());
        break;
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let dir = match std::env::args_os().nth(1) {
                Some(arg) if arg == "--data-dir" => PathBuf::from(
                    std::env::args_os()
                        .nth(2)
                        .ok_or("저장 폴더를 지정하세요.")?,
                ),
                _ => app.path().app_local_data_dir()?,
            };
            let catalog =
                tauri::async_runtime::block_on(Catalog::open(&dir.join("monitor.sqlite")))?;
            let desktop = Arc::new(Desktop {
                catalog,
                gate: Default::default(),
                session: Default::default(),
            });
            app.manage(desktop.clone());
            tauri::async_runtime::spawn(notifications(app.handle().clone(), desktop));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            add_product,
            remove_product,
            set_variant_alerts,
            configure,
            start,
            stop
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let desktop = window.state::<Arc<Desktop>>().inner().clone();
                if desktop.gate.try_lock().is_err() {
                    api.prevent_close();
                    desktop.cancel();
                    let window = window.clone();
                    tauri::async_runtime::spawn(async move {
                        let _guard = desktop.gate.lock().await;
                        let _ = window.destroy();
                    });
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("재입고 모니터 시작 실패. 같은 폴더를 쓰는 앱이 열려 있는지 확인하세요.");
}

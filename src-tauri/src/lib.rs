//! MyAnimeRank desktop app (Tauri 2).
//!
//! Replaces the Python stack (FastAPI + uvicorn subprocess + pywebview) with
//! one native process: the API router runs in-process and the window's page
//! reaches it through a single Tauri command, so there is no local web server
//! and no open port (apart from the one-shot OAuth callback listener).

pub mod anilist;
pub mod api;
pub mod applog;
pub mod backlog;
pub mod backup;
pub mod bulk_add;
pub mod cache;
pub mod calibration;
pub mod circle;
pub mod config;
pub mod daily;
pub mod db;
pub mod duel;
pub mod edits;
pub mod export;
pub mod franchise;
pub mod friend_codes;
pub mod group;
pub mod guess;
pub mod quit;
pub mod reorder;
pub mod insights;
pub mod limiter;
pub mod oauth;
pub mod past;
pub mod predict;
pub mod review;
pub mod scoring;
pub mod season;
pub mod smart_list;
pub mod stalled;
pub mod sync;
pub mod taste;
pub mod together;
pub mod tray;
pub mod upcoming;
pub mod updater;
pub mod watch_order;
pub mod widget;
pub mod wrap;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use tauri::Manager;
use tower::ServiceExt;

/// How often a daily backup is made: a little under a day, so opening the app
/// at the same time every day always makes one.
pub const DAILY_BACKUP_EVERY: chrono::Duration = chrono::Duration::hours(20);

pub struct AppState {
    pub db: db::Db,
    pub anilist: anilist::AniList,
    pub config: config::Config,
    pub cache: cache::TtlCache,
    pub oauth_port: u16,
    pub oauth_active: Mutex<bool>,
    /// FR-70: friends whose lists are being fetched right now ("fetching"),
    /// each with the channel that fetch answers on, so a second caller waits
    /// for it instead of fetching again (FR-80/FR-81).
    pub friend_fetching: Mutex<HashMap<i64, sync::RunningFetch>>,
    /// FR-58: one push of a title at a time (see `sync::push_lock`), so a
    /// second fast click never compares against the first push's own save.
    pub push_locks: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    /// How far the last Pull or check of AniList read (`sync::check`).
    pub lists_read: Mutex<Option<sync::ListsRead>>,
    /// Held by a running check, so there's one at a time.
    pub checking: tokio::sync::Mutex<()>,
    /// Titles deleted here since the app started.
    pub deletions: std::sync::atomic::AtomicUsize,
    /// AniList didn't take the sign-in at the last push (`sync::note_sign_in`).
    pub sign_in_refused: std::sync::atomic::AtomicBool,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(db: db::Db, anilist: anilist::AniList, config: config::Config) -> Shared {
        Arc::new(AppState {
            db,
            anilist,
            config,
            cache: cache::TtlCache::default(),
            oauth_port: oauth::OAUTH_PORT,
            oauth_active: Mutex::new(false),
            friend_fetching: Mutex::new(HashMap::new()),
            push_locks: Mutex::new(HashMap::new()),
            lists_read: Mutex::new(None),
            checking: Default::default(),
            deletions: Default::default(),
            sign_in_refused: Default::default(),
        })
    }
}

fn init_logging() {
    applog::init();
}

// ------------------------------------------------------------- Tauri bridge ----

#[derive(serde::Serialize)]
struct ApiReply {
    status: u16,
    body: String,
}

/// The page's only way into the API: one in-process request per call, with
/// the same method/path/JSON the old HTTP API took.
#[tauri::command]
async fn api(
    window: tauri::WebviewWindow,
    router: tauri::State<'_, axum::Router>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<ApiReply, String> {
    let method = Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let edit = method != Method::GET;
    let request = Request::builder()
        .method(method)
        .uri(&path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.unwrap_or_default()))
        .map_err(|e| e.to_string())?;
    let response = router.inner().clone().oneshot(request).await.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    // No content: a check that found nothing new on AniList.
    if edit && response.status().is_success() && response.status() != StatusCode::NO_CONTENT {
        tray::library_changed(&window, &path);
    }
    let bytes = response.into_body().collect().await.map_err(|e| e.to_string())?.to_bytes();
    Ok(ApiReply { status, body: String::from_utf8_lossy(&bytes).into_owned() })
}

/// Opens a save dialog for `default_name` and writes `bytes` there. None
/// when the user cancels.
async fn save_with_dialog(
    app: &tauri::AppHandle,
    default_name: &str,
    filter: (&str, &[&str]),
    bytes: Vec<u8>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_file_name(default_name)
        .add_filter(filter.0, filter.1)
        .save_file(move |path| {
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(|e| e.to_string())? else { return Ok(None) };
    let path = path.into_path().map_err(|e| e.to_string())?;
    tokio::fs::write(&path, bytes).await.map_err(|e| {
        log::error!("couldn't save {}: {e}", path.display());
        e.to_string()
    })?;
    Ok(Some(path.display().to_string()))
}

#[derive(serde::Serialize)]
struct Saved {
    path: String,
    count: usize,
}

/// Idea 39: saves `/export/rankings`' content through a save dialog.
#[tauri::command]
async fn export_rankings(
    app: tauri::AppHandle,
    state: tauri::State<'_, Shared>,
    format: String,
    media_type: Option<String>,
) -> Result<Option<Saved>, String> {
    let format = export::Format::parse(&format).ok_or("format must be 'csv' or 'json'")?;
    let media_type = media_type.filter(|m| m == "anime" || m == "manga");
    let export = export::rankings(&state.db, format, media_type.as_deref()).map_err(|e| e.to_string())?;
    let filter = match format {
        export::Format::Csv => ("CSV", &["csv"][..]),
        export::Format::Json => ("JSON", &["json"][..]),
    };
    let saved = save_with_dialog(&app, &export.file_name, filter, export.content.into_bytes()).await?;
    if saved.is_some() {
        log::info!("exported {} ranked titles as {}", export.count, format.extension());
    }
    Ok(saved.map(|path| Saved { path, count: export.count }))
}

/// Idea 41: saves the bug-report zip through a save dialog.
#[tauri::command]
async fn save_bug_report(app: tauri::AppHandle, state: tauri::State<'_, Shared>) -> Result<Option<String>, String> {
    let bytes = api::bug_report(state.inner());
    save_with_dialog(&app, &applog::bug_report_name(), ("Zip", &["zip"]), bytes).await
}

/// FR-190: saves the wrap's share image (PNG bytes, sent raw from the page)
/// through a save dialog. None when the user cancels.
#[tauri::command]
async fn save_share_image(app: tauri::AppHandle, request: tauri::ipc::Request<'_>) -> Result<Option<String>, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("expected the image's bytes".into());
    };
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("not a PNG image".into());
    }
    let name = request.headers().get("x-file-name").and_then(|v| v.to_str().ok()).map(wrap::share_file_name);
    let name = name.unwrap_or_else(|| wrap::share_file_name(""));
    save_with_dialog(&app, &name, ("PNG image", &["png"]), bytes.clone()).await
}

/// Login opens AniList in the user's real browser (where they're likely
/// already signed in); the one-shot listener catches the callback.
#[tauri::command]
async fn start_login(app: tauri::AppHandle, state: tauri::State<'_, Shared>) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = api::begin_login(state.inner());
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

fn database_path(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(p) = std::env::var_os("MYANIMERANK_DB") {
        return Ok(PathBuf::from(p));
    }
    Ok(app.path().app_data_dir()?.join("library.db"))
}

/// A release build has no console, so a startup failure is shown in a native
/// dialog, with the (empty) window hidden behind it, and the app exits once
/// it's dismissed. Non-blocking: on macOS the dialog needs the main thread,
/// which the setup hook is still holding.
fn exit_with_error(app: &tauri::App, message: String) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    log::error!("{message}");
    for window in app.webview_windows().values() {
        let _ = window.hide();
    }
    let handle = app.handle().clone();
    app.dialog()
        .message(message)
        .title("MyAnimeRank can't start")
        .kind(MessageDialogKind::Error)
        .show(move |_| handle.exit(1));
}

pub fn run() {
    init_logging();
    let mut builder = tauri::Builder::default();
    // With the app living in the tray, launching it again must bring that one
    // up, not start a second one on the same library. MYANIMERANK_DB points
    // at a library of its own, so that copy may run beside the usual one.
    // This plugin has to be the first.
    if std::env::var_os("MYANIMERANK_DB").is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| tray::show_main(app)));
    }
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::PendingUpdate::default())
        .manage(tray::Tray::default())
        .manage(widget::Widget::default())
        .manage(quit::Quit::default())
        .on_window_event(tray::on_window_event)
        .setup(|app| {
            if let Ok(dir) = app.path().app_log_dir() {
                applog::set_file_dir(&dir);
            }
            log::info!("MyAnimeRank {} starting", env!("CARGO_PKG_VERSION"));
            let db_path = database_path(app)?;
            log::info!("library database: {}", db_path.display());
            let db = match db::Db::open(&db_path) {
                Ok(db) => db,
                Err(e) => {
                    // Returning Err here would make Tauri panic instead.
                    exit_with_error(app, format!("Could not open the library database at\n{}\n\n{e}", db_path.display()));
                    return Ok(());
                }
            };
            db.backup_if_due(backup::Kind::Daily, DAILY_BACKUP_EVERY);
            let config_dir = app.path().app_config_dir().ok();
            let config = config::Config::load(config_dir.as_deref());
            let state = AppState::new(db, anilist::AniList::default(), config);
            app.manage(api::router(state.clone()));
            app.manage(state.clone());
            tauri::async_runtime::spawn(sync::retry_loop(state.clone()));
            tauri::async_runtime::spawn(sync::friend_queue_loop(state, sync::FRIEND_QUEUE_SPACING));
            tray::setup(app);
            widget::setup(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![api, start_login, export_rankings, save_bug_report, save_share_image, updater::check_update, updater::install_update, tray::tray_info, tray::set_close_to_tray, tray::set_theme, tray::hide_mini_player, tray::open_main, tray::take_open_title, quit::quit_listening, quit::quit_answer, quit::edit_lost, widget::set_widget, widget::set_widget_pinned, widget::widget_grabbed, widget::widget_done, widget::refresh_behind_widget])
        .build(tauri::generate_context!())
        .expect("error while running MyAnimeRank")
        .run(|_app, _event| {
            // A click on the Dock icon while the window is in the tray.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                tray::show_main(_app);
            }
        });
}

// ---------------------------------------------------------- browser dev mode ----

/// `myanimerank --serve [port]`: the same API plus the page on
/// http://127.0.0.1:<port>, for frontend work in a normal browser (what
/// `uvicorn main:app --port 8420` used to be). Uses `MYANIMERANK_DB` or
/// `./library.db`. `MYANIMERANK_ANILIST_URL` points every AniList request
/// (pulls, background pushes, lookups) at another GraphQL endpoint, e.g. a
/// local fake for UI checks that must not reach AniList at all. Dev mode
/// only: the desktop app always talks to AniList.
pub fn serve(port: u16) {
    init_logging();
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    runtime.block_on(async move {
        let db_path = std::env::var_os("MYANIMERANK_DB").map(PathBuf::from).unwrap_or_else(|| "library.db".into());
        log::info!("library database: {}", db_path.display());
        let db = match db::Db::open(&db_path) {
            Ok(db) => db,
            Err(e) => {
                log::error!("could not open the library database at {}: {e}", db_path.display());
                std::process::exit(1);
            }
        };
        let config = config::Config::load(None);
        let anilist = match std::env::var("MYANIMERANK_ANILIST_URL") {
            Ok(url) if !url.is_empty() => {
                log::warn!("AniList requests go to {url}, not AniList");
                anilist::AniList::with_url(&url)
            }
            _ => anilist::AniList::default(),
        };
        let state = AppState::new(db, anilist, config);
        tokio::spawn(sync::retry_loop(state.clone()));
        tokio::spawn(sync::friend_queue_loop(state.clone(), sync::FRIEND_QUEUE_SPACING));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("bind dev port");
        log::info!("serving on http://127.0.0.1:{port}");
        axum::serve(listener, api::router(state)).await.expect("dev server");
    });
}

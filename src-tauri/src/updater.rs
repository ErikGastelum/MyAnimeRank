//! Auto-update (desktop only).
//!
//! The release workflow publishes a signed `latest.json` with every GitHub
//! release; the updater plugin reads it from the latest published release,
//! checks the signature against the public key in `tauri.conf.json`, and
//! swaps in the new build. Drafts are invisible to it, so nothing reaches
//! users until a release is published.
//!
//! The page drives it through two commands: `check_update` on launch (and
//! from Account & Sync), then `install_update` when the user accepts.

use std::sync::Mutex;

use tauri::Manager;
use tauri_plugin_updater::{Update, UpdaterExt};

/// The update found by the last check, kept until the user installs it.
#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<Update>>);

#[derive(serde::Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
}

#[tauri::command]
pub async fn check_update(
    app: tauri::AppHandle,
    pending: tauri::State<'_, PendingUpdate>,
) -> Result<Option<UpdateInfo>, String> {
    let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    let info = update.as_ref().map(|u| UpdateInfo {
        version: u.version.clone(),
        current_version: u.current_version.clone(),
        notes: u.body.clone().filter(|b| !b.trim().is_empty()),
    });
    if let Some(info) = &info {
        log::info!("update available: {} -> {}", info.current_version, info.version);
    }
    *pending.0.lock().unwrap() = update;
    Ok(info)
}

/// Downloads, verifies and installs the update found by `check_update`, then
/// restarts into it. On Windows the installer closes the app itself.
#[tauri::command]
pub async fn install_update(
    app: tauri::AppHandle,
    pending: tauri::State<'_, PendingUpdate>,
) -> Result<(), String> {
    let update = pending.0.lock().unwrap().take().ok_or("No update is waiting. Check for updates again.")?;
    // The new build may migrate the library on its first launch; Db::open
    // snapshots before that too, but this one is taken by the version the
    // user is leaving, in case the new build can't start at all.
    if let Some(state) = app.try_state::<crate::Shared>() {
        state.db.backup_quietly(crate::backup::Kind::Update);
    }
    log::info!("installing update {}", update.version);
    if let Err(e) = update.download_and_install(|_, _| {}, || {}).await {
        // Keep it so the user can retry without another check.
        let message = e.to_string();
        *pending.0.lock().unwrap() = Some(update);
        return Err(message);
    }
    app.restart();
}

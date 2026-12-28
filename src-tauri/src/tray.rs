//! The tray icon and its mini-player (PRD 4.35, backlog idea 33).
//!
//! The icon lives as long as the app. Clicking it opens a small window
//! (`frontend/mini.html`) that lists what you're watching or reading, with
//! +1 and -1 on each title. Its edits take the same `api` command and routes
//! as the main window's, so they're saved and pushed the same way.
//!
//! For the icon to be there when the app isn't on screen, closing the main
//! window can hide it instead of quitting. That's a setting in Account &
//! Sync, off until it's turned on, kept in `settings.json` in the app's
//! config folder.
//!
//! Desktop only: `--serve` has the mini-player's page at /mini.html, and no
//! tray.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tauri::menu::{CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent, Wry};

use crate::quit;
use crate::widget::{self, WidgetSettings, WIDGET};

pub const MAIN: &str = "main";
pub const MINI: &str = "mini";
/// The mini-player's size in logical pixels.
const MINI_SIZE: (f64, f64) = (340.0, 460.0);
/// Space kept between the mini-player and the icon or a screen edge.
const MINI_GAP: f64 = 8.0;
/// Clicking the icon takes the focus from an open mini-player, which hides
/// it just before the click arrives. A click this soon after closes it.
const TOGGLE_WINDOW: Duration = Duration::from_millis(400);
/// Opening the app has always pulled from AniList. A main window hidden for
/// this long starts over when it or the mini-player is next opened, so
/// living in the tray doesn't leave the library days behind.
const STALE_AFTER: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Closing the main window hides it instead of quitting.
    close_to_tray: bool,
    /// The theme's page color, seen behind a page that's still loading.
    background: Option<[u8; 3]>,
    /// The desktop widget (`widget.rs`).
    pub widget: WidgetSettings,
}

/// Midnight's page color, for before a theme has been picked.
const DEFAULT_BACKGROUND: [u8; 3] = [12, 13, 16];

impl Settings {
    pub fn background(&self) -> Color {
        let [r, g, b] = self.background.unwrap_or(DEFAULT_BACKGROUND);
        Color(r, g, b, 255)
    }

    /// A missing or unreadable file is the defaults.
    fn load(path: &Path) -> Settings {
        let Ok(text) = std::fs::read_to_string(path) else { return Settings::default() };
        serde_json::from_str(&text).unwrap_or_else(|e| {
            log::warn!("ignoring {}: {e}", path.display());
            Settings::default()
        })
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?)
    }
}

#[derive(Default)]
pub struct Tray {
    /// The icon is up. Without one (a Linux desktop lacking the tray
    /// library) closing the window quits, as it always did.
    available: AtomicBool,
    settings: Mutex<Settings>,
    settings_path: Mutex<Option<PathBuf>>,
    /// When the main window was hidden to the tray; None while it's shown.
    main_hidden_at: Mutex<Option<SystemTime>>,
    /// When the main window was last started over while hidden.
    refreshed_at: Mutex<Option<SystemTime>>,
    /// Held while the mini-player is made, so two clicks can't make two.
    making: Mutex<()>,
    /// Not by the computer's clock: set back, it would make every click on
    /// the icon look like one that closes the mini-player.
    mini_hidden_at: Mutex<Option<Instant>>,
    /// The mini-player is coming up and may not be in front yet.
    mini_opening: AtomicBool,
    /// The mini-player was open when the mouse button went down on the icon.
    open_at_press: AtomicBool,
    /// The title the mini-player asked the main window to show, kept until
    /// the page takes it: it may still be loading.
    open_title: Mutex<Option<i64>>,
    /// The menu's tick for the desktop widget.
    widget_item: Mutex<Option<CheckMenuItem<Wry>>>,
}

pub fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A clock set back reads as no time passed.
fn older_than(at: Option<SystemTime>, age: Duration, now: SystemTime) -> bool {
    at.is_some_and(|at| now.duration_since(at).unwrap_or_default() >= age)
}

/// Hidden for `age`, and not started over since then either.
fn is_stale(hidden_at: Option<SystemTime>, refreshed_at: Option<SystemTime>, age: Duration, now: SystemTime) -> bool {
    older_than(hidden_at, age, now) && (refreshed_at.is_none() || older_than(refreshed_at, age, now))
}

// ---------------------------------------------------------------- setup ----

/// Puts the icon in the tray. A failure is logged and leaves the app as it
/// is without one.
pub fn setup(app: &tauri::App) {
    let tray = app.state::<Tray>();
    if let Ok(dir) = app.path().app_config_dir() {
        let path = dir.join("settings.json");
        let settings = Settings::load(&path);
        *locked(&tray.settings) = settings;
        if let Some(window) = app.get_webview_window(MAIN) {
            paint(&window, settings.background());
        }
        *locked(&tray.settings_path) = Some(path);
    }
    if !tray_library_present() {
        log::warn!("no tray icon: libayatana-appindicator3 isn't installed");
        return;
    }
    match build_icon(app) {
        Ok(()) => tray.available.store(true, Ordering::Relaxed),
        Err(e) => log::warn!("no tray icon: {e}"),
    }
}

/// On Linux the tray library is loaded when the icon is made, and a missing
/// one panics there, so look first. The names are the ones it tries.
#[cfg(target_os = "linux")]
fn tray_library_present() -> bool {
    ["libayatana-appindicator3.so.1", "libappindicator3.so.1", "libayatana-appindicator3.so", "libappindicator3.so"]
        .iter()
        // SAFETY: the tray icon loads this same library moments later.
        .any(|name| unsafe { libloading::Library::new(name) }.is_ok())
}

#[cfg(not(target_os = "linux"))]
fn tray_library_present() -> bool {
    true
}

fn build_icon(app: &tauri::App) -> tauri::Result<()> {
    let tray = app.state::<Tray>();
    let widget_on = locked(&tray.settings).widget.on;
    let widget_item = CheckMenuItemBuilder::with_id("widget", "Desktop widget").checked(widget_on).build(app)?;
    let menu = MenuBuilder::new(app)
        .item(&MenuItemBuilder::with_id("mini", "Mini-player").build(app)?)
        .item(&widget_item)
        .item(&MenuItemBuilder::with_id("open", "Open MyAnimeRank").build(app)?)
        .separator()
        .item(&MenuItemBuilder::with_id("quit", "Quit").build(app)?)
        .build()?;
    let mut icon = TrayIconBuilder::with_id("main")
        .tooltip("MyAnimeRank")
        .menu(&menu)
        // Left click is the mini-player, right click the menu. Linux has no
        // click events: any click there opens the menu.
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "mini" => open_mini(app, None),
            "widget" => {
                let on = !settings(app).widget.on;
                // A failed save is logged there; the widget still comes or goes.
                let _ = widget::set_on(app, on);
            }
            "open" => show_main(app),
            "quit" => quit::request(app),
            _ => {}
        })
        .on_tray_icon_event(|icon, event| on_icon_event(icon.app_handle(), event));
    if let Some(image) = app.default_window_icon() {
        icon = icon.icon(image.clone());
    }
    icon.build(app)?;
    *locked(&tray.widget_item) = Some(widget_item);
    Ok(())
}

fn on_icon_event(app: &AppHandle, event: TrayIconEvent) {
    let TrayIconEvent::Click { button: MouseButton::Left, button_state, rect, .. } = event else { return };
    let tray = app.state::<Tray>();
    match button_state {
        MouseButtonState::Down => {
            let visible = app.get_webview_window(MINI).is_some_and(|w| w.is_visible().unwrap_or(false));
            let just_hidden = locked(&tray.mini_hidden_at).is_some_and(|at| at.elapsed() < TOGGLE_WINDOW);
            tray.open_at_press.store(visible || just_hidden, Ordering::Relaxed);
        }
        MouseButtonState::Up => {
            if tray.open_at_press.swap(false, Ordering::Relaxed) {
                hide_mini(app);
            } else {
                let at = rect.position.to_physical::<f64>(1.0);
                let size = rect.size.to_physical::<f64>(1.0);
                open_mini(app, Some(Area { x: at.x, y: at.y, w: size.width, h: size.height }));
            }
        }
    }
}

// ---------------------------------------------------------- mini-player ----

/// A rectangle in physical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Where the mini-player's top left corner goes: centered on the icon, on
/// the side of it that faces the middle of the screen, and always inside
/// `work`, the screen without its taskbar.
fn place(icon: Area, work: Area, (w, h): (f64, f64), gap: f64) -> (f64, f64) {
    let below = icon.y + icon.h / 2.0 < work.y + work.h / 2.0;
    let x = icon.x + icon.w / 2.0 - w / 2.0;
    let y = if below { icon.y + icon.h + gap } else { icon.y - h - gap };
    // max last: on a screen too small for it, the top left stays in view.
    (x.min(work.x + work.w - w - gap).max(work.x + gap), y.min(work.y + work.h - h - gap).max(work.y + gap))
}

/// Opens the mini-player by the icon, or by the mouse when the icon's place
/// isn't known. On its own thread: on Windows, making a window inside an
/// event handler deadlocks.
fn open_mini(app: &AppHandle, icon: Option<Area>) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Err(e) = show_mini(&app, icon) {
            log::error!("could not open the mini-player: {e}");
        }
    });
}

fn show_mini(app: &AppHandle, icon: Option<Area>) -> tauri::Result<()> {
    let tray = app.state::<Tray>();
    refresh_if_stale(app);
    // Read before the builder: a lock taken inside it is held until build()
    // returns. That waits for the main thread, where the reloading page's
    // commands may be waiting for the same lock.
    let background = settings(app).background();
    let window = {
        let _making = locked(&tray.making);
        match app.get_webview_window(MINI) {
            Some(w) => w,
            // Made on the first open, so it costs nothing until it's used.
            None => WebviewWindowBuilder::new(app, MINI, WebviewUrl::App("mini.html".into()))
                .title("MyAnimeRank mini-player")
                .inner_size(MINI_SIZE.0, MINI_SIZE.1)
                .decorations(false)
                .resizable(false)
                .maximizable(false)
                .minimizable(false)
                .skip_taskbar(true)
                .always_on_top(true)
                .visible(false)
                .background_color(background)
                .build()?,
        }
    };
    let icon = match icon {
        Some(a) => a,
        None => {
            let p = app.cursor_position()?;
            Area { x: p.x, y: p.y, w: 1.0, h: 1.0 }
        }
    };
    let monitor = match app.monitor_from_point(icon.x + icon.w / 2.0, icon.y + icon.h / 2.0)? {
        Some(m) => Some(m),
        None => app.primary_monitor()?,
    };
    if let Some(m) = monitor {
        let (scale, area) = (m.scale_factor(), m.work_area());
        let work = Area {
            x: area.position.x.into(),
            y: area.position.y.into(),
            w: area.size.width.into(),
            h: area.size.height.into(),
        };
        let (x, y) = place(icon, work, (MINI_SIZE.0 * scale, MINI_SIZE.1 * scale), MINI_GAP * scale);
        window.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))?;
    }
    tray.mini_opening.store(true, Ordering::SeqCst);
    let shown = window.show().and_then(|()| window.set_focus());
    // Its answer comes after both have been done.
    let _ = window.is_visible();
    tray.mini_opening.store(false, Ordering::SeqCst);
    shown?;
    app.emit_to(MINI, "mini-shown", ())?;
    // Its page looks for changes on AniList for every window.
    app.emit_to(MAIN, "mini-shown", ())
}

fn paint(window: &WebviewWindow, color: Color) {
    if let Err(e) = window.set_background_color(Some(color)) {
        log::warn!("could not color the {} window: {e}", window.label());
    }
}

/// The focus may have gone to another window. Like any tray flyout, the
/// mini-player goes away then. Only for the main thread, which also shows it:
/// on another, it could come up between the look at what's in front and the
/// hiding, and be closed for what was in front before it.
pub fn mini_lost_focus(app: &AppHandle) {
    if !mini_in_front(app) {
        hide_mini(app);
    }
}

/// On Windows "lost the focus" is what the page's own control says, also when
/// the focus only moved within the window, as it does while the page is made.
/// So ask which window is in front.
#[cfg(windows)]
fn mini_in_front(app: &AppHandle) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    if app.state::<Tray>().mini_opening.load(Ordering::SeqCst) {
        return true;
    }
    // SAFETY: takes nothing, and gives null when no window is in front.
    let front = unsafe { GetForegroundWindow() } as isize;
    app.get_webview_window(MINI).and_then(|w| w.hwnd().ok()).is_some_and(|h| h.0 as isize == front)
}

#[cfg(not(windows))]
fn mini_in_front(_: &AppHandle) -> bool {
    false
}

fn hide_mini(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MINI) else { return };
    if window.is_visible().unwrap_or(false) {
        *locked(&app.state::<Tray>().mini_hidden_at) = Some(Instant::now());
        let _ = window.hide();
    }
}

// ---------------------------------------------------------- main window ----

/// Brings the main window up from the tray, from behind, or from minimized.
pub fn show_main(app: &AppHandle) {
    refresh_if_stale(app);
    uncover_main(app);
}

/// The same without starting the page over, which would drop its edits.
pub fn uncover_main(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN) else { return };
    *locked(&app.state::<Tray>().main_hidden_at) = None;
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

/// See `STALE_AFTER`. Reloading the page is what a launch does: it pulls,
/// reloads the library and looks for an update. The daily backup, which a
/// launch also makes, comes first.
fn refresh_if_stale(app: &AppHandle) {
    refresh_if_hidden_for(app, STALE_AFTER);
}

pub fn refresh_if_hidden_for(app: &AppHandle, age: Duration) {
    let tray = app.state::<Tray>();
    let now = SystemTime::now();
    {
        let mut refreshed = locked(&tray.refreshed_at);
        if !is_stale(*locked(&tray.main_hidden_at), *refreshed, age, now) {
            return;
        }
        *refreshed = Some(now);
    }
    if let Some(state) = app.try_state::<crate::Shared>() {
        state.db.backup_if_due(crate::backup::Kind::Daily, crate::DAILY_BACKUP_EVERY);
    }
    if let Some(window) = app.get_webview_window(MAIN) {
        log::info!("main window was in the tray for a while; starting it over");
        if let Err(e) = window.reload() {
            log::error!("could not start the main window over: {e}");
        }
    }
}

pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let app = window.app_handle();
    match (window.label(), event) {
        (MAIN, WindowEvent::CloseRequested { api, .. }) => {
            let tray = app.state::<Tray>();
            let keep = locked(&tray.settings).close_to_tray;
            // The widget stays on the desktop, and needs the app to run.
            if keep && tray.available.load(Ordering::Relaxed) || widget::is_open(app) {
                api.prevent_close();
                hide_main(app);
            } else {
                // Quitting, rather than letting the window go: a hidden
                // mini-player would otherwise keep the app alive.
                api.prevent_close();
                quit::request(app);
            }
        }
        (MINI, WindowEvent::CloseRequested { api, .. }) => {
            api.prevent_close();
            hide_mini(app);
        }
        (WIDGET, WindowEvent::CloseRequested { api, .. }) => {
            api.prevent_close();
            let _ = widget::set_on(app, false);
        }
        (WIDGET, WindowEvent::Moved(to)) => widget::moved(app, *to),
        (MINI, WindowEvent::Focused(false)) => mini_lost_focus(app),
        _ => {}
    }
}

fn hide_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN) {
        *locked(&app.state::<Tray>().main_hidden_at) = Some(SystemTime::now());
        let _ = window.hide();
    }
}

/// The widget came or went. When it goes, so does an app that only kept
/// running for it.
pub fn widget_switched(app: &AppHandle, on: bool) {
    let tray = app.state::<Tray>();
    // Taken out of the lock: the call waits for the main thread, which may
    // be waiting for the lock.
    let item = locked(&tray.widget_item).clone();
    if let Some(item) = item {
        let _ = item.set_checked(on);
    }
    let in_tray = locked(&tray.settings).close_to_tray && tray.available.load(Ordering::Relaxed);
    if !on && !in_tray && locked(&tray.main_hidden_at).is_some() {
        quit::request(app);
        return;
    }
    widget::tell_main(app);
}

/// Tells the other windows that `from` changed the library through `path`.
pub fn library_changed(from: &WebviewWindow, path: &str) {
    for to in [MAIN, MINI, WIDGET] {
        if to == from.label() || from.get_webview_window(to).is_none() {
            continue;
        }
        if let Err(e) = from.emit_to(to, "library-changed", path) {
            log::warn!("could not tell the {to} window about a change: {e}");
        }
    }
}

// ------------------------------------------------------------- commands ----

#[derive(Serialize)]
pub struct TrayInfo {
    available: bool,
    close_to_tray: bool,
    widget: WidgetSettings,
}

#[tauri::command]
pub fn tray_info(tray: tauri::State<'_, Tray>) -> TrayInfo {
    let settings = *locked(&tray.settings);
    TrayInfo { available: tray.available.load(Ordering::Relaxed), close_to_tray: settings.close_to_tray, widget: settings.widget }
}

#[tauri::command]
pub fn set_close_to_tray(tray: tauri::State<'_, Tray>, keep: bool) -> Result<(), String> {
    change_settings(&tray, |s| s.close_to_tray = keep)
}

/// Colors the windows behind the pages like the theme, and has an open
/// mini-player and widget change with the main window. The page calls this at every
/// launch and when a theme is picked.
#[tauri::command]
pub fn set_theme(app: AppHandle, tray: tauri::State<'_, Tray>, theme: String, background: [u8; 3]) -> Result<(), String> {
    let changed = locked(&tray.settings).background != Some(background);
    for label in [MAIN, MINI, WIDGET] {
        if let Some(window) = app.get_webview_window(label) {
            paint(&window, Color(background[0], background[1], background[2], 255));
        }
    }
    for label in [MINI, WIDGET] {
        if app.get_webview_window(label).is_some() {
            if let Err(e) = app.emit_to(label, "theme-changed", &theme) {
                log::warn!("could not tell the {label} window about the theme: {e}");
            }
        }
    }
    if changed {
        change_settings(&tray, |s| s.background = Some(background))?;
    }
    Ok(())
}

/// The settings as they are now.
pub fn settings(app: &AppHandle) -> Settings {
    *locked(&app.state::<Tray>().settings)
}

pub fn change_settings(tray: &Tray, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    // Held until it's written, so the newest settings are the last on disk.
    let path = locked(&tray.settings_path);
    let settings = {
        let mut s = locked(&tray.settings);
        change(&mut s);
        *s
    };
    let path = path.as_deref().ok_or("no config folder")?;
    settings.save(path).map_err(|e| {
        log::error!("could not save {}: {e}", path.display());
        e.to_string()
    })
}

#[tauri::command]
pub fn hide_mini_player(app: AppHandle) {
    hide_mini(&app);
}

/// The mini-player's and the widget's way to the main window, on title `id` when given.
#[tauri::command]
pub async fn open_main(app: AppHandle, id: Option<i64>) {
    *locked(&app.state::<Tray>().open_title) = id;
    hide_mini(&app);
    show_main(&app);
    if id.is_some() {
        let _ = app.emit_to(MAIN, "open-title", ());
    }
}

/// The title the main window was asked to show, handed over once.
#[tauri::command]
pub fn take_open_title(tray: tauri::State<'_, Tray>) -> Option<i64> {
    locked(&tray.open_title).take()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (f64, f64) = (340.0, 460.0);
    fn area(x: f64, y: f64, w: f64, h: f64) -> Area {
        Area { x, y, w, h }
    }

    #[test]
    fn placed_above_a_bottom_taskbar_and_inside_the_screen() {
        let work = area(0.0, 0.0, 1920.0, 1032.0);
        assert_eq!(place(area(1500.0, 1040.0, 24.0, 32.0), work, SIZE, 8.0), (1342.0, 564.0));
        // An icon in the corner: moved in from the right edge.
        assert_eq!(place(area(1890.0, 1040.0, 24.0, 32.0), work, SIZE, 8.0).0, 1572.0);
        // An icon in Windows' overflow flyout, above the taskbar.
        assert_eq!(place(area(1500.0, 900.0, 24.0, 32.0), work, SIZE, 8.0).1, 432.0);
    }

    #[test]
    fn placed_below_a_top_bar_and_beside_a_side_taskbar() {
        assert_eq!(place(area(1500.0, 0.0, 24.0, 30.0), area(0.0, 30.0, 1920.0, 1050.0), SIZE, 8.0), (1342.0, 38.0));
        assert_eq!(place(area(10.0, 1000.0, 24.0, 32.0), area(48.0, 0.0, 1872.0, 1080.0), SIZE, 8.0), (56.0, 532.0));
    }

    #[test]
    fn placed_on_a_monitor_left_of_the_first_and_on_a_tiny_one() {
        let work = area(-1920.0, 0.0, 1920.0, 1032.0);
        assert_eq!(place(area(-30.0, 1040.0, 24.0, 32.0), work, SIZE, 8.0), (-348.0, 564.0));
        assert_eq!(place(area(100.0, 290.0, 24.0, 24.0), area(0.0, 0.0, 300.0, 300.0), SIZE, 8.0), (8.0, 8.0));
    }

    #[test]
    fn stale_only_after_a_long_hide() {
        let now = SystemTime::now();
        let ago = |mins: u64| Some(now - Duration::from_secs(mins * 60));
        assert!(!is_stale(None, None, STALE_AFTER, now), "shown");
        assert!(!is_stale(ago(14), None, STALE_AFTER, now));
        assert!(is_stale(ago(15), None, STALE_AFTER, now));
        assert!(!is_stale(ago(60), ago(5), STALE_AFTER, now), "started over 5 minutes ago");
        assert!(is_stale(ago(60), ago(20), STALE_AFTER, now));
        assert!(!is_stale(Some(now + Duration::from_secs(60)), None, STALE_AFTER, now), "clock set back");
    }

    #[test]
    fn settings_survive_a_restart_and_a_bad_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join("settings.json");
        assert!(!Settings::load(&path).close_to_tray);
        for keep in [true, false] {
            let saved = Settings { close_to_tray: keep, background: Some([244, 240, 230]), widget: WidgetSettings { on: keep, ..Default::default() } };
            saved.save(&path).unwrap();
            assert_eq!(Settings::load(&path), saved);
        }
        std::fs::write(&path, "{ nope").unwrap();
        assert!(!Settings::load(&path).close_to_tray);
        std::fs::write(&path, "{}").unwrap();
        assert!(!Settings::load(&path).close_to_tray);
        // Written by a version without themes or the widget.
        std::fs::write(&path, r#"{"close_to_tray":true}"#).unwrap();
        assert_eq!(Settings::load(&path), Settings { close_to_tray: true, ..Default::default() });
        assert_eq!(Settings::load(&path).background(), Color(12, 13, 16, 255));
    }
}

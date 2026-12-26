//! The desktop widget (PRD 4.51, backlog idea 90): a small window that stays
//! on the desktop with the next episode to air and what you're watching.
//!
//! Its page is the mini-player's (`mini.html?widget`), so +1 saves the same
//! way. It sits beneath every other window unless it's pinned on top, and
//! comes back where it was when the app starts. While it's on, closing the
//! main window only hides it, as the widget needs the app running. Whether
//! it's on, pinned, and where it sits are in `settings.json` (`tray.rs`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::quit;
use crate::tray::{self, locked, Area, Tray};

pub const WIDGET: &str = "widget";
/// The widget's size in logical pixels.
const SIZE: (f64, f64) = (340.0, 430.0);
/// Space kept to the screen's corner until you move it.
const GAP: f64 = 24.0;
/// A drag reports every step; the place is saved once it has rested this long.
const SETTLED: Duration = Duration::from_millis(500);
/// A closed widget whose page never says its clicks are saved goes after this.
const LAST_SAVES: Duration = Duration::from_secs(60);
/// A main window that stays closed behind the widget starts over this often,
/// so changes made on AniList still come in.
const REFRESH_EVERY: Duration = Duration::from_secs(6 * 3600);

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetSettings {
    pub on: bool,
    /// On top of other windows instead of beneath them.
    pub pinned: bool,
    /// Its top left corner in physical screen pixels, once it has been moved.
    pub position: Option<(i32, i32)>,
}

#[derive(Default)]
pub struct Widget {
    /// Held while the window is made or closed, so two clicks can't make two.
    making: Mutex<()>,
    /// You took hold of its title bar since it opened. Until then a move isn't
    /// yours: Linux may report [0, 0] for a window that has just been placed,
    /// and a window manager may shift it.
    grabbed: AtomicBool,
    moved_to: Mutex<Option<(i32, i32)>>,
    moves: AtomicU64,
    saving: AtomicBool,
}

/// Whether the widget is on screen, which keeps the app running.
pub fn is_open(app: &AppHandle) -> bool {
    tray::settings(app).widget.on && app.get_webview_window(WIDGET).is_some()
}

/// Opens it at launch when it was left on.
pub fn setup(app: &AppHandle) {
    #[cfg(windows)]
    desktop::watch(app);
    if tray::settings(app).widget.on {
        apply(app);
    }
}

/// Turns the widget on or off, wherever that was asked.
pub fn set_on(app: &AppHandle, on: bool) -> Result<(), String> {
    let saved = tray::change_settings(&app.state::<Tray>(), |s| s.widget.on = on);
    apply(app);
    saved
}

/// Opens or closes the window to match the setting. On its own thread: on
/// Windows, making a window inside an event handler deadlocks.
fn apply(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let state = app.state::<Widget>();
        let _making = locked(&state.making);
        // Read now: it may have been switched again since.
        let on = tray::settings(&app).widget.on;
        let done = match app.get_webview_window(WIDGET) {
            None if on => show(&app),
            // Turned on again while its last clicks were being saved.
            Some(window) if on => window.show(),
            Some(window) => close(&app, &window),
            None => Ok(()),
        };
        if let Err(e) = done {
            log::error!("could not open or close the widget: {e}");
        }
        tray::widget_switched(&app, on);
    });
}

/// Takes it off the screen, and lets its page go once its clicks are saved.
fn close(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    if !quit::is_listening(app, WIDGET) {
        return window.destroy(); // still loading: nothing was clicked
    }
    window.hide()?;
    window.emit_to(WIDGET, "widget-closing", ())?;
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(LAST_SAVES);
        finish_closing(&app);
    });
    Ok(())
}

fn finish_closing(app: &AppHandle) {
    let state = app.state::<Widget>();
    let _making = locked(&state.making);
    if tray::settings(app).widget.on {
        return;
    }
    let Some(window) = app.get_webview_window(WIDGET) else { return };
    if let Err(e) = window.destroy() {
        log::error!("could not close the widget: {e}");
    }
    quit::gone(app, WIDGET);
}

fn show(app: &AppHandle) -> tauri::Result<()> {
    app.state::<Widget>().grabbed.store(false, Ordering::SeqCst);
    let settings = tray::settings(app);
    let window = WebviewWindowBuilder::new(app, WIDGET, WebviewUrl::App("mini.html?widget".into()))
        .title("MyAnimeRank widget")
        .inner_size(SIZE.0, SIZE.1)
        .decorations(false)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .skip_taskbar(true)
        .visible(false)
        .focused(false)
        .accept_first_mouse(true)
        .background_color(settings.background())
        .build()?;
    let screen = |m: &tauri::window::Monitor| {
        let (area, scale) = (m.work_area(), m.scale_factor());
        let (at, size) = (area.position, area.size);
        (Area { x: at.x.into(), y: at.y.into(), w: size.width.into(), h: size.height.into() }, scale)
    };
    let mut screens: Vec<_> = app.primary_monitor()?.iter().map(screen).collect();
    screens.extend(app.available_monitors()?.iter().map(screen));
    if let Some((x, y)) = place(settings.widget.position, &screens) {
        window.set_position(PhysicalPosition::new(x, y))?;
    }
    stack(&window, settings.widget.pinned)?;
    window.show()
}

/// Above every other window, or beneath them all. In this order the window
/// never passes in front of the others on its way down.
fn stack(window: &WebviewWindow, on_top: bool) -> tauri::Result<()> {
    window.set_always_on_bottom(!on_top)?;
    window.set_always_on_top(on_top)
}

/// Where the widget's top left corner goes: where it was left, moved inside
/// that screen if need be, or the first screen's top right corner when it was
/// never moved or that screen is gone. `screens` are work areas in physical
/// pixels with their scale, the primary one first.
fn place(saved: Option<(i32, i32)>, screens: &[(Area, f64)]) -> Option<(i32, i32)> {
    let size = |scale: f64| (SIZE.0 * scale, SIZE.1 * scale);
    let kept = saved.and_then(|(x, y)| {
        let (x, y) = (f64::from(x), f64::from(y));
        let (area, scale) = screens.iter().find(|(a, scale)| {
            let (cx, cy) = (x + size(*scale).0 / 2.0, y + size(*scale).1 / 2.0);
            cx >= a.x && cx < a.x + a.w && cy >= a.y && cy < a.y + a.h
        })?;
        let (w, h) = size(*scale);
        Some((x.min(area.x + area.w - w).max(area.x), y.min(area.y + area.h - h).max(area.y)))
    });
    let (x, y) = kept.or_else(|| {
        let (area, scale) = screens.first()?;
        Some(((area.x + area.w - size(*scale).0 - GAP * scale).max(area.x), area.y + GAP * scale))
    })?;
    Some((x.round() as i32, y.round() as i32))
}

/// Remembers where you dragged it.
pub fn moved(app: &AppHandle, to: PhysicalPosition<i32>) {
    let state = app.state::<Widget>();
    *locked(&state.moved_to) = Some((to.x, to.y));
    state.moves.fetch_add(1, Ordering::SeqCst);
    if state.saving.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let state = app.state::<Widget>();
        loop {
            let before = state.moves.load(Ordering::SeqCst);
            std::thread::sleep(SETTLED);
            if state.moves.load(Ordering::SeqCst) == before {
                break;
            }
        }
        // Cleared first: a move from here on starts a save of its own.
        state.saving.store(false, Ordering::SeqCst);
        // Asked only now: the page's word may come after the first steps.
        if !state.grabbed.load(Ordering::SeqCst) {
            return;
        }
        let position = *locked(&state.moved_to);
        // A failure is logged there, and only costs the place.
        let _ = tray::change_settings(&app.state::<Tray>(), |s| s.widget.position = position);
    });
}

// ------------------------------------------------------------- commands ----

#[tauri::command]
pub async fn set_widget(app: AppHandle, on: bool) -> Result<(), String> {
    set_on(&app, on)
}

#[tauri::command]
pub async fn set_widget_pinned(app: AppHandle, pinned: bool) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WIDGET) {
        stack(&window, pinned).map_err(|e| e.to_string())?;
    }
    tray::change_settings(&app.state::<Tray>(), |s| s.widget.pinned = pinned)
}

/// The mouse went down on the widget's title bar, so a move from here is yours.
#[tauri::command]
pub fn widget_grabbed(state: tauri::State<'_, Widget>) {
    state.grabbed.store(true, Ordering::SeqCst);
}

/// The widget's page has saved its last clicks, after `widget-closing`.
#[tauri::command]
pub async fn widget_done(app: AppHandle) {
    finish_closing(&app);
}

/// The widget's page calls this now and then.
#[tauri::command]
pub async fn refresh_behind_widget(app: AppHandle) {
    tray::refresh_if_hidden_for(&app, REFRESH_EVERY);
}

/// Tells the main window's Settings that the widget came or went.
pub fn tell_main(app: &AppHandle) {
    if let Err(e) = app.emit_to(tray::MAIN, "tray-changed", ()) {
        log::warn!("could not tell the main window about the widget: {e}");
    }
}

// ----------------------------------------------------- showing the desktop ----

/// Whether the widget has to come up now that a window of `class` has the
/// focus. None: leave it as it is. Win+D and a click on the wallpaper bring
/// the desktop in front of a window that's beneath all others. The taskbar
/// and the widget itself can have the focus either way.
#[cfg(any(windows, test))]
fn over_desktop(class: &str, is_widget: bool) -> Option<bool> {
    match class {
        _ if is_widget => None,
        "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" => None,
        "Progman" | "WorkerW" => Some(true),
        _ => Some(false),
    }
}

#[cfg(windows)]
mod desktop {
    use std::sync::mpsc::{channel, Sender};
    use std::sync::OnceLock;

    use tauri::{AppHandle, Manager};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT};

    use super::{over_desktop, stack, WIDGET};

    /// The window that took the focus, and its class.
    static FOCUSED: OnceLock<Sender<(isize, String)>> = OnceLock::new();

    /// Follows which window has the focus for as long as the app runs. Called
    /// on the main thread, whose event loop delivers the events.
    pub fn watch(app: &AppHandle) {
        let (tx, rx) = channel();
        if FOCUSED.set(tx).is_err() {
            return;
        }
        let app = app.clone();
        std::thread::spawn(move || {
            for (hwnd, class) in rx {
                // The mini-player's page doesn't always say so when it loses the focus.
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || crate::tray::mini_lost_focus(&handle));
                let Some(window) = app.get_webview_window(WIDGET) else { continue };
                if crate::tray::settings(&app).widget.pinned {
                    continue;
                }
                let is_widget = window.hwnd().is_ok_and(|h| h.0 as isize == hwnd);
                let Some(up) = over_desktop(&class, is_widget) else { continue };
                if let Err(e) = stack(&window, up) {
                    log::warn!("could not move the widget with the desktop: {e}");
                }
            }
        });
        // SAFETY: `on_focus` has the signature asked for and lives forever.
        let hook = unsafe {
            SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), Some(on_focus), 0, 0, WINEVENT_OUTOFCONTEXT)
        };
        if hook.is_null() {
            log::warn!("the widget can't follow Show desktop: no focus events");
        }
    }

    unsafe extern "system" fn on_focus(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
        let mut name = [0u16; 64];
        // SAFETY: the buffer and its length belong together; a window that's
        // gone by now gives 0.
        let len = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) }.max(0) as usize;
        if let Some(tx) = FOCUSED.get() {
            let _ = tx.send((hwnd as isize, String::from_utf16_lossy(&name[..len])));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: (Area, f64) = (Area { x: 0.0, y: 0.0, w: 1920.0, h: 1032.0 }, 1.0);
    /// Left of the main screen, at 150%.
    const LEFT: (Area, f64) = (Area { x: -2560.0, y: 0.0, w: 2560.0, h: 1400.0 }, 1.5);

    #[test]
    fn starts_in_the_top_right_corner_and_stays_where_it_is_put() {
        assert_eq!(place(None, &[MAIN, LEFT]), Some((1556, 24)));
        assert_eq!(place(None, &[LEFT]), Some((-546, 36)));
        assert_eq!(place(Some((100, 200)), &[MAIN, LEFT]), Some((100, 200)));
        assert_eq!(place(Some((-1000, 300)), &[MAIN, LEFT]), Some((-1000, 300)));
        assert_eq!(place(None, &[]), None);
    }

    #[test]
    fn comes_back_inside_a_screen_that_changed() {
        assert_eq!(place(Some((1700, 750)), &[MAIN]), Some((1580, 602)), "partly outside");
        assert_eq!(place(Some((-40, -30)), &[MAIN]), Some((0, 0)));
        assert_eq!(place(Some((-1000, 300)), &[MAIN]), Some((1556, 24)), "its screen is gone");
    }

    #[test]
    fn comes_up_with_the_desktop_only() {
        for (class, up) in [("WorkerW", Some(true)), ("Progman", Some(true)), ("Shell_TrayWnd", None), ("CabinetWClass", Some(false)), ("", Some(false))] {
            assert_eq!(over_desktop(class, false), up, "{class}");
        }
        assert_eq!(over_desktop("Tauri Window", true), None, "a click on the widget leaves it up");
    }
}

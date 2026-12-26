//! Quitting without losing an edit (PRD 4.35, FR-327).
//!
//! An edit shows on the page before it's saved, and a page can have more of
//! them waiting their turn, which only the page knows. So every way of
//! quitting asks each window's page first, and the app goes once they've all
//! said their edits are saved. If that takes longer than `PATIENCE`, or one
//! couldn't be saved, it asks you. The answer "Close anyway" always closes it,
//! and a page that's stuck can't stop the question.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::tray::{self, locked, MAIN};

/// How long saving may take before the question. A save normally takes a few
/// milliseconds.
const PATIENCE: Duration = Duration::from_secs(3);
/// Closing again while the question is up quits, unless it only just came up:
/// that click was aimed at the window.
const SEEN: Duration = Duration::from_secs(1);

/// What a window's page has said about its edits.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Reply {
    None,
    Saving,
    Saved,
    /// One couldn't be saved, and the page still says so.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Next {
    Wait,
    Exit,
    Ask { failed: bool },
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Waiting {
        round: u32,
        replies: Vec<(String, Reply)>,
        /// The mini-player or the widget lost an edit meanwhile.
        lost: bool,
    },
    Asking { since: Instant },
}

#[derive(Default)]
pub struct Quit {
    phase: Mutex<Phase>,
    rounds: Mutex<u32>,
    /// The windows whose page listens. One still loading has no edits.
    listening: Mutex<Vec<String>>,
}

fn next(replies: &[(String, Reply)], lost: bool, time_is_up: bool) -> Next {
    let any = |reply| replies.iter().any(|(_, r)| *r == reply);
    if !time_is_up && (any(Reply::None) || any(Reply::Saving)) {
        return Next::Wait;
    }
    // Only the main window's silence counts: a hidden mini-player may be
    // asleep, and one with a save under way has said so.
    let silent = replies.iter().any(|(label, r)| label == MAIN && *r == Reply::None);
    let failed = lost || any(Reply::Failed);
    if failed || any(Reply::Saving) || silent {
        return Next::Ask { failed };
    }
    Next::Exit
}

/// Quits, once every edit is saved or you say so.
pub fn request(app: &AppHandle) {
    let quit = app.state::<Quit>();
    let windows: Vec<String> = locked(&quit.listening).iter().filter(|l| app.get_webview_window(l).is_some()).cloned().collect();
    let round = {
        let mut phase = locked(&quit.phase);
        match &*phase {
            Phase::Waiting { .. } => return,
            Phase::Asking { since } => {
                if since.elapsed() >= SEEN {
                    app.exit(0);
                }
                return;
            }
            Phase::Idle => {}
        }
        if windows.is_empty() {
            app.exit(0);
            return;
        }
        let mut rounds = locked(&quit.rounds);
        *rounds += 1;
        *phase = Phase::Waiting { round: *rounds, replies: windows.iter().map(|l| (l.clone(), Reply::None)).collect(), lost: false };
        *rounds
    };
    for label in &windows {
        if let Err(e) = app.emit_to(label.as_str(), "quit-asked", round) {
            log::warn!("could not ask the {label} window about its edits: {e}");
        }
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(PATIENCE);
        go_on(&app, Some(round), None, true);
    });
}

/// Takes in one reply, or that time is up, and does what follows from it.
/// Without a `round` it's about whichever is under way.
fn go_on(app: &AppHandle, round: Option<u32>, reply: Option<(&str, Reply)>, time_is_up: bool) {
    let quit = app.state::<Quit>();
    let next = {
        let mut phase = locked(&quit.phase);
        let Phase::Waiting { round: now, replies, lost } = &mut *phase else { return };
        if round.is_some_and(|r| r != *now) {
            return;
        }
        if let Some((from, reply)) = reply {
            for (label, r) in replies.iter_mut().filter(|(label, _)| label == from) {
                log::debug!("quitting: {label} says {reply:?}");
                *r = reply;
            }
        }
        let next = next(replies, *lost, time_is_up);
        if let Next::Ask { .. } = next {
            *phase = Phase::Asking { since: Instant::now() };
        }
        next
    };
    match next {
        Next::Wait => {}
        Next::Exit => app.exit(0),
        Next::Ask { failed } => ask(app, failed),
    }
}

fn ask(app: &AppHandle, failed: bool) {
    log::warn!("quitting with edits that {}; asking first", if failed { "couldn't be saved" } else { "aren't saved yet" });
    // Quitting from the tray, the window can be hidden. It shows which title.
    tray::uncover_main(app);
    let text = if failed {
        "A change you made couldn't be saved. Keep the app open to see it and try again."
    } else {
        "Your last changes aren't saved yet. If you close now, they may be lost."
    };
    let mut dialog = app
        .dialog()
        .message(text)
        .title("Close MyAnimeRank?")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom("Close anyway".into(), "Keep open".into()));
    if let Some(window) = app.get_webview_window(MAIN) {
        dialog = dialog.parent(&window);
    }
    let handle = app.clone();
    dialog.show(move |close| {
        if close {
            handle.exit(0);
        } else {
            *locked(&handle.state::<Quit>().phase) = Phase::Idle;
        }
    });
}

/// A window's page listens for `quit-asked` from now on.
#[tauri::command]
pub fn quit_listening(window: WebviewWindow, quit: tauri::State<'_, Quit>) {
    let mut listening = locked(&quit.listening);
    if !listening.iter().any(|l| l == window.label()) {
        listening.push(window.label().to_string());
    }
}

/// Whether this window's page listens.
pub fn is_listening(app: &AppHandle, label: &str) -> bool {
    locked(&app.state::<Quit>().listening).iter().any(|l| l == label)
}

/// A window goes away for good, with its edits done.
pub fn gone(app: &AppHandle, label: &str) {
    locked(&app.state::<Quit>().listening).retain(|l| l != label);
    go_on(app, None, Some((label, Reply::Saved)), false);
}

/// The mini-player or the widget couldn't save an edit of this title. The main
/// window says so, as the other two can be gone from the screen by then.
#[tauri::command]
pub fn edit_lost(app: AppHandle, id: i64) {
    if let Phase::Waiting { lost, .. } = &mut *locked(&app.state::<Quit>().phase) {
        *lost = true;
    }
    if let Err(e) = app.emit_to(MAIN, "edit-lost", id) {
        log::warn!("could not tell the main window about a lost edit: {e}");
    }
}

/// A page's answer to `quit-asked`: "saving" right away, then "saved" or
/// "failed".
#[tauri::command]
pub fn quit_answer(window: WebviewWindow, round: u32, reply: String) {
    let reply = match reply.as_str() {
        "saving" => Reply::Saving,
        "saved" => Reply::Saved,
        _ => Reply::Failed,
    };
    go_on(window.app_handle(), Some(round), Some((window.label(), reply)), false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray::MINI;

    fn at(main: Reply, mini: Reply, time_is_up: bool) -> Next {
        next(&[(MAIN.into(), main), (MINI.into(), mini)], false, time_is_up)
    }

    #[test]
    fn goes_as_soon_as_every_window_is_done() {
        assert_eq!(at(Reply::Saved, Reply::Saved, false), Next::Exit);
        for busy in [Reply::None, Reply::Saving] {
            assert_eq!(at(busy, Reply::Saved, false), Next::Wait);
            assert_eq!(at(Reply::Saved, busy, false), Next::Wait);
        }
    }

    #[test]
    fn asks_when_an_edit_could_be_lost() {
        assert_eq!(at(Reply::Saving, Reply::Saved, true), Next::Ask { failed: false });
        assert_eq!(at(Reply::Saved, Reply::Saving, true), Next::Ask { failed: false });
        assert_eq!(at(Reply::None, Reply::Saved, true), Next::Ask { failed: false });
        assert_eq!(at(Reply::Failed, Reply::Saved, false), Next::Ask { failed: true });
        // The rest may still be saved, so it isn't cut short.
        assert_eq!(at(Reply::Failed, Reply::Saving, false), Next::Wait);
        assert_eq!(at(Reply::Failed, Reply::Saving, true), Next::Ask { failed: true });
    }

    #[test]
    fn an_edit_lost_meanwhile_asks_once_the_rest_is_done() {
        let done = [(MAIN.to_string(), Reply::Saved)];
        assert_eq!(next(&done, true, false), Next::Ask { failed: true });
        assert_eq!(next(&[(MAIN.to_string(), Reply::Saving)], true, false), Next::Wait);
    }

    #[test]
    fn a_silent_mini_player_never_asks() {
        assert_eq!(at(Reply::Saved, Reply::None, true), Next::Exit);
    }
}

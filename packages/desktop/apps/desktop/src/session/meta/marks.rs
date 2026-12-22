//! Mute and "Mark as unread" belong to the session on its server (`experimental.mute` and
//! `experimental.unread`), so every app on that server shows the same. Rows, menus and
//! notifications read this app's own copy (`session_menu::preferences`, `session_menu::unread`),
//! which also knows sessions that aren't loaded and is there on the first frame. What the server
//! says lands in that copy here; a server from before the marks says nothing, and the copy is all
//! there is.

#![forbid(unsafe_code)]

use opencode_kit::client::Write;
use opencode_kit::model::{SessionInfo, SessionMute};
use opencode_kit::servers::ServerKey;
use serde_json::Value;

use crate::App;
use crate::session_menu::{preferences, unread};

/// Takes in what the active server says of the `sessions` it just sent. Until it has the marks this
/// app has kept (`share`), a session it doesn't mark keeps the mark it has here.
pub(crate) fn landed(s: &mut App, sessions: &[SessionInfo]) {
    if !keeps_marks(sessions) {
        return;
    }
    let server = crate::servers::runtime::active(s).clone();
    if !preferences::shared(&server) && kept(s, &server).is_some_and(|(muted, unread)| muted.is_empty() && unread.is_empty()) {
        preferences::set_shared(s, &server);
    }
    let shared = preferences::shared(&server);
    for info in sessions {
        if shared || info.mute == SessionMute::On {
            preferences::mute_landed(s, &server, &info.id, info.mute, info.muted_until());
        }
        if shared || info.marked_unread {
            unread::landed(s, &server, &info.id, info.marked_unread);
        }
    }
}

/// Sends the active server the marks this app kept before the server could, once
/// (`preferences::set_shared` when they arrive). A try that failed goes again with the next session
/// list.
pub(crate) fn share(s: &mut App) {
    let server = crate::servers::runtime::active(s).clone();
    if preferences::shared(&server) || !keeps_marks(&s.sessions) {
        return;
    }
    if let Some((muted, unread)) = kept(s, &server) {
        s.write_quiet(Write::ShareMarks { muted, unread }).ok();
    }
}

/// Whether the server that sent `sessions` keeps marks: one from before them says nothing of them.
fn keeps_marks(sessions: &[SessionInfo]) -> bool {
    sessions.iter().any(|info| info.mute != SessionMute::Unknown)
}

/// The sessions on `server` this app has muted and marked unread; `None` until they're read from
/// storage, which the first session list can beat.
fn kept(s: &mut App, server: &ServerKey) -> Option<(Vec<String>, Vec<String>)> {
    crate::session_menu::hydrate(s);
    if preferences::current_generation() == 0 || unread::current_generation() == 0 {
        return None;
    }
    Some((preferences::muted_ids(server), unread::marked(server)))
}

/// A mark changed on the active server (`session.mute.updated`, `session.unread.updated`), here or
/// in another app; `true` when it's news here.
pub(crate) fn changed(s: &mut App, ty: &str, data: &Value, id: &str) -> bool {
    let server = crate::servers::runtime::active(s).clone();
    if ty == "session.unread.updated" {
        return unread::landed(s, &server, id, data["unread"].as_bool() == Some(true));
    }
    let mute = if data["mute"].is_object() { SessionMute::On } else { SessionMute::Off };
    preferences::mute_landed(s, &server, id, mute, data["mute"]["until"].as_i64())
}

/// Session `id` was viewed, here or in another app, which clears its mark on a server that keeps one.
pub(crate) fn viewed(s: &mut App, id: &str) -> bool {
    let server = crate::servers::runtime::active(s).clone();
    preferences::shared(&server) && unread::landed(s, &server, id, false)
}

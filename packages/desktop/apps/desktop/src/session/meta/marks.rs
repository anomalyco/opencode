//! Mute and "Mark as unread" belong to the session on its server (`experimental.mute` and
//! `experimental.unread`), so every app on that server shows the same. Rows, menus and
//! notifications read this app's own copy (`session_menu::preferences`, `session_menu::unread`),
//! which also knows sessions that aren't loaded and is there on the first frame. What the server
//! says lands in that copy here; a server from before the marks says nothing, and the copy is all
//! there is.

#![forbid(unsafe_code)]

use opencode_kit::model::{SessionInfo, SessionMute};
use serde_json::Value;

use crate::App;
use crate::session_menu::{preferences, unread};

/// Takes in what the active server says of the `sessions` it just sent.
pub(crate) fn landed(s: &mut App, sessions: &[SessionInfo]) {
    let server = crate::servers::runtime::active(s).clone();
    for info in sessions.iter().filter(|info| info.mute != SessionMute::Unknown) {
        preferences::mute_landed(s, &server, &info.id, info.mute, info.muted_until());
        unread::landed(s, &server, &info.id, info.marked_unread);
    }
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

/// Session `id` was viewed, here or in another app, which clears its mark.
pub(crate) fn viewed(s: &mut App, id: &str) -> bool {
    let server = crate::servers::runtime::active(s).clone();
    unread::landed(s, &server, id, false)
}

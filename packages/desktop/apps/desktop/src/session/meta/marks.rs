//! Mute belongs to the session on its server (`mute`), so every app on that server shows the same.
//! Rows, menus and notifications read this app's own copy (`session_menu::preferences`), which also
//! knows sessions that aren't loaded and is there on the first frame. What the server says lands in
//! that copy here; a server from before mutes says nothing, and the copy is all there is.

#![forbid(unsafe_code)]

use opencode_kit::model::{SessionInfo, SessionMute};
use serde_json::Value;

use crate::App;
use crate::session_menu::preferences;

/// Takes in what the active server says of the `sessions` it just sent.
pub(crate) fn landed(s: &mut App, sessions: &[SessionInfo]) {
    let server = crate::servers::runtime::active(s).clone();
    for info in sessions {
        preferences::mute_landed(s, &server, &info.id, info.mute, info.muted_until());
    }
}

/// Session `id` was muted or unmuted on the active server (`session.mute.updated`), here or in
/// another app; `true` when it's news here.
pub(crate) fn changed(s: &mut App, data: &Value, id: &str) -> bool {
    let server = crate::servers::runtime::active(s).clone();
    let mute = if data["mute"].is_object() { SessionMute::On } else { SessionMute::Off };
    preferences::mute_landed(s, &server, id, mute, data["mute"]["until"].as_i64())
}

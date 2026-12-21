//! The session list a launch draws before its server answers: the projects and the newest
//! sessions the app's own server last listed, kept in the app's saved state (the boot record, so
//! the first frame has them with no file read of its own) and put back before the first frame.
//! Home, the sidebar's lists and the tabs' avatars then show what they showed, not placeholder
//! rows or a spinner, for as long as the server takes; its first answer replaces them, and a
//! session it no longer lists goes then.
//!
//! It stands in for a server that is there: one that took the launch's connection
//! (`boot::reached`: the head start's, asked from the top of `main`, has usually been taken by
//! the time the state is read) and hasn't answered. With no server running the window is what
//! it was without the list: Home's setup card, not a list that shows and then gives way to it.
//!
//! OpenCode Desktop keeps no such copy: its window shows a splash until its server is ready
//! (`packages/desktop/src/renderer/startup/machine.ts`), and Home's list shows placeholder rows
//! while it loads (`packages/app/src/home/sessions/load-machine.ts`).
//!
//! What it is not: live. Nothing in it says a session is running (that comes from the server's
//! `session/active`, which a launch always reads), so a session that was streaming when the app
//! quit shows as a plain row until the server says otherwise.
//!
//! Written when the first reads land and as a window hides, closes or quits: never per event.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, PoisonError};

use opencode_kit::model::SessionInfo;
pub use opencode_runtime::saved_list::SavedList;
use opencode_runtime::saved_list::{
    DecodedProject, decode, encode_payload, encode_sessions, materialize_projects,
};

use crate::App;

/// Desktop's global storage name: what every window shares, all of it in the boot record.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.launch.list";
/// Matches Home's visible root session cap (`HOME_SESSION_LIMIT = 64`, `packages/app/src/home/sessions/index.ts`).
const SESSIONS: usize = crate::home_search::HOME_SESSION_LIMIT;

/// Pure-`Send` pre-decoded `rune.launch.list` payload staged by `PrewarmedWindowBoot`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PrewarmedSavedList {
    server_base: String,
    projects: Vec<DecodedProject>,
    sessions: Vec<SessionInfo>,
}

#[cfg(not(target_arch = "wasm32"))]
static PREWARMED_LIST: Mutex<Option<PrewarmedSavedList>> = Mutex::new(None);

/// Pure-`Send` decode of `rune.launch.list` ahead of `App::new_window` with zero global/shared
/// side effects until [`restore`] confirms eligibility.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn prewarm(server_base: &str) -> Option<PrewarmedSavedList> {
    if !super::super::boot::reached() {
        return None;
    }
    let (projects, sessions) = decode_saved_list(server_base)?;
    Some(PrewarmedSavedList { server_base: server_base.to_owned(), projects, sessions })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stage_prewarmed(list: PrewarmedSavedList) {
    let mut guard = PREWARMED_LIST.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = Some(list);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn clear_prewarmed() {
    let mut guard = PREWARMED_LIST.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = None;
}

#[cfg(not(target_arch = "wasm32"))]
fn take_prewarmed(server_base: &str) -> Option<(Vec<DecodedProject>, Vec<SessionInfo>)> {
    let mut guard = PREWARMED_LIST.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.as_ref().is_some_and(|p| p.server_base == server_base) {
        guard.take().map(|p| (p.projects, p.sessions))
    } else {
        None
    }
}

fn decode_saved_list(server_base: &str) -> Option<(Vec<DecodedProject>, Vec<SessionInfo>)> {
    let (storage_key, server_id) = super::scope(server_base, KEY);
    let raw = crate::storage::text(GLOBAL, &storage_key)?;
    decode(&raw, &server_id)
}

/// Before the first frame of a window whose server answers after it, or as soon after as the
/// server has taken the launch's connection: the saved list. True when it was put back.
pub(crate) fn restore(s: &mut App) -> bool {
    if !s.persists() || !crate::servers::runtime::active(s).is_sidecar() || !s.sessions.is_empty() || s.launch.saved_list.is_some() || !super::super::boot::reached() {
        return false;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return false };
    let server_base = server.base.clone();
    #[cfg(not(target_arch = "wasm32"))]
    let decoded = take_prewarmed(&server_base).or_else(|| decode_saved_list(&server_base));
    #[cfg(target_arch = "wasm32")]
    let decoded = decode_saved_list(&server_base);
    let Some((raw_projects, sessions)) = decoded else {
        return false;
    };
    let projects = materialize_projects(raw_projects);
    rune::marks::mark("state.list");
    let saved_list = SavedList::from_sessions(&sessions);
    *s.projects = projects;
    s.sessions_listed(sessions);
    let saved = crate::tabs::load_projects(&server_base);
    s.init_used_projects(crate::projects::ProjectSeed::Cached(saved));
    s.sort_projects();
    s.launch.saved_list = Some(saved_list);
    true
}

/// Keeps what the app's own server lists now, for the next launch. Only a list the server gave:
/// a window still showing the saved one writes nothing.
pub(crate) fn save(s: &App) {
    let own = crate::servers::runtime::active(s);
    if !s.persists() || !own.is_sidecar() || s.launch.saved_list.is_some() || !matches!(s.launch.phase(own.as_str()), Some(super::super::Phase::Connected)) {
        return;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return };
    let tabs = s.tabs.iter().filter(|t| !t.is_draft()).map(|t| t.id.as_str());
    let sessions = encode_sessions(&s.sessions, tabs, SESSIONS, |x| s.recent_page.time(x));
    if sessions.is_empty() {
        return;
    }
    let (storage_key, server_id) = super::scope(&server.base, KEY);
    let value = encode_payload(&server_id, &s.projects, sessions);
    // Serialize off-UI (`storage::set_json_owned`); unchanged lists still write nothing, and
    // `json_writer` drains synchronously on shutdown flushes (`Quit`/`SessionEnd`/`UpdateRestart`).
    crate::storage::set_json_owned(GLOBAL, &storage_key, value);
}

/// Evicts the consumed `rune.launch.list` boot row from storage RAM once post-boot reads
/// complete, keeping its persisted SQLite/`localStorage` copy intact for the next launch.
pub(crate) fn evict(server_base: &str) {
    let (storage_key, _) = super::scope(server_base, KEY);
    crate::storage::with_storage(move |st| {
        let _ = st.evict_cold_state(GLOBAL, &storage_key);
    });
}

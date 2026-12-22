//! Per-peer [`SseStreamFilter`] synchronization.
//!
//! Keeps each server's SSE worker filter updated with the union of:
//! - shared loaded `transcripts` keys (tracked via `TranscriptEdits::keys_epoch`, invariant across
//!   streaming deltas),
//! - each member window's routed session, opening session, in-flight page fetches, and active
//!   `queue.starts` IDs for this server, and
//! - the bitwise OR of every member window's raw-data demand mask (`EventDataWants`, defaulting to
//!   `SseStreamFilter::ALL_WANTS` for newly joined windows until their first sync).
//!
//! Steady-state turns with unchanged stamps do only O(1) untracked version reads with zero locks
//! and zero heap allocations.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::client::SseStreamFilter;
use opencode_kit::model::Transcript;
use opencode_kit::servers::ServerKey;
use rune::Tracked;

use super::{At, Link, ServerPeer};
use crate::events::{PluginWantsStamp, TranscriptEdits};
use crate::{App, Route, Source};

/// Shared per-peer filter sync state guarded by `ServerPeer::filter_state`.
#[derive(Default)]
pub(super) struct PeerFilterState {
    shared_synced: bool,
    transcripts_stamp: (u64, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LocalWatchStamp {
    route_ver: u64,
    opening_ver: u64,
    starts_ver: u64,
    pages_cell: (u64, u64),
    pages_flight_sig: u64,
}

impl LocalWatchStamp {
    #[inline]
    fn capture(s: &App) -> Self {
        Self {
            route_ver: Tracked::version(&s.route),
            opening_ver: Tracked::version(&s.opening),
            starts_ver: Tracked::version(&s.queue.starts),
            pages_cell: (Tracked::id(&s.pages), Tracked::version(&s.pages)),
            pages_flight_sig: Tracked::untracked(&s.pages).in_flight_sig(),
        }
    }
}

/// Per-member window slice of a peer's [`SseStreamFilter`].
pub(super) struct MemberFilter {
    wants_mask: u8,
    local_stamp: Option<LocalWatchStamp>,
    watched: Vec<Box<str>>,
}

impl MemberFilter {
    pub(super) fn new() -> Self {
        Self {
            wants_mask: SseStreamFilter::ALL_WANTS,
            local_stamp: None,
            watched: Vec::new(),
        }
    }
}

#[derive(Default)]
struct ParkedWantsCache {
    entry: Cell<Option<(PluginWantsStamp, u64)>>,
}

static PARKED_WANTS_CACHE: opencode_kernel::Slot<ParkedWantsCache> = opencode_kernel::Slot::new();

impl Link {
    fn peer_and_token(&self) -> Option<(Rc<ServerPeer>, u64)> {
        self.peer.as_ref().map(|p| (Rc::clone(p), self.token))
    }
}

#[inline]
fn transcripts_stamp(
    transcripts: &Tracked<HashMap<String, Transcript>>,
    edits: &TranscriptEdits,
) -> (u64, u64) {
    let id = Tracked::id(transcripts);
    let ver = Tracked::version(transcripts);
    (id, edits.keys_epoch(id, ver))
}

fn collect_local_watched(s: &App) -> Vec<Box<str>> {
    let active_srv = crate::servers::runtime::active(s);
    let mut out: Vec<Box<str>> = Vec::new();
    let mut push = |id: &str| {
        if !id.is_empty() && !out.iter().any(|existing| &**existing == id) {
            out.push(Box::from(id));
        }
    };
    if let Route::Session { server, id } = Tracked::untracked(&s.route)
        && crate::servers::runtime::same_peer_key(server, active_srv)
    {
        push(id);
    }
    if let Some(opening) = Tracked::untracked(&s.opening) {
        push(&opening.id);
    }
    Tracked::untracked(&s.pages).visit_in_flight_ids(&mut push);
    Tracked::untracked(&s.queue.starts).visit_active_ids_for(
        active_srv,
        crate::servers::runtime::same_peer_key,
        &mut push,
    );
    out.sort_unstable();
    out
}

#[cfg(target_arch = "wasm32")]
fn server_id_str(key: &ServerKey) -> &str {
    if key.is_sidecar() { opencode_kit::servers::ServerScope::LOCAL } else { key.as_str() }
}

/// Mirrors `plugin_host::wants_event_for_server` (plus `psbc_web::listens_loading`) on `wasm32`
/// so parked server streams retain raw JSON payloads for loading, dormant, and running listeners.
#[cfg(target_arch = "wasm32")]
fn wants_event_for_server_web(app: &App, server: &ServerKey, ty: &str) -> bool {
    if crate::plugin_host::runtime::psbc_web::listens_loading(app, ty)
        || crate::plugin_host::dormant::listens(app, ty)
    {
        return true;
    }
    let plugins = Tracked::untracked(&app.plugins);
    let has_prefix = plugins
        .running()
        .any(|(_, p)| p.half.events.borrow().iter().any(|(_, prefix, _, _)| ty.starts_with(prefix.as_str())));
    if !has_prefix {
        return false;
    }
    let desired = crate::servers::runtime::desired(app);
    let srv = server_id_str(server);
    let is_window_srv = srv == server_id_str(&desired);
    plugins.running().any(|(_, p)| {
        p.half.events.borrow().iter().any(|(_, prefix, filter, _)| {
            ty.starts_with(prefix.as_str())
                && match filter.as_deref() {
                    Some("*") => true,
                    Some(f) => f == srv,
                    None => is_window_srv,
                }
        })
    })
}

fn raw_stream_wants_for_server(app: &App, server: &ServerKey, source: &Source) -> u8 {
    if matches!(source, Source::Fixture) {
        return SseStreamFilter::ALL_WANTS;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let wants = |ty| crate::plugin_host::wants_event_for_server(app, server, ty);
    #[cfg(target_arch = "wasm32")]
    let wants = |ty| wants_event_for_server_web(app, server, ty);
    let mut mask = 0u8;
    if wants("session.tool.progress") {
        mask |= SseStreamFilter::TOOL_PROGRESS_META;
    }
    if [
        "session.tool.input.started",
        "session.tool.called",
        "session.tool.success",
        "session.tool.failed",
    ]
    .into_iter()
    .any(wants)
    {
        mask |= SseStreamFilter::TOOL_EVENT_DATA;
    }
    if [
        "session.text.started",
        "session.text.ended",
        "session.reasoning.started",
        "session.reasoning.ended",
    ]
    .into_iter()
    .any(wants)
    {
        mask |= SseStreamFilter::PART_LIFECYCLE_DATA;
    }
    mask
}

fn sync_parked_member_wants(peer: &ServerPeer, token: u64, mask: u8) -> bool {
    let Some(stream_filter) = peer.stream.hub.stream_filter() else {
        return true;
    };
    let Ok(mut members) = peer.members.try_borrow_mut() else {
        return false;
    };
    let mut dirty = false;
    if let Some(member) = members.iter_mut().find(|m| m.token == token)
        && member.filter.wants_mask != mask
    {
        member.filter.wants_mask = mask;
        dirty = true;
    }
    if dirty {
        let combined = members.iter().fold(0u8, |acc, m| acc | m.filter.wants_mask);
        stream_filter.set_wants_mask(combined);
    }
    true
}

pub(super) fn sync_parked_wants(s: &mut App) {
    let stamp = (
        PluginWantsStamp::capture(s),
        crate::servers::runtime::version(),
    );
    if s.kernel
        .slots
        .try_untracked(&PARKED_WANTS_CACHE)
        .and_then(|slot| slot.entry.get())
        == Some(stamp)
    {
        return;
    }
    let mut updates: Vec<(Rc<ServerPeer>, u64, u8)> = Vec::new();
    let app: &App = s;
    crate::servers::runtime::visit_parked_stores(app, |key, source, link| {
        if let Some((peer, token)) = link.peer_and_token() {
            let mask = raw_stream_wants_for_server(app, key, source);
            updates.push((peer, token, mask));
        }
    });
    let mut all_ok = true;
    for (peer, token, mask) in updates {
        all_ok &= sync_parked_member_wants(&peer, token, mask);
    }
    if all_ok {
        s.kernel
            .slots
            .get_or_default_untracked(&PARKED_WANTS_CACHE)
            .entry
            .set(Some(stamp));
    }
}

/// Conservatively enables all raw-data bits when a sibling window joins before its first sync.
pub(super) fn on_member_added(peer: &ServerPeer) {
    if let Some(stream_filter) = peer.stream.hub.stream_filter() {
        stream_filter.set_wants_mask(SseStreamFilter::ALL_WANTS);
    }
}

/// Immediately inserts `sid` into the checked-out server's watched set before launching a page
/// fetch or pending start, closing any mid-turn race before `peer::leave`.
pub(super) fn watch_session(s: &App, sid: &str) {
    if sid.is_empty() {
        return;
    }
    let link = Tracked::untracked(&s.store);
    if let Some(peer) = &link.peer
        && let Some(stream_filter) = peer.stream.hub.stream_filter()
    {
        stream_filter.watch_session(sid);
    }
}

/// Syncs `peer`'s SSE filter while `peer`'s `Vault` is checked out into `s` (called from
/// `peer::join` and `peer::leave`).
pub(super) fn sync_checked_out(s: &mut App, peer: &ServerPeer, token: u64) {
    let Some(stream_filter) = peer.stream.hub.stream_filter() else {
        sync_parked_wants(s);
        return;
    };
    let wants_mask = s.event_data_wants_cached().raw_stream_mask();
    let local_stamp = LocalWatchStamp::capture(s);
    let t_stamp = transcripts_stamp(&s.transcripts, &s.transcript_edits);
    let need_local = {
        let members = peer.members.borrow();
        members
            .iter()
            .find(|m| m.token == token)
            .is_some_and(|m| m.filter.local_stamp != Some(local_stamp))
    };
    let new_local = need_local.then(|| collect_local_watched(s));
    {
        let mut members = peer.members.borrow_mut();
        let mut state = peer.filter_state.borrow_mut();
        let mut wants_dirty = false;
        let mut watched_dirty = false;
        if let Some(member) = members.iter_mut().find(|m| m.token == token) {
            if member.filter.wants_mask != wants_mask {
                member.filter.wants_mask = wants_mask;
                wants_dirty = true;
            }
            if let Some(next) = new_local {
                member.filter.local_stamp = Some(local_stamp);
                if member.filter.watched != next {
                    member.filter.watched = next;
                    watched_dirty = true;
                }
            }
        }
        if wants_dirty {
            let combined = members.iter().fold(0u8, |acc, m| acc | m.filter.wants_mask);
            stream_filter.set_wants_mask(combined);
        }
        if !state.shared_synced || state.transcripts_stamp != t_stamp || watched_dirty {
            state.shared_synced = true;
            state.transcripts_stamp = t_stamp;
            let transcripts = Tracked::untracked(&s.transcripts);
            let shared_ids = transcripts.keys().map(String::as_str);
            let member_ids = members
                .iter()
                .flat_map(|m| m.filter.watched.iter().map(|id| &**id));
            stream_filter.replace_watched(shared_ids.chain(member_ids));
        }
    }
    sync_parked_wants(s);
}

/// Recomputes `peer`'s SSE filter after a member window leaves while at least one remains.
pub(super) fn sync_on_member_leave(peer: &ServerPeer) {
    let Some(stream_filter) = peer.stream.hub.stream_filter() else {
        return;
    };
    let members = peer.members.borrow();
    let combined = members.iter().fold(0u8, |acc, m| acc | m.filter.wants_mask);
    stream_filter.set_wants_mask(combined);
    let Ok(vault) = peer.vault.try_borrow() else {
        if let Ok(mut state) = peer.filter_state.try_borrow_mut() {
            state.shared_synced = false;
        }
        return;
    };
    if vault.at != At::Home {
        if let Ok(mut state) = peer.filter_state.try_borrow_mut() {
            state.shared_synced = false;
        }
        return;
    }
    let t_stamp = transcripts_stamp(&vault.data.transcripts, &vault.data.transcript_edits);
    let mut state = peer.filter_state.borrow_mut();
    state.shared_synced = true;
    state.transcripts_stamp = t_stamp;
    let transcripts = Tracked::untracked(&vault.data.transcripts);
    let shared_ids = transcripts.keys().map(String::as_str);
    let member_ids = members
        .iter()
        .flat_map(|m| m.filter.watched.iter().map(|id| &**id));
    stream_filter.replace_watched(shared_ids.chain(member_ids));
}

#[cfg(feature = "perf-monitor")]
pub(super) fn estimated_bytes(peer: &ServerPeer) -> usize {
    let mut total = peer
        .stream
        .hub
        .stream_filter()
        .map_or(0, |f| f.estimated_bytes());
    if let Ok(members) = peer.members.try_borrow() {
        for member in members.iter() {
            total = total
                .saturating_add(
                    member
                        .filter
                        .watched
                        .capacity()
                        .saturating_mul(size_of::<Box<str>>()),
                )
                .saturating_add(
                    member
                        .filter
                        .watched
                        .iter()
                        .fold(0usize, |acc, s| acc.saturating_add(s.len())),
                );
        }
    }
    total
}

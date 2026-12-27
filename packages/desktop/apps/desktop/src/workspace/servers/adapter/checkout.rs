//! Desktop checkout-swap, parked-readiness, tab-snapshot probe, and temporary-checkout (`with_server`)
//! helpers backing [`super`] (`ServerRuntimeHost` for [`App`]).

#![forbid(unsafe_code)]

use std::any::Any;
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::client::Server as ClientServer;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::servers::link::Link;
use rune::{Tracked, Tx};

use super::super::half::{Half, InboxRx};
use super::super::host::{ParkedSnapCells, Readiness, SessionTabProbe, SharedServerPeer};
use super::super::{runtime, snap};
use super::half_ext::{self, DesktopHalfFields};
use crate::tick::ParkedReadiness;
use crate::windows::peer::{self, ServerPeer};
use crate::{App, Route, Source};

#[inline]
fn to_readiness(r: ParkedReadiness) -> Readiness {
    match r {
        ParkedReadiness::Idle => Readiness::Idle,
        ParkedReadiness::ReadyNow => Readiness::ReadyNow,
        ParkedReadiness::DueAt(due) => Readiness::DueAt(due),
    }
}

impl SharedServerPeer for ServerPeer {
    fn visit_user_message_ids(&self, mut visit: &mut dyn FnMut(&str)) {
        ServerPeer::visit_user_message_ids(self, &mut visit);
    }
}

fn downcast_peer(peer: Rc<dyn SharedServerPeer>) -> Rc<ServerPeer> {
    let any: Rc<dyn Any> = peer;
    let Ok(peer) = any.downcast::<ServerPeer>() else {
        unreachable!("SharedServerPeer was not a desktop ServerPeer");
    };
    peer
}

pub(crate) fn runtime_peer(key: &ServerKey) -> Option<Rc<ServerPeer>> {
    runtime::peer_host(key).map(downcast_peer)
}

pub(crate) fn runtime_keep_peer(key: &ServerKey, peer: &Rc<ServerPeer>) {
    runtime::keep_peer_host(key, Rc::<ServerPeer>::clone(peer));
}

pub(crate) fn runtime_drop_peer(peer: &Rc<ServerPeer>) {
    let erased: Rc<dyn SharedServerPeer> = Rc::<ServerPeer>::clone(peer);
    runtime::drop_peer_host(&erased);
}

/// Trades places between `half` and `s`'s active per-server fields using `std::mem::swap` so
/// temporary checkouts preserve `(Tracked::id, Tracked::version)` with zero version bumps.
pub(super) fn swap_half_fields(s: &mut App, half: &mut Half) {
    let data = half_ext::desktop_mut(half.data.as_mut());
    std::mem::swap(&mut data.source, &mut s.source);
    std::mem::swap(&mut data.media, &mut s.composer_ext.attach.store);
    if Tracked::untracked(&s.composer_ext.attach.store)
        .waker
        .is_none()
        && let Some(wake) = Tracked::untracked(&s.waker).as_ref()
    {
        s.composer_ext.attach.store.set_waker(wake.clone());
    }
    std::mem::swap(&mut half.inbox, &mut s.inbox);
    std::mem::swap(&mut data.pages, &mut s.pages);
    std::mem::swap(&mut data.opening, &mut s.opening);
    std::mem::swap(&mut data.store, &mut s.store);
    s.jobs.swap_server(&mut data.jobs);
    std::mem::swap(&mut half.request_reads, &mut s.request_reads);
    std::mem::swap(&mut half.used, &mut s.project_state.used);
    std::mem::swap(&mut half.closed, &mut s.project_state.closed);
    std::mem::swap(&mut half.branches, &mut s.sidebar_inbox.branches);
    std::mem::swap(&mut half.pickers, &mut s.composer_ext.pickers.catalog);
    s.kernel
        .slots
        .swap_tracked(&crate::new_worktree::NEW_WORKTREE, &mut data.new_worktree);
}

pub(super) fn build_new_half(
    s: &mut App,
    key: &ServerKey,
    server: ClientServer,
    allow_send: bool,
    is_listed: bool,
    adopted: Option<Rc<dyn SharedServerPeer>>,
) -> Half {
    let phase = if is_listed {
        crate::launch::Phase::Waiting {
            beta_tabs: false,
            fallback_fixture: false,
        }
    } else {
        crate::launch::Phase::Unlisted
    };
    s.launch.set_phase(key.as_str(), phase);
    crate::tick::ensure_wrapped_inbox_wake(s);
    let wake = s.launch.inbox_wake.clone().or_else(|| (*s.waker).clone());
    let store = Tracked::new(Box::new(
        adopted
            .map(|p| peer::member(downcast_peer(p), wake))
            .unwrap_or_default(),
    ));
    let data = Box::new(DesktopHalfFields {
        source: Tracked::new(Source::Live {
            server,
            requests: None,
            writes: None,
            allow_send,
        }),
        media: Tracked::default(),
        pages: Tracked::default(),
        opening: Tracked::default(),
        store,
        jobs: Default::default(),
        new_worktree: Tracked::default(),
    });
    Half {
        data,
        inbox: Tracked::default(),
        request_reads: Tracked::default(),
        used: Tracked::default(),
        closed: Tracked::default(),
        pickers: Tracked::default(),
        branches: Tracked::default(),
    }
}

// Use SipHash (`std::collections::HashMap`) so tab IDs stay hash-DoS-resistant; keep `<= 16`
// on a zero-allocation linear scan.
const TAB_INDEX_THRESHOLD: usize = 16;

pub(super) fn visit_session_tab_snaps(
    s: &App,
    key: &ServerKey,
    ids: &[String],
    synced: bool,
    visit: &mut dyn FnMut(usize, SessionTabProbe<'_>),
) {
    let marks_snap = App::marks_snapshot(s);
    let tabs = Tracked::untracked(&s.tabs);
    let tab_index = (ids.len() > TAB_INDEX_THRESHOLD).then(|| {
        let mut by_id = HashMap::with_capacity(tabs.len().min(ids.len()));
        for t in tabs {
            if t.server == *key {
                by_id.entry(t.id.as_str()).or_insert(t);
            }
        }
        by_id
    });
    for (idx, id) in ids.iter().enumerate() {
        let status = App::tab_status_with(s, id, &marks_snap);
        let dir = match &tab_index {
            Some(by_id) => by_id.get(id.as_str()).copied(),
            None => tabs.iter().find(|t| t.id == *id && t.server == *key),
        }
        .map_or("", |t| t.directory.as_str());
        let info = App::session(s, id);
        let project = info
            .and_then(|i| App::project_for_session(s, i))
            .or_else(|| App::project_at(s, dir));
        let root = App::root_of(s, id);
        let has_parent = root != id.as_str();
        let root_info = if has_parent {
            App::session_untracked(s, root)
        } else {
            info
        };
        let info_archived = info.is_some_and(SessionInfo::is_archived);
        let root_archived =
            !info_archived && has_parent && root_info.is_some_and(SessionInfo::is_archived);
        let marks = marks_snap.marks_for_root(root);
        visit(
            idx,
            SessionTabProbe {
                status,
                project,
                info_present: info.is_some(),
                info_idle: info.is_some_and(|i| i.idle.is_some()),
                info_archived,
                root,
                root_present: root_info.is_some(),
                root_archived,
                marks_attention: marks.attention,
                marks_busy: marks.busy,
                marks_unread: marks.unread,
                family_busy: synced && marks_snap.family_busy(id),
            },
        );
    }
}

/// Unified non-swapping O(1) tri-state readiness probe for a parked server half in window `s`,
/// covering every `.per_server` system, `Link`'s own peer stream, snapshot staleness, and all
/// pending deadlines (returning `ReadyNow`, earliest `DueAt`, or `Idle` with zero duplicate checks).
pub(super) fn parked_half_readiness(
    s: &App,
    half: &Half,
    key: &ServerKey,
    now: f64,
    now_ms: i64,
    now_inst: rune::time::Instant,
) -> Readiness {
    let data = half_ext::desktop(half.data.as_ref());
    let store = &**Tracked::untracked(&data.store);
    if peer::has_pending_events(store)
        || Tracked::untracked(&half.inbox)
            .as_ref()
            .is_some_and(InboxRx::has_pending)
        || Tracked::untracked(&data.opening).is_some()
        || crate::incoming::has_backlog(s, key)
    {
        return Readiness::ReadyNow;
    }
    let source = Tracked::untracked(&data.source);
    let server_base = match source {
        Source::Live { server, .. } => crate::send_failed::outbox_server_for(key, server),
        Source::Fixture => None,
    };
    let (server_data_r, waiting_for_link) =
        store.parked_server_data_readiness(server_base.as_deref(), now, now_ms, now_inst);
    let mut out = data
        .jobs
        .parked_readiness(now, now_inst)
        .merge(crate::launch::parked_readiness(s, key, now, now_inst))
        .merge(crate::session_viewed::parked_readiness(
            key, now_ms, now_inst,
        ))
        .merge(crate::queue::parked_readiness(s, key, now, now_inst))
        .merge(server_data_r)
        .merge(crate::inbox_model::parked_archived_readiness(
            s, key, source, now, now_inst,
        ));
    if out.is_ready() {
        return Readiness::ReadyNow;
    }
    out = out.merge(s.services.session_states.parked_readiness(
        key.as_str(),
        now,
        now_inst,
        |sid| store.has_session_untracked(sid),
    ));
    if out.is_ready() {
        return Readiness::ReadyNow;
    }
    let routed = match Tracked::untracked(&s.route) {
        Route::Session { server, id } if server == key => Some(id.as_str()),
        _ => None,
    };
    let link_down = crate::reconnect::link_of(s, key.as_str()) != Link::Online;
    let stall_suppressed = waiting_for_link || link_down;
    let cells = store.parked_vault_cells();
    let parked_fp = cells.map(|c| crate::session_pages::cold_pack::ParkedFingerprint {
        active_server_ver: s.checkout.version(),
        running_ver: c.running.1,
        sessions_ver: c.sessions_structural(s),
        transcripts_len: c.transcripts_len,
        unpack_seq: c.unpack_seq,
        turn_or_tool_settled_seq: c.turn_or_tool_settled_seq,
    });
    out = out.merge(Tracked::untracked(&data.pages).parked_readiness(
        parked_fp,
        routed,
        stall_suppressed,
        now_inst,
    ));
    if out.is_ready() {
        return Readiness::ReadyNow;
    }
    if let Some(cells) = cells {
        let snap_cells = ParkedSnapCells {
            sessions: cells.sessions,
            projects: cells.projects,
            running: cells.running,
            requests: cells.requests,
            pending: cells.pending,
            inboxes: cells.inboxes,
            synced: cells.synced,
        };
        if snap::is_parked_stale(s, key, &snap_cells) {
            return Readiness::ReadyNow;
        }
        let source_cell = snap::cell(&data.source);
        let rr_cell = snap::cell(&half.request_reads);
        out = out.merge(crate::session_status::parked_readiness(
            s,
            key,
            source,
            Tracked::untracked(&half.request_reads),
            &cells,
            source_cell,
            rr_cell,
            now,
            now_inst,
        ));
    }
    to_readiness(out)
}

pub(super) fn run_per_server_systems(s: &mut App, tx: &mut Tx) -> bool {
    let scheduler = s.kernel.scheduler.clone();
    // `servers.background` already runs under the `POLL_BG_SERVERS` umbrella span in `tick::poll`.
    match crate::shell::perf::active_span_handle(s) {
        Some(spans) => {
            scheduler.run_per_server_timed(s, *s.clock, tx, &mut |_, name, s, now, tx, run| {
                let t0 = rune::time::now();
                let r = run(s, now, tx);
                spans.record_system_sample(name, t0.elapsed());
                r
            })
        }
        None => scheduler.run_per_server(s, *s.clock, tx),
    }
}

#[cfg(feature = "perf-monitor")]
impl super::super::half::Checkout {
    /// Approximate heap bytes owned by `CheckoutState::snaps` without touching `Tracked` cells,
    /// deduplicating shared `Project` handles via `seen_bytes`.
    pub(crate) fn snaps_estimated_bytes(
        &self,
        seen_bytes: &mut std::collections::HashSet<usize>,
    ) -> usize {
        use opencode_kit::model::Project;
        use rustc_hash::FxHashMap;

        use super::super::snap::Snap;

        let snaps = &self.state_untracked().snaps;
        let mut total = snaps
            .capacity()
            .saturating_mul(size_of::<ServerKey>() + size_of::<FxHashMap<String, Snap>>() + 1);
        for by_id in snaps.values() {
            total = total.saturating_add(
                by_id
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Snap>() + 1),
            );
            for (id, snap) in by_id {
                total = total.saturating_add(id.capacity());
                if let Some(root) = &snap.missing_root {
                    total = total.saturating_add(root.len());
                }
                if let Some(proj) = &snap.project
                    && seen_bytes.insert(std::sync::Arc::as_ptr(proj).addr())
                {
                    total = total
                        .saturating_add(size_of::<Project>())
                        .saturating_add(crate::inbox_model::project_heap_bytes(proj, seen_bytes));
                }
            }
        }
        total
    }
}

/// Restores the window's prior server checkout when `with_server_dyn` exits or unwinds.
struct RestoreCheckout<'a> {
    s: &'a mut App,
    back: ServerKey,
    run_snap: bool,
}

impl Drop for RestoreCheckout<'_> {
    fn drop(&mut self) {
        runtime::end_temp_checkout(self.s, &self.back, self.run_snap);
    }
}

/// Runs `f` checked out on `key`, then checks the window's own server out again. None when the
/// window has no half of `key`.
#[inline]
pub fn with_server<R>(s: &mut App, key: &ServerKey, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    with_server_inner(s, key, true, f)
}

/// Like [`with_server`], skipping `snap::snap` on exit for read-only lookups and eviction sweeps
/// that never mutate tab/inbox snapshot inputs.
#[inline]
pub(crate) fn with_server_no_snap<R>(
    s: &mut App,
    key: &ServerKey,
    f: impl FnOnce(&mut App) -> R,
) -> Option<R> {
    with_server_inner(s, key, false, f)
}

/// Like [`with_server_no_snap`], resolving `wasm32` peer aliases first so callers can target
/// either the active server or a parked server checkout uniformly.
#[inline]
pub(crate) fn with_resolved_server_no_snap<R>(
    s: &mut App,
    key: &ServerKey,
    f: impl FnOnce(&mut App) -> R,
) -> Option<R> {
    if runtime::same_peer_key(key, runtime::active(s)) {
        return Some(f(s));
    }
    let resolved = s.checkout.resolve_server(key);
    let target = resolved.as_ref().unwrap_or(key);
    with_server_no_snap(s, target, f)
}

impl App {
    /// Whether the currently checked-out server matches the window's active route (false during a
    /// temporary parked-server checkout or while switching servers).
    pub(crate) fn is_checked_out_server_routed(&self) -> bool {
        let current = runtime::active(self);
        match rune::Tracked::untracked(&self.route) {
            crate::Route::Session { server, .. } => runtime::same_peer_key(server, current),
            crate::Route::Draft(id) => match rune::Tracked::untracked(&self.tabs).iter().find(|t| t.id == *id) {
                Some(tab) => runtime::same_peer_key(&tab.server, current),
                None => runtime::same_peer_key(&crate::projects::home::server(self), current),
            },
            crate::Route::Home | crate::Route::Automations => runtime::same_peer_key(&runtime::desired(self), current),
        }
    }
}

#[inline]
pub(super) fn with_server_inner<R>(
    s: &mut App,
    key: &ServerKey,
    run_snap: bool,
    f: impl FnOnce(&mut App) -> R,
) -> Option<R> {
    let mut f = Some(f);
    let mut out = None;
    with_server_dyn(s, key, run_snap, &mut |app| {
        if let Some(cb) = f.take() {
            out = Some(cb(app));
        }
    });
    out
}

#[inline(never)]
fn with_server_dyn(s: &mut App, key: &ServerKey, run_snap: bool, f: &mut dyn FnMut(&mut App)) {
    if *key == s.checkout.slot.active {
        f(s);
        if run_snap {
            let _ = snap::prune_closed_snaps(s);
        }
        return;
    }
    if !s.checkout.slot.parked.iter().any(|(k, ..)| k == key) {
        if run_snap {
            let _ = snap::prune_closed_snaps(s);
        }
        return;
    }
    let back = runtime::begin_temp_checkout(s, key);
    let guard = RestoreCheckout { s, back, run_snap };
    f(guard.s);
    drop(guard);
}

/// Weak handles to every `Pages` prefetch cache in this window (active and parked servers).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn all_cache_refs(s: &App) -> Vec<crate::session_pages::CacheRef> {
    let _ = &*s.checkout.state;
    s.pages
        .cache_ref()
        .into_iter()
        .chain(s.checkout.slot.parked.iter().filter_map(|(_, _, h)| {
            Tracked::untracked(&half_ext::desktop(h.data.as_ref()).pages).cache_ref()
        }))
        .collect()
}

/// True when `refs` already matches the exact set of `Pages` pools in this window (avoids
/// reallocating `Open::pages` on every turn).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn same_cache_refs(s: &App, refs: &[crate::session_pages::CacheRef]) -> bool {
    let _ = &*s.checkout.state;
    let mut pools = std::iter::once(&*s.pages)
        .chain(
            s.checkout
                .slot
                .parked
                .iter()
                .map(|(_, _, h)| Tracked::untracked(&half_ext::desktop(h.data.as_ref()).pages)),
        )
        .filter(|p| p.has_pool());
    refs.iter()
        .all(|r| pools.next().is_some_and(|p| p.same_pool(r)))
        && pools.next().is_none()
}

/// Returns the live [`ClientServer`] handle for `key` if checked out or parked and not signed out.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn live_server_for_key(s: &App, key: &ServerKey) -> Option<ClientServer> {
    if runtime::signed_out(key) {
        return None;
    }
    let _ = &*s.checkout.state;
    let source = if *key == s.checkout.slot.active {
        &*s.source
    } else {
        &*half_ext::desktop(
            s.checkout
                .slot
                .parked
                .iter()
                .find(|(k, ..)| k == key)?
                .2
                .data
                .as_ref(),
        )
        .source
    };
    match source {
        Source::Live { server, .. } => Some(server.clone()),
        Source::Fixture => None,
    }
}

/// Visits every parked server half's `(key, source, peer::Link)` without swapping checkouts or
/// registering tracked reads.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn visit_parked_stores(
    s: &App,
    mut visit: impl FnMut(&ServerKey, &Source, &peer::Link),
) {
    for (key, _, half) in &s.checkout.slot.parked {
        let desktop = half_ext::desktop(half.data.as_ref());
        visit(key, Tracked::untracked(&desktop.source), &**Tracked::untracked(&desktop.store));
    }
}

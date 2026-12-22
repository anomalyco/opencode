//! Desktop capture stash, global active/rest byte caps, and off-UI disposal across
//! `experimental.browser` v4 sessions (Phase 3b).

use std::collections::{BTreeMap, VecDeque};

use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rustc_hash::FxHashMap;

use super::{CapturedFile, SessionAttachment};
use super::super::super::host::{BrowserPane, BrowserRpcHost};

/// Maximum combined desktop-owned capture bytes across all sessions (live + preserved) while
/// active before oldest idle-session captures are evicted (16 MiB). Active-family and busy
/// sessions are never evicted.
pub(in super::super) const MAX_GLOBAL_IDLE_CAPTURE_BYTES: usize = 16 * 1024 * 1024;

/// Tighter combined desktop-owned capture ceiling enforced on `Maintenance` and `FullRest`
/// sweeps across all non-protected live and preserved captures (4 MiB).
pub(in super::super) const MAX_REST_IDLE_CAPTURE_BYTES: usize = 4 * 1024 * 1024;

/// Best-effort combined retained `TabDiagnostics` ceiling across all live sessions while active
/// before oldest non-protected tab diagnostics are trimmed (8 MiB). Active-family, busy, and
/// sessions with in-flight `active_commands` or `fetch_aborts` are never trimmed under this
/// ceiling.
pub(in super::super) const MAX_ACTIVE_DIAGNOSTICS_BYTES: usize = 8 * 1024 * 1024;

/// Tighter best-effort combined retained `TabDiagnostics` ceiling enforced on `Maintenance` and
/// `FullRest` sweeps across all live sessions (2 MiB). Non-protected tabs are trimmed oldest-first
/// before idle protected tabs are trimmed down to the ceiling, preserving the focused tab last;
/// sessions with in-flight `active_commands` or `fetch_aborts` are skipped.
pub(in super::super) const MAX_REST_DIAGNOSTICS_BYTES: usize = 2 * 1024 * 1024;

/// Maximum number of cold offscreen sessions whose captures are stashed across idle pruning.
const MAX_PRESERVED_CAPTURE_SESSIONS: usize = 64;

/// Cold stash of desktop-owned captures preserved when an idle offscreen attachment is pruned,
/// restored into [`SessionAttachment`] on lazy re-attach so `files.list` / `files.get` /
/// `heap.*` / `trace.analyze` keep working without pinning a `browser-rpc-attach` OS thread.
pub(in super::super) struct PreservedSessionCaptures {
    /// `Server::endpoint_key()` `(base, auth_hash)` that owned these captures, preventing
    /// restore across changed server URLs or credentials on the same `ServerKey`.
    pub endpoint_key: (String, u64),
    pub captures: FxHashMap<u64, Vec<CapturedFile>>,
    pub capture_lru: VecDeque<(u64, String)>,
    pub last_activity: Instant,
}

#[inline]
pub(in super::super) fn offload_files(files: Vec<CapturedFile>) {
    if !files.is_empty() {
        opencode_ui::drop_off_ui(files);
    }
}

#[inline]
pub(in super::super) fn offload_map(map: FxHashMap<u64, Vec<CapturedFile>>) {
    if !map.is_empty() {
        opencode_ui::drop_off_ui(map);
    }
}

#[inline]
pub(in super::super) fn offload_preserved(entry: PreservedSessionCaptures) {
    offload_map(entry.captures);
}

#[inline]
pub(in super::super) fn offload_all_preserved(
    map: BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
) {
    if !map.is_empty() {
        opencode_ui::drop_off_ui(map);
    }
}

/// Retained payload heap capacity stored in `captures` (aligned with `captures_estimated_bytes`
/// and `MAX_GLOBAL_IDLE_CAPTURE_BYTES` eviction accounting).
pub(in super::super) fn payload_bytes(captures: &FxHashMap<u64, Vec<CapturedFile>>) -> usize {
    captures
        .values()
        .flat_map(|list| list.iter())
        .fold(0usize, |acc, c| acc.saturating_add(c.bytes.capacity()))
}

/// Estimated total heap bytes retained by `captures` for `BrowserRpcState::estimated_bytes()`.
#[cfg(feature = "perf-monitor")]
pub(in super::super) fn captures_estimated_bytes(
    captures: &FxHashMap<u64, Vec<CapturedFile>>,
) -> usize {
    let mut total = 0usize;
    for list in captures.values() {
        for c in list {
            total = total
                .saturating_add(std::mem::size_of_val(c))
                .saturating_add(c.id.capacity())
                .saturating_add(c.name.capacity())
                .saturating_add(c.mime.capacity())
                .saturating_add(c.bytes.capacity())
                .saturating_add(c.resources.capacity().saturating_mul(std::mem::size_of::<String>()))
                .saturating_add(c.resources.iter().fold(0usize, |a, r| a.saturating_add(r.capacity())));
        }
    }
    total
}

/// Whether `host_id` is still an open, non-private tab owned by `sid` (hibernated tabs keep
/// their desktop captures intact so `files.get` / `trace.analyze` still work until tab close or
/// budget eviction).
#[inline]
fn tab_retains_preserved_capture(
    browser: &BrowserPane,
    sids: &[u64],
    host_id: u64,
) -> bool {
    sids.contains(&host_id)
        && browser
            .host
            .tab(host_id)
            .is_some_and(|t| !matches!(t.context, browser_pane::ContextKind::Private))
}

/// Stashes open, non-private tab captures from `att` into `preserved` when `att` is pruned
/// without a server-handle replacement, offloading any stale/closed captures via
/// `opencode_ui::drop_off_ui`.
pub(in super::super) fn stash_preserved(
    preserved: &mut BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
    browser: &BrowserPane,
    key: (ServerKey, String),
    att: &mut SessionAttachment,
) {
    let raw_captures = std::mem::take(&mut att.captures);
    let raw_lru = std::mem::take(&mut att.capture_lru);
    if raw_captures.is_empty() {
        if let Some(old) = preserved.remove(&key) {
            offload_preserved(old);
        }
        return;
    }
    let Some(sids) = browser.session_tabs.get(&key) else {
        offload_map(raw_captures);
        if let Some(old) = preserved.remove(&key) {
            offload_preserved(old);
        }
        return;
    };
    let mut kept: FxHashMap<u64, Vec<CapturedFile>> = FxHashMap::default();
    let mut dropped: Vec<CapturedFile> = Vec::new();
    for (hid, list) in raw_captures {
        if !list.is_empty() && tab_retains_preserved_capture(browser, sids, hid) {
            kept.insert(hid, list);
        } else {
            dropped.extend(list);
        }
    }
    if kept.is_empty() {
        offload_files(dropped);
        if let Some(old) = preserved.remove(&key) {
            offload_preserved(old);
        }
        return;
    }
    let mut lru: VecDeque<(u64, String)> = raw_lru
        .into_iter()
        .filter(|(hid, _)| kept.contains_key(hid))
        .collect();
    if lru.capacity() > lru.len().saturating_mul(2).saturating_add(16) {
        lru.shrink_to_fit();
    }
    if let Some(prev) = preserved.insert(
        key,
        PreservedSessionCaptures {
            endpoint_key: att.server.endpoint_key(),
            captures: kept,
            capture_lru: lru,
            last_activity: att.last_activity,
        },
    ) {
        offload_preserved(prev);
    }
    while preserved.len() > MAX_PRESERVED_CAPTURE_SESSIONS {
        let oldest = preserved
            .iter()
            .min_by_key(|(_, e)| e.last_activity)
            .map(|(k, _)| k.clone());
        let Some(k) = oldest else { break };
        if let Some(evicted) = preserved.remove(&k) {
            offload_preserved(evicted);
        }
    }
    // Enforce the global active capture ceiling across the cold stash itself so repeated
    // disposals never accumulate unbounded preserved bytes.
    let mut stash_bytes: usize = preserved
        .values()
        .fold(0usize, |acc, e| acc.saturating_add(payload_bytes(&e.captures)));
    while stash_bytes > MAX_GLOBAL_IDLE_CAPTURE_BYTES {
        let oldest = preserved
            .iter()
            .min_by_key(|(_, e)| e.last_activity)
            .map(|(k, _)| k.clone());
        let Some(k) = oldest else { break };
        let Some(entry) = preserved.get_mut(&k) else { break };
        let Some(file) = evict_oldest_from_map(&mut entry.captures, &mut entry.capture_lru, None) else {
            if let Some(empty) = preserved.remove(&k) {
                offload_preserved(empty);
            }
            continue;
        };
        stash_bytes = stash_bytes.saturating_sub(file.bytes.capacity());
        dropped.push(file);
        if entry.captures.is_empty() {
            preserved.remove(&k);
        }
    }
    offload_files(dropped);
}

/// True if any stashed capture entry references a closed or now-private browser tab.
pub(in super::super) fn has_stale_preserved(
    preserved: &BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
    browser: &BrowserPane,
) -> bool {
    preserved.iter().any(|(key, entry)| {
        browser.session_tabs.get(key).is_none_or(|sids| {
            entry
                .captures
                .keys()
                .any(|&hid| !tab_retains_preserved_capture(browser, sids, hid))
        })
    })
}

/// Drops stashed captures whose owning browser tabs closed or turned private,
/// offloading their `Vec<u8>` buffers via `opencode_ui::drop_off_ui`.
pub(in super::super) fn prune_preserved(
    preserved: &mut BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
    browser: &BrowserPane,
) {
    let mut dropped: Vec<CapturedFile> = Vec::new();
    preserved.retain(|key, entry| {
        let Some(sids) = browser.session_tabs.get(key) else {
            for (_, list) in entry.captures.drain() {
                dropped.extend(list);
            }
            return false;
        };
        entry.captures.retain(|&hid, list| {
            if tab_retains_preserved_capture(browser, sids, hid) {
                true
            } else {
                dropped.extend(std::mem::take(list));
                false
            }
        });
        entry.capture_lru.retain(|(hid, _)| entry.captures.contains_key(hid));
        !entry.captures.is_empty()
    });
    offload_files(dropped);
}

/// Drops and offloads every stashed capture entry belonging to `server_key` (used when a server
/// handle's URL or credentials change or the server is removed/signed out).
pub(in super::super) fn drop_server_from_preserved(
    preserved: &mut BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
    server_key: &ServerKey,
) {
    let keys: Vec<(ServerKey, String)> = preserved
        .keys()
        .filter(|(k, _)| k == server_key)
        .cloned()
        .collect();
    let mut dropped: Vec<CapturedFile> = Vec::new();
    for key in keys {
        if let Some(entry) = preserved.remove(&key) {
            for (_, list) in entry.captures {
                dropped.extend(list);
            }
        }
    }
    offload_files(dropped);
}

/// Drops every stashed capture belonging to closed tab `host_id` and offloads its `Vec<u8>`
/// buffers via `opencode_ui::drop_off_ui`.
pub(in super::super) fn drop_tab_from_preserved(
    preserved: &mut BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
    host_id: u64,
) -> bool {
    let mut dropped: Vec<CapturedFile> = Vec::new();
    preserved.retain(|_, entry| {
        if let Some(list) = entry.captures.remove(&host_id) {
            dropped.extend(list);
            entry.capture_lru.retain(|(hid, _)| *hid != host_id);
        }
        !entry.captures.is_empty()
    });
    let removed = !dropped.is_empty();
    offload_files(dropped);
    removed
}

/// Whether `att` holds at least one capture and has no active commands or recordings blocking
/// idle capture eviction (shared by [`prune_captures_to_budget`] and `stamp::step4_quiet`).
pub(in super::super) fn is_idle_evictable(att: &SessionAttachment) -> bool {
    att.active_commands.is_empty()
        && att.trace_recording.is_none()
        && att.cpu_started.is_empty()
        && att.heap_chunks.is_empty()
        && att.captures.values().any(|v| !v.is_empty())
}

/// Whether `att` retains non-empty diagnostics and has no in-flight `active_commands` or pending
/// `fetch_aborts` blocking eviction (shared by `prune_diagnostics_to_budget`,
/// [`trim_cold_captures`], and `stamp::step4_quiet`).
pub(in super::super) fn is_diagnostics_evictable(att: &SessionAttachment) -> bool {
    att.active_commands.is_empty()
        && att.fetch_aborts.is_empty()
        && att.diagnostics.values().any(|d| d.estimated_bytes() > 0)
}

/// Enforces [`MAX_GLOBAL_IDLE_CAPTURE_BYTES`] across all live and preserved sessions and
/// [`MAX_ACTIVE_DIAGNOSTICS_BYTES`] across non-protected live tab diagnostics.
pub(in super::super) fn prune_idle_captures(
    sessions: &mut BTreeMap<(ServerKey, String), SessionAttachment>,
    preserved: &mut BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
    mut is_protected: impl FnMut(&ServerKey, &str) -> bool,
) -> bool {
    let pruned_captures = prune_captures_to_budget(
        sessions,
        preserved,
        MAX_GLOBAL_IDLE_CAPTURE_BYTES,
        &mut is_protected,
    );
    let pruned_diagnostics = prune_diagnostics_to_budget(
        sessions,
        MAX_ACTIVE_DIAGNOSTICS_BYTES,
        false,
        None,
        &[],
        is_protected,
    );
    pruned_captures || pruned_diagnostics
}

/// Enforces `budget` across all live (`sessions`) and cold (`preserved`) sessions by evicting the
/// oldest non-protected captures (cold stashed entries first, then idle live attachments, sorted
/// by oldest `last_activity`) and offloading dropped `Vec<u8>` buffers via `opencode_ui::drop_off_ui`.
pub(in super::super) fn prune_captures_to_budget(
    sessions: &mut BTreeMap<(ServerKey, String), SessionAttachment>,
    preserved: &mut BTreeMap<(ServerKey, String), PreservedSessionCaptures>,
    budget: usize,
    mut is_protected: impl FnMut(&ServerKey, &str) -> bool,
) -> bool {
    let mut total = sessions
        .values()
        .fold(0usize, |acc, att| acc.saturating_add(payload_bytes(&att.captures)))
        .saturating_add(
            preserved
                .values()
                .fold(0usize, |acc, e| acc.saturating_add(payload_bytes(&e.captures))),
        );
    if total <= budget {
        return false;
    }

    let mut dropped: Vec<CapturedFile> = Vec::new();
    while total > budget {
        // Evict cold offscreen preserved captures first before touching live attached sessions.
        let cold_victim = preserved
            .iter()
            .filter(|((srv, sid), e)| !e.captures.is_empty() && !is_protected(srv, sid))
            .min_by_key(|(_, e)| e.last_activity)
            .map(|(k, _)| k.clone());
        if let Some(key) = cold_victim
            && let Some(entry) = preserved.get_mut(&key)
        {
            if let Some(file) = evict_oldest_from_map(&mut entry.captures, &mut entry.capture_lru, None) {
                total = total.saturating_sub(file.bytes.capacity());
                dropped.push(file);
                if entry.captures.is_empty() {
                    preserved.remove(&key);
                }
                continue;
            }
            preserved.remove(&key);
            continue;
        }

        let live_victim = sessions
            .iter()
            .filter(|((srv, sid), att)| is_idle_evictable(att) && !is_protected(srv, sid))
            .min_by_key(|(_, att)| att.last_activity)
            .map(|(k, _)| k.clone());
        let Some(key) = live_victim else { break };
        let Some(att) = sessions.get_mut(&key) else { break };
        let Some(file) = evict_oldest_capture_except(att, None) else { break };
        if att.captures.is_empty() {
            att.captures.shrink_to_fit();
            att.capture_lru.clear();
            att.capture_lru.shrink_to_fit();
        }
        total = total.saturating_sub(file.bytes.capacity());
        dropped.push(file);
    }

    let pruned = !dropped.is_empty();
    offload_files(dropped);
    pruned
}

fn is_protected_session(
    app: &dyn BrowserRpcHost,
    active_server: &ServerKey,
    active_root: Option<&str>,
    srv: &ServerKey,
    sid: &str,
) -> bool {
    if srv == active_server {
        active_root == Some(app.panel_root(sid))
            || app.session_busy(sid)
            || app.subtree_busy(sid)
    } else {
        super::super::reconcile::session_running_on(app, srv, sid)
    }
}

pub(in super::super) fn diagnostics_bytes(sessions: &BTreeMap<(ServerKey, String), SessionAttachment>) -> usize {
    sessions
        .values()
        .flat_map(|att| att.diagnostics.values())
        .fold(0usize, |acc, d| acc.saturating_add(d.estimated_bytes()))
}

struct DiagCandidate {
    protected: bool,
    focused: bool,
    visible: bool,
    last_activity: Instant,
    key: (ServerKey, String),
    tab_id: u64,
    bytes: usize,
}

/// Enforces `budget` across all live sessions' `TabDiagnostics` oldest-first: non-protected tabs
/// before protected tabs (when `trim_protected` is true), unfocused/hidden before visible/focused,
/// ordered by oldest `last_activity` with deterministic `(session_key, tab_id)` tie-breakers so
/// `FxHashMap` iteration order never governs eviction. Sessions with in-flight `active_commands`
/// or `fetch_aborts` are skipped so queued or running RPC reads never lose a hop mid-command.
fn prune_diagnostics_to_budget(
    sessions: &mut BTreeMap<(ServerKey, String), SessionAttachment>,
    budget: usize,
    trim_protected: bool,
    focused_tab: Option<u64>,
    visible_tabs: &[u64],
    mut is_protected: impl FnMut(&ServerKey, &str) -> bool,
) -> bool {
    let mut total = diagnostics_bytes(sessions);
    if total <= budget {
        return false;
    }

    let mut candidates: Vec<DiagCandidate> = Vec::new();
    for (key, att) in sessions.iter() {
        if !is_diagnostics_evictable(att) {
            continue;
        }
        let protected = is_protected(&key.0, key.1.as_str());
        if protected && !trim_protected {
            continue;
        }
        for (&tab_id, diag) in &att.diagnostics {
            let bytes = diag.estimated_bytes();
            if bytes == 0 {
                continue;
            }
            candidates.push(DiagCandidate {
                protected,
                focused: focused_tab == Some(tab_id),
                visible: visible_tabs.contains(&tab_id),
                last_activity: att.last_activity,
                key: key.clone(),
                tab_id,
                bytes,
            });
        }
    }
    if candidates.is_empty() {
        return false;
    }

    // `(key, tab_id)` is unique per entry, so unstable sort stays fully deterministic.
    candidates.sort_unstable_by(|a, b| {
        a.protected
            .cmp(&b.protected)
            .then_with(|| a.focused.cmp(&b.focused))
            .then_with(|| a.visible.cmp(&b.visible))
            .then_with(|| a.last_activity.cmp(&b.last_activity))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.tab_id.cmp(&b.tab_id))
    });

    let mut trimmed = false;
    for entry in candidates {
        if total <= budget {
            break;
        }
        let target = entry.bytes.saturating_sub(total - budget);
        let Some(att) = sessions.get_mut(&entry.key) else { continue };
        let Some(diag) = att.diagnostics.get_mut(&entry.tab_id) else { continue };
        let freed = diag.trim_to_bytes(target);
        if freed > 0 {
            total = total.saturating_sub(freed);
            trimmed = true;
        }
    }
    trimmed
}

/// Trims cold non-protected browser RPC captures (`att.captures` + `preserved_captures`) down to
/// [`MAX_REST_IDLE_CAPTURE_BYTES`] (`4 MiB`), trims retained live tab diagnostics down to
/// [`MAX_REST_DIAGNOSTICS_BYTES`] (`2 MiB`, preserving the focused tab last), prunes eligible idle
/// offscreen text-only RPC attachments via `idle_prune::prune_on_rest`, and releases
/// stale CPU frame buffers on already-dropped/frozen/hibernated tabs on `Maintenance` and
/// `FullRest` sweeps without dirtying `Tracked<BrowserPane>` or `BROWSER_RPC` when already within
/// budget.
pub fn trim_cold_captures(app: &mut dyn BrowserRpcHost) {
    let _ = app.browser_untracked().host.release_inactive_cpu_frames();
    let _ = crate::rpc::idle_prune::prune_on_rest(app);
    let active_server = app.active_server().clone();
    let active_root = app.active_session_id().map(|sid| app.panel_root(sid).to_owned());
    let (needs_capture_trim, needs_diag_trim) = {
        let app_ref: &dyn BrowserRpcHost = app;
        let st = app_ref.rpc_untracked();
        if st.sessions.is_empty() && st.preserved_captures.is_empty() {
            return;
        }
        let is_protected = |srv: &ServerKey, sid: &str| {
            is_protected_session(app_ref, &active_server, active_root.as_deref(), srv, sid)
        };
        let total_captures = st
            .sessions
            .values()
            .fold(0usize, |acc, att| acc.saturating_add(payload_bytes(&att.captures)))
            .saturating_add(
                st.preserved_captures
                    .values()
                    .fold(0usize, |acc, e| acc.saturating_add(payload_bytes(&e.captures))),
            );
        let needs_captures = total_captures > MAX_REST_IDLE_CAPTURE_BYTES
            && (st
                .preserved_captures
                .iter()
                .any(|((srv, sid), e)| !e.captures.is_empty() && !is_protected(srv, sid))
                || st
                    .sessions
                    .iter()
                    .any(|((srv, sid), att)| is_idle_evictable(att) && !is_protected(srv, sid)));
        let needs_diag = diagnostics_bytes(&st.sessions) > MAX_REST_DIAGNOSTICS_BYTES
            && st.sessions.values().any(is_diagnostics_evictable);
        (needs_captures, needs_diag)
    };
    if !needs_capture_trim && !needs_diag_trim {
        return;
    }

    let (mut sessions, mut preserved) = {
        let st = app.rpc_mut();
        (
            std::mem::take(&mut st.sessions),
            std::mem::take(&mut st.preserved_captures),
        )
    };
    {
        let app_ref: &dyn BrowserRpcHost = app;
        if needs_capture_trim {
            let _ = prune_captures_to_budget(
                &mut sessions,
                &mut preserved,
                MAX_REST_IDLE_CAPTURE_BYTES,
                |srv, sid| is_protected_session(app_ref, &active_server, active_root.as_deref(), srv, sid),
            );
        }
        if needs_diag_trim {
            let host = &app_ref.browser_untracked().host;
            let _ = prune_diagnostics_to_budget(
                &mut sessions,
                MAX_REST_DIAGNOSTICS_BYTES,
                true,
                host.focused_tab_id(),
                host.visible_tabs(),
                |srv, sid| is_protected_session(app_ref, &active_server, active_root.as_deref(), srv, sid),
            );
        }
    }
    let st = app.rpc_mut();
    st.sessions = sessions;
    st.preserved_captures = preserved;
}

/// Evicts the oldest capture tracked in `att.capture_lru` (falling back to the lowest tab id for
/// untracked entries), never evicting `except` (so `record_capture` never self-evicts its new file).
pub(super) fn evict_oldest_capture_except(
    att: &mut SessionAttachment,
    except: Option<(u64, &str)>,
) -> Option<CapturedFile> {
    evict_oldest_from_map(&mut att.captures, &mut att.capture_lru, except)
}

fn evict_oldest_from_map(
    captures: &mut FxHashMap<u64, Vec<CapturedFile>>,
    capture_lru: &mut VecDeque<(u64, String)>,
    except: Option<(u64, &str)>,
) -> Option<CapturedFile> {
    let is_kept = |tid: u64, cid: &str| except.is_some_and(|(kt, kid)| kt == tid && kid == cid);
    let mut idx = 0;
    while idx < capture_lru.len() {
        let (tid, cid) = &capture_lru[idx];
        if is_kept(*tid, cid) {
            idx += 1;
            continue;
        }
        let (tid, cid) = capture_lru.remove(idx)?;
        if let Some(list) = captures.get_mut(&tid)
            && let Some(pos) = list.iter().position(|c| c.id == cid)
        {
            let removed = list.remove(pos);
            if list.is_empty() {
                captures.remove(&tid);
            }
            return Some(removed);
        }
    }
    let fallback = captures
        .iter()
        .filter_map(|(&tid, list)| {
            list.iter()
                .position(|c| !is_kept(tid, &c.id))
                .map(|pos| (tid, pos))
        })
        .min_by_key(|&(tid, _)| tid);
    if let Some((tid, pos)) = fallback
        && let Some(list) = captures.get_mut(&tid)
    {
        let removed = list.remove(pos);
        if list.is_empty() {
            captures.remove(&tid);
        }
        return Some(removed);
    }
    None
}

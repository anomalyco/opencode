//! Evaluates resident sessions per server and evicts payloads whose idle grace has expired.

use std::collections::HashSet;
use std::collections::hash_map::Entry;

use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
    BUSY_RECHECK_SECS, CLICK_EVICT_DEFER_SECS, CLOCK_EPS, CoolKind, SessionKey, SweepPolicy,
    TabWarmth, WarmthInput, WarmthOutcome, step_warmth,
};
use crate::{App, Route, Source, windows};

fn warm_mru_tabs(
    s: &App,
    active_tab: Option<&SessionKey>,
    recent: &[SessionKey],
    budget: usize,
) -> FxHashSet<SessionKey> {
    if budget == 0 {
        return FxHashSet::default();
    }
    let tabs = Tracked::untracked(&s.tabs);
    recent
        .iter()
        .filter(|k| {
            active_tab != Some(*k)
                && tabs
                    .iter()
                    .any(|t| !t.is_draft() && t.server == k.0 && t.id == k.1)
        })
        .take(budget)
        .cloned()
        .collect()
}

fn active_opening_from(s: &App) -> Option<SessionKey> {
    match &Tracked::untracked(&s.opening).as_ref()?.from {
        Route::Session { server, id } => Some((server.clone(), id.clone())),
        Route::Draft(_) | Route::Home | Route::Automations => None,
    }
}

pub(super) fn scan_active_only(
    s: &mut App,
    active_tab: Option<&SessionKey>,
    recent: &[SessionKey],
    warmth: &mut FxHashMap<SessionKey, TabWarmth>,
    now: f64,
) -> Option<f64> {
    let policy = SweepPolicy::Timed { apply_evict: false };
    let warm_mru = warm_mru_tabs(s, active_tab, recent, policy.warm_budget());
    let active_key = crate::servers::runtime::active(s).clone();
    let other_unreported = windows::any_other_window_unreported(&Tracked::untracked(&s.window).id);
    let opening_from = active_opening_from(s);
    let r = eval_current_server(
        s,
        &active_key,
        opening_from.as_ref(),
        other_unreported,
        &warm_mru,
        warmth,
        now,
        policy,
    );
    let mut earliest = if r.evict.is_empty() {
        r.earliest_due
    } else {
        min_due(r.earliest_due, Some(now + CLICK_EVICT_DEFER_SECS))
    };
    for (_, w) in warmth.iter().filter(|((srv, _), _)| *srv != active_key) {
        let d = match *w {
            TabWarmth::Cooling { idle_since, kind } => {
                let due = idle_since + kind.grace_secs();
                Some(if now + CLOCK_EPS >= due {
                    now + CLICK_EVICT_DEFER_SECS
                } else {
                    due
                })
            }
            TabWarmth::Busy { recheck: true } => Some(now + BUSY_RECHECK_SECS),
            TabWarmth::Active | TabWarmth::Busy { recheck: false } => None,
            #[cfg(target_arch = "wasm32")]
            TabWarmth::WarmMru { .. } => None,
        };
        earliest = min_due(earliest, d);
    }
    earliest
}

pub(super) fn run_all_servers(
    s: &mut App,
    active_tab: Option<&SessionKey>,
    recent: &[SessionKey],
    warmth: &mut FxHashMap<SessionKey, TabWarmth>,
    now: f64,
    policy: SweepPolicy,
) -> Option<f64> {
    let apply_evict = policy.apply_evict();
    let keys = s.checkout.keys();
    let key_set: FxHashSet<&ServerKey> = keys.iter().collect();
    warmth.retain(|(srv, _), _| key_set.contains(srv));
    let warm_mru = warm_mru_tabs(s, active_tab, recent, policy.warm_budget());
    let other_unreported = windows::any_other_window_unreported(&Tracked::untracked(&s.window).id);
    // Capture before swapping halves: a cross-server tab open holds `opening.from` on the active half.
    let opening_from = active_opening_from(s);
    let (mut earliest, mut evicted, mut keep_review, mut warm, mut dirs) = (
        None,
        FxHashSet::default(),
        FxHashSet::default(),
        FxHashSet::default(),
        HashSet::new(),
    );
    let mut evicted_by_server: Vec<(ServerKey, Vec<String>)> = Vec::new();

    for key in &keys {
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            let r = eval_current_server(
                s,
                key,
                opening_from.as_ref(),
                other_unreported,
                &warm_mru,
                warmth,
                now,
                policy,
            );
            let due = if !apply_evict && !r.evict.is_empty() {
                min_due(r.earliest_due, Some(now + CLICK_EVICT_DEFER_SECS))
            } else {
                r.earliest_due
            };
            earliest = min_due(earliest, due);
            if apply_evict {
                if !r.evict.is_empty() {
                    evicted.extend(r.evict.iter().cloned());
                    evicted_by_server.push((key.clone(), r.evict));
                }
                keep_review.extend(r.keep_review_ids);
                warm.extend(r.warm_ids);
                dirs.extend(r.warm_dirs);
            }
        });
    }
    if !apply_evict || evicted.is_empty() {
        return earliest;
    }

    let drop_global: FxHashSet<String> = evicted
        .into_iter()
        .filter(|id| !warm.contains(id))
        .collect();
    if !drop_global.is_empty() {
        let open_tab_ids: FxHashSet<String> = Tracked::untracked(&s.tabs)
            .iter()
            .filter(|t| !t.is_draft())
            .map(|t| t.id.clone())
            .collect();
        // Preserve `SessionReview` lightweight UI state on still-open tabs and on evicted
        // subagents whose ancestor root tab is still open (matching `memory_reclaim`); only drop
        // sessions for closed trees (while still pruning cached diff blobs via `prune_cache`).
        let drop_non_tab: Vec<&String> = drop_global
            .iter()
            .filter(|id| !open_tab_ids.contains(*id) && !keep_review.contains(*id))
            .collect();
        let keep_refs: HashSet<&str> = warm.iter().map(String::as_str).collect();
        let touch_review = s
            .kernel
            .slots
            .try_untracked(&crate::review::REVIEW)
            .is_some_and(|r| {
                drop_non_tab.iter().any(|id| r.sessions.contains_key(*id))
                    || r.has_prunable_cache(&keep_refs, &dirs)
            });
        if touch_review {
            let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
            for id in &drop_non_tab {
                review.remove_session(*id);
            }
            review.prune_cache(&keep_refs, &dirs);
        }
        if Tracked::untracked(&s.turn_diffs).has_any(&|id| drop_global.contains(id)) {
            s.turn_diffs.retain(&|id| !drop_global.contains(id));
        }
        if s.kernel
            .slots
            .try_untracked(&crate::events::STREAM_GAPS)
            .is_some_and(|g| drop_global.iter().any(|id| g.0.contains_key(id)))
        {
            let gaps = &mut s.kernel.slots.get_mut(&crate::events::STREAM_GAPS).0;
            for id in &drop_global {
                gaps.remove(id);
            }
        }
        if Tracked::untracked(&s.launch)
            .cold_transcripts
            .keys()
            .any(|id| drop_global.contains(id))
        {
            s.launch
                .cold_transcripts
                .retain(|id, _| !drop_global.contains(id));
        }
        if s.kernel
            .slots
            .try_untracked(&crate::files::FILES)
            .is_some_and(|f| !f.sessions.is_empty())
        {
            for (srv_key, srv_evicted) in &evicted_by_server {
                let sids: Vec<&str> = srv_evicted
                    .iter()
                    .filter(|id| drop_global.contains(id.as_str()))
                    .map(String::as_str)
                    .collect();
                if sids.is_empty() {
                    continue;
                }
                let _ = crate::servers::runtime::with_server_no_snap(s, srv_key, |s| {
                    let is_live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
                    let targets: Vec<&str> = s
                        .kernel
                        .slots
                        .try_untracked(&crate::files::FILES)
                        .map(|f| {
                            sids.iter()
                                .copied()
                                .filter(|sid| f.has_hibernatable_payloads(sid, is_live))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !targets.is_empty() {
                        let _ = crate::files::hibernate_sessions(s, &targets);
                    }
                });
            }
        }
        for sid in &drop_global {
            Tracked::untracked(&s.timeline_fx.ends).recall.clear_contacts(sid);
        }
        if !other_unreported {
            let other_all_shown =
                windows::other_windows_all_shown(&Tracked::untracked(&s.window).id);
            let forget_tls: Vec<String> = drop_global
                .iter()
                .filter(|id| !other_all_shown.iter().any(|shown| shown == *id))
                .cloned()
                .collect();
            if !forget_tls.is_empty() {
                for sid in &forget_tls {
                    if Tracked::untracked(&s.timeline_fx.working).has_session_state(sid) {
                        s.timeline_fx.working.forget_session(sid);
                    }
                    if Tracked::untracked(&s.timeline_fx.expanded).has_session_scope(sid) {
                        s.timeline_fx.expanded.forget_session(sid);
                    }
                }
                session_view::forget_sessions(&forget_tls);
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::purge_free_pages_soft();
    earliest
}

struct ServerReport {
    earliest_due: Option<f64>,
    evict: Vec<String>,
    keep_review_ids: FxHashSet<String>,
    warm_ids: FxHashSet<String>,
    warm_dirs: HashSet<String>,
}

#[allow(clippy::too_many_arguments)]
fn eval_current_server(
    s: &mut App,
    server: &ServerKey,
    opening_from: Option<&SessionKey>,
    other_unreported: bool,
    warm_mru: &FxHashSet<SessionKey>,
    warmth: &mut FxHashMap<SessionKey, TabWarmth>,
    now: f64,
    policy: SweepPolicy,
) -> ServerReport {
    let apply_evict = policy.apply_evict();
    let immediate_idle = policy.immediate_idle();
    let resident: Vec<String> = Tracked::untracked(&s.transcripts).keys().cloned().collect();
    let resident_set: FxHashSet<&str> = resident.iter().map(String::as_str).collect();
    warmth.retain(|(srv, sid), _| srv != server || resident_set.contains(sid.as_str()));

    let reloadable = !other_unreported
        && matches!(*Tracked::untracked(&s.source), Source::Live { .. })
        && Tracked::untracked(&s.pages).has_pool()
        && !crate::reconnect::down(s);
    let (active_ids, busy_ids, aux_busy) =
        collect_protected(s, server, opening_from, &resident, policy);
    let open_tabs: FxHashSet<String> = Tracked::untracked(&s.tabs)
        .iter()
        .filter(|t| !t.is_draft() && t.server == *server)
        .map(|t| t.id.clone())
        .collect();
    #[cfg(target_arch = "wasm32")]
    let mru_here: FxHashSet<&str> = warm_mru
        .iter()
        .filter(|(srv, _)| srv == server)
        .map(|(_, id)| id.as_str())
        .collect();
    #[cfg(not(target_arch = "wasm32"))]
    let _ = warm_mru;

    let (mut earliest_due, mut evict, mut evict_subagents, mut keep_review_ids, mut warm_ids) = (
        None,
        Vec::new(),
        Vec::new(),
        FxHashSet::default(),
        FxHashSet::default(),
    );
    for sid in &resident {
        let key = (server.clone(), sid.clone());
        let is_tab = open_tabs.contains(sid);
        let is_subagent = !is_tab && s.session(sid).is_some_and(|info| info.parent.is_some());
        if !is_tab && !is_subagent {
            warmth.remove(&key);
            warm_ids.insert(sid.clone());
            continue;
        }
        // INVARIANT (Desktop open-tab residency): On native desktop, NEVER unload the
        // `Transcript`, `Pages` state, or `ContextWindows` of any open session tab (`is_tab`),
        // across BOTH the active checked-out server and all `ServerHalf::Parked` servers and
        // across every tab-group / section / pin navigation mode. Unloading an open tab forces
        // an `Opening` hold / Frame-0 blank flash and HTTP re-fetch when rapidly cycling open
        // tabs. `session::pages::cold_pack` compresses completed off-screen turns off-UI into zstd
        // cold chunks while retaining the hot tail (`BG_KEEP_TAIL = 24`), saved scroll anchors, and
        // unfinished work; closed tabs unload immediately via `memory_reclaim::on_tab_closed`, and
        // non-tab sessions via `ServerKeep`.
        // Only `wasm32` (grow-only linear memory + mobile Safari `ImmediateHidden` Jetsam
        // protection) may hibernate open background tabs.
        if is_tab && !policy.evicts_open_tabs() {
            warmth.insert(key, TabWarmth::Active);
            warm_ids.insert(sid.clone());
            continue;
        }
        if !reloadable {
            warm_ids.insert(sid.clone());
            warmth.insert(key, TabWarmth::Active);
            continue;
        }
        // Completed non-routed, non-open-tab subagents (including nested completed grandchildren)
        // do not inherit ancestor active/busy/MRU holds: `event_row::subagent` renders purely from
        // the parent's tool part and `SessionInfo`. Any active/opening/other-window-routed or
        // busy/running descendant chains upward into `active_ids`/`busy_ids` in `collect_protected`.
        #[cfg(not(target_arch = "wasm32"))]
        let input = {
            debug_assert!(is_subagent);
            if active_ids.contains(sid) {
                WarmthInput::Active
            } else if busy_ids.contains(sid) {
                WarmthInput::Busy {
                    recheck: aux_busy.contains(sid),
                }
            } else {
                WarmthInput::Idle(CoolKind::Subagent)
            }
        };
        #[cfg(target_arch = "wasm32")]
        let input = if is_subagent {
            if active_ids.contains(sid) {
                WarmthInput::Active
            } else if busy_ids.contains(sid) {
                WarmthInput::Busy {
                    recheck: aux_busy.contains(sid),
                }
            } else {
                WarmthInput::Idle(CoolKind::Subagent)
            }
        } else if s.ancestors(sid).any(|a| active_ids.contains(a)) {
            WarmthInput::Active
        } else if s.ancestors(sid).any(|a| busy_ids.contains(a)) {
            WarmthInput::Busy {
                recheck: s.ancestors(sid).any(|a| aux_busy.contains(a)),
            }
        } else if mru_here.contains(sid.as_str()) {
            WarmthInput::WarmMru
        } else {
            WarmthInput::Idle(CoolKind::BackgroundTab)
        };
        let entry = warmth.entry(key);
        let prev = match &entry {
            Entry::Occupied(e) => Some(*e.get()),
            Entry::Vacant(_) => None,
        };
        match step_warmth(prev, input, now, immediate_idle) {
            WarmthOutcome::Keep { state, due } => {
                match entry {
                    Entry::Occupied(mut e) => {
                        e.insert(state);
                    }
                    Entry::Vacant(v) => {
                        v.insert(state);
                    }
                }
                warm_ids.insert(sid.clone());
                earliest_due = min_due(earliest_due, due);
            }
            WarmthOutcome::Evict { idle_since, kind } => {
                evict.push(sid.clone());
                if apply_evict {
                    if is_subagent {
                        evict_subagents.push(sid.clone());
                        if s.ancestors(sid).any(|a| open_tabs.contains(a)) {
                            keep_review_ids.insert(sid.clone());
                        }
                    }
                    if let Entry::Occupied(e) = entry {
                        e.remove();
                    }
                } else {
                    let next = TabWarmth::Cooling { idle_since, kind };
                    match entry {
                        Entry::Occupied(mut e) => {
                            e.insert(next);
                        }
                        Entry::Vacant(v) => {
                            v.insert(next);
                        }
                    }
                }
            }
        }
    }
    if apply_evict {
        for sid in &evict_subagents {
            backfill_subagent_model(s, sid);
        }
        let mut dropped_transcripts = Vec::new();
        for sid in &evict {
            #[cfg(target_arch = "wasm32")]
            if immediate_idle {
                s.pages.forget_now(sid);
            } else {
                s.pages.forget(sid);
            }
            #[cfg(not(target_arch = "wasm32"))]
            s.pages.forget(sid);
            if let Some(t) = s.transcript_edits.remove(&mut s.transcripts, sid) {
                dropped_transcripts.push(t);
            }
            if Tracked::untracked(&s.context_windows).contains(server.as_str(), sid) {
                s.context_windows.forget(server.as_str(), sid);
            }
        }
        #[cfg(target_arch = "wasm32")]
        if immediate_idle {
            crate::shell::memory_reclaim::drop_transcripts_now(dropped_transcripts);
        } else {
            crate::shell::memory_reclaim::drop_transcripts_off_ui(dropped_transcripts);
        }
        #[cfg(not(target_arch = "wasm32"))]
        crate::shell::memory_reclaim::drop_transcripts_off_ui(dropped_transcripts);
        if !evict.is_empty() && !immediate_idle {
            trim_media_after_evict(s, &active_ids);
        }
    }
    warm_ids.extend(active_ids);
    warm_ids.extend(busy_ids);
    #[cfg(target_arch = "wasm32")]
    warm_ids.extend(mru_here.into_iter().map(str::to_owned));
    let warm_dirs = if apply_evict {
        let mut seen_raw: FxHashSet<&str> = FxHashSet::default();
        Tracked::untracked(&s.sessions)
            .iter()
            .filter(|sess| {
                warm_ids.contains(sess.id.as_str()) && seen_raw.insert(sess.directory.as_str())
            })
            .map(|sess| crate::review::dir_key(&sess.directory))
            .filter(|d| !d.is_empty())
            .collect()
    } else {
        HashSet::new()
    };
    ServerReport {
        earliest_due,
        evict,
        keep_review_ids,
        warm_ids,
        warm_dirs,
    }
}

/// Collects `(active, busy, aux_busy)` with full ancestor chains. Entries in `active`/`busy` alone
/// are tracked directly by `Fingerprint`; entries added via `mark_aux` arm a bounded 60 s re-check.
fn collect_protected(
    s: &App,
    server: &ServerKey,
    opening_from: Option<&SessionKey>,
    resident: &[String],
    policy: SweepPolicy,
) -> (FxHashSet<String>, FxHashSet<String>, FxHashSet<String>) {
    let (mut active, mut busy, mut aux) = (
        FxHashSet::default(),
        FxHashSet::default(),
        FxHashSet::default(),
    );
    let chain =
        |set: &mut FxHashSet<String>, id: &str| set.extend(s.ancestors(id).map(str::to_owned));

    if let Route::Session { server: srv, id } = Tracked::untracked(&s.route)
        && srv == server
    {
        chain(&mut active, id);
    }
    if let Some((srv, id)) = opening_from
        && srv == server
    {
        chain(&mut active, id);
    }
    // `App::opening` is swapped per-server in `Half::swap`, so inspect each half's own hold.
    if let Some(o) = Tracked::untracked(&s.opening) {
        chain(&mut active, &o.id);
        if let Route::Session { server: srv, id } = &o.from
            && srv == server
        {
            chain(&mut active, id);
        }
    }
    // Pins reserve foreground warmth; a hidden browser keeps the pin metadata but
    // releases the payload unless the session has an independent active or busy hold.
    if !policy.immediate_idle()
        && let Some(pins) = super::active_pins(s)
    {
        for pin in Tracked::untracked(pins)
            .doc
            .refs()
            .filter(|pin| pin.server == *server)
        {
            chain(&mut active, &pin.session_id);
        }
    }
    for id in windows::other_windows_shown(&Tracked::untracked(&s.window).id, server) {
        chain(&mut active, &id);
    }

    for id in Tracked::untracked(&s.running) {
        chain(&mut busy, id);
    }
    for (id, inbox) in Tracked::untracked(&s.inboxes) {
        if !inbox.items.is_empty() || inbox.compaction.is_some() {
            chain(&mut busy, id);
        }
    }
    let mut global_form_dirs: Vec<&str> = Vec::new();
    for p in Tracked::untracked(&s.pending) {
        if p.session() == "global" {
            if let Some(dir) = p.directory().filter(|d| !d.is_empty()) {
                global_form_dirs.push(opencode_kit::path::trim(dir));
            }
        } else if !p.session().is_empty() {
            chain(&mut busy, p.session());
        }
    }
    for (sid, _) in Tracked::untracked(&s.requests) {
        if !sid.is_empty() && sid != "global" {
            chain(&mut busy, sid);
        }
    }
    let (starts, stops, unsent) = (
        Tracked::untracked(&s.queue.starts),
        Tracked::untracked(&s.stops),
        Tracked::untracked(&s.unsent),
    );
    for sid in resident {
        if starts.has(sid) || stops.has(sid) || unsent.has_unresolved_for_session(sid) {
            chain(&mut busy, sid);
        } else if !global_form_dirs.is_empty()
            && let Some(sdir) = s
                .session(sid)
                .map(|i| opencode_kit::path::trim(&i.directory))
                .filter(|d| !d.is_empty())
            && global_form_dirs
                .iter()
                .any(|fdir| opencode_kit::path::same(fdir, sdir))
        {
            chain(&mut busy, sid);
        }
    }

    let rewind = s.kernel.slots.try_untracked(&crate::rewind::REWIND);
    let mut aux_ids: Vec<&str> = Vec::new();
    if let crate::submit::State::Held {
        route: Route::Session { server: srv, id },
        ..
    } = &Tracked::untracked(&s.queue.submit).state
        && srv == server
    {
        aux_ids.push(id);
    }
    for sid in resident {
        if rewind.is_some_and(|r| r.busy(sid) || r.taking_back(sid))
            || (!busy.contains(sid) && s.session_busy(sid))
        {
            aux_ids.push(sid);
        }
    }
    for (sid, _, _) in &s.composer_ext.attach.echoes {
        aux_ids.push(sid);
    }
    if let Some(ops) = s.kernel.slots.try_untracked(&crate::queue::QUEUE_OPS) {
        for (sid, q) in ops.for_server(server) {
            if q.busy() || q.editing().is_some() || q.undoing() || q.doubted().is_some() {
                aux_ids.push(sid);
            }
        }
    }
    // `ForkModal` closes/cancels on route leave; protect only an in-flight fork's session.
    if let Some(sid) = s
        .kernel
        .slots
        .try_untracked(&crate::fork::FORK)
        .and_then(|f| f.forking_session())
    {
        aux_ids.push(sid);
    }
    if let Some(shells) = s.kernel.slots.try_untracked(&crate::subagents::SHELLS) {
        for sh in shells.running() {
            aux_ids.push(&sh.session);
        }
        match &shells.activity.panel {
            crate::subagents::activity::Panel::Shell { shell, .. } => {
                chain(&mut active, &shell.session)
            }
            crate::subagents::activity::Panel::Script { script, .. } => {
                chain(&mut active, &script.session)
            }
            _ => {}
        }
        for key in shells.activity.stopping.keys() {
            aux_ids.push(key);
        }
        if let Some(tracker) = shells.jobs.get(server.as_str()) {
            for job in tracker.running() {
                aux_ids.push(job.owner());
            }
        }
    }
    for id in aux_ids {
        chain(&mut busy, id);
        chain(&mut aux, id);
    }
    (active, busy, aux)
}

/// Preserves `subagent_model`'s last-assistant fallback (`timeline/subagents.rs:131`) when a
/// server left `SessionInfo::model` empty so the activity panel keeps showing the provider icon
/// and model tooltip if the evicted child is later resumed without its transcript resident.
fn backfill_subagent_model(s: &mut App, sid: &str) {
    let Some(idx) = s.session_index(sid) else {
        return;
    };
    if Tracked::untracked(&s.sessions)[idx]
        .model
        .as_deref()
        .is_some_and(|m| !m.id.is_empty())
    {
        return;
    }
    let Some(model) = Tracked::untracked(&s.transcripts).get(sid).and_then(|t| {
        t.messages.iter().rev().find_map(|msg| match msg {
            opencode_kit::model::Message::Assistant(a) => {
                a.model.as_ref().filter(|m| !m.id.is_empty()).cloned()
            }
            _ => None,
        })
    }) else {
        return;
    };
    s.write_session_meta_at(idx, |i| i.model = Some(model));
}

fn trim_media_after_evict(s: &App, active_ids: &FxHashSet<String>) {
    let store = Tracked::untracked(&s.composer_ext.attach.store);
    if store.ref_bytes() == 0 {
        return;
    }
    let mut active_refs = HashSet::new();
    let transcripts = Tracked::untracked(&s.transcripts);
    let inboxes = Tracked::untracked(&s.inboxes);
    let check_user_files = opencode_kit::model::has_user_files();
    let mut record = |files: &[opencode_kit::model::Attachment]| {
        for f in files {
            if let Some(hash) = &f.media {
                active_refs.insert(hash.clone());
            }
        }
    };
    for sid in active_ids {
        if let Some(t) = transcripts.get(sid) {
            for msg in &t.messages {
                match msg {
                    opencode_kit::model::Message::User { id, .. } if check_user_files => {
                        record(&opencode_kit::model::user_files(id));
                    }
                    opencode_kit::model::Message::Assistant(a) => {
                        for p in &a.parts {
                            if let opencode_kit::model::Part::Tool(tool) = p {
                                record(tool.files());
                            }
                        }
                    }
                    opencode_kit::model::Message::Note { step, .. } => {
                        for p in &step.parts {
                            if let opencode_kit::model::Part::Tool(tool) = p {
                                record(tool.files());
                            }
                        }
                    }
                    _ => {}
                }
            }
            if check_user_files {
                for chunk in t.cold.chunks() {
                    for uid in chunk.user_ids() {
                        record(&opencode_kit::model::user_files(uid.as_ref()));
                    }
                }
            }
        }
        if let Some(inbox) = inboxes.get(sid) {
            for item in &inbox.items {
                record(&item.files);
            }
        }
    }
    let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
    store.trim_unpinned_ref_bytes(pinned, &active_refs, true);
}

fn min_due(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

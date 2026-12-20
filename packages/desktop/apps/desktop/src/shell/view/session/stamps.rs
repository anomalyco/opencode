//! Narrow untracked session/transcript/subagent stamps for the session page regions.

mod children;
mod tls;

use std::hash::{Hash, Hasher};

use rustc_hash::FxHasher;

use children::child_activity;
pub(super) use children::subagent_children_stamp;
#[cfg(feature = "perf-monitor")]
pub(crate) use tls::estimated_bytes;
pub(crate) use tls::rest_trim;
use tls::{
    ChromeEntry, ChromeKey, MEDIA_FILES, MEDIA_GALLERY, MEDIA_MD, MEDIA_VIDEO, RefCacheEntry,
    SessionScanEntry, TailCursor, scan_prose_full, scan_tail_text, with_chrome_cache,
    with_chrome_cache_mut, with_inbox_stamp_cache_mut, with_ref_cache_mut,
    with_session_scan_cache_mut,
};
use crate::App;

/// Per-session stamp of running shells owned by `shown` (or its descendants) plus all
/// followable shell console outputs (running or ended, including forked transcripts) so shell
/// activity in Session B changes zero bits for Session A without freezing expanded consoles.
pub(super) fn running_shells_stamp(s: &App, shown: &str) -> (bool, u64) {
    use opencode_feature_subagents::SubagentsHost;
    let on = s.settings.timeline_tiles();
    let shells = s.kernel.slots.untracked(&crate::subagents::SHELLS);
    let _paused = rune::tracked::Paused::new();
    let scope = SubagentsHost::server_scope(s);
    let mut sum = 0u64;
    let mut live_ids: Vec<&str> = Vec::new();
    for sh in shells
        .running_in(scope, |a, b| SubagentsHost::same_server_scope(s, a, b))
        .filter(|sh| sh.session == shown || s.descends(&sh.session, shown))
    {
        live_ids.push(sh.id.as_str());
        if on { let mut h = FxHasher::default(); sh.id.hash(&mut h); sum = sum.wrapping_add(h.finish()); }
    }
    if on && let Some(tr) = shells.jobs.get(scope) {
        for j in tr.running() {
            if let opencode_kit::model::JobKind::Shell { shell_id, .. } = &j.kind
                && (j.session_id == shown || s.descends(&j.session_id, shown))
            {
                // Job ownership can change while the same shell remains listed.
                if !live_ids.contains(&shell_id.as_str()) { live_ids.push(shell_id.as_str()); }
                let mut h = FxHasher::default();
                ("job", shell_id).hash(&mut h);
                sum = sum.wrapping_add(h.finish());
            }
        }
    }
    let follow_ver = shells.follow.version();
    let follow_hash = with_session_scan(s, shown, |e| {
        if e.follow_overflow { return follow_ver; }
        let extra = live_ids.iter().any(|&id| !e.follow_shells.iter().any(|x| x.as_str() == id));
        if !extra && e.last_follow_ver == follow_ver { return e.last_follow_hash; }
        let (mut fh, mut any) = (FxHasher::default(), false);
        for sid in &e.follow_shells {
            if let Some(rev) = shells.follow.output_rev(sid) { any = true; (sid.as_str(), rev).hash(&mut fh); }
        }
        let base = if any { fh.finish() } else { 0 };
        e.last_follow_ver = follow_ver;
        e.last_follow_hash = base;
        if !extra { return base; }
        let mut eh = FxHasher::default();
        base.hash(&mut eh);
        for &sid in &live_ids {
            if !e.follow_shells.iter().any(|x| x.as_str() == sid) && let Some(rev) = shells.follow.output_rev(sid) {
                any = true;
                (sid, rev).hash(&mut eh);
            }
        }
        if any { eh.finish() } else { 0 }
    });
    if follow_hash != 0 {
        let mut h = FxHasher::default();
        (sum, follow_hash).hash(&mut h);
        sum = h.finish();
    }
    (on, sum)
}

/// Narrow stamp of `shown`'s fork source, returning `0` in O(1) for non-forked sessions.
pub(super) fn fork_origin_stamp(s: &App, shown: &str) -> u64 {
    let Some(src) = super::host::resolve_fork_source(s, shown, false) else { return 0 };
    let created = s.session_untracked(shown).map_or(0, |i| i.created);
    let retry = matches!(src, super::host::ForkSourceRef::Unloaded { .. })
        .then(|| s.kernel.slots.version(&crate::mentions::SESSION_REFS));
    let mut h = FxHasher::default();
    (created, src, retry).hash(&mut h);
    h.finish().max(1)
}

/// Narrow structural session stamp covering `timeline-area`, `timeline-fade`, `composer-dock`, and
/// non-cost `session-header` chrome for `id` (excluding `SessionInfo.cost`/usage). Memoized per
/// `(id, ChromeKey)` so streaming ticks return in O(1) while replaying exact `Tracked` reads.
pub(crate) fn session_chrome_stamp(s: &App, id: &str) -> u64 {
    use rune::Tracked;
    const CAP: usize = 32;
    let key = ChromeKey {
        sessions_structural: crate::session_cost::sessions_structural_version(s),
        running: (Tracked::id(&s.running), Tracked::version(&s.running)),
        stops: (Tracked::id(&s.stops), Tracked::version(&s.stops)),
        inboxes: (Tracked::id(&s.inboxes), Tracked::version(&s.inboxes)),
        starts: (Tracked::id(&s.queue.starts), Tracked::version(&s.queue.starts)),
        menus: (s.kernel.slots.cell_id(&crate::session_menu::MENUS), s.kernel.slots.version(&crate::session_menu::MENUS)),
        checkout: (Tracked::id(s.checkout.tracked()), Tracked::version(s.checkout.tracked())),
        projects: crate::session_cost::projects_structural_version(s),
        new_worktree: (s.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE), s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE)),
        sandboxes: opencode_kit::model::project_sandboxes_version(),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        unsent: (Tracked::id(&s.unsent), Tracked::version(&s.unsent)),
    };
    let hit = with_chrome_cache(|entries| {
        entries.iter().find(|e| e.id == id && e.key == key).and_then(|e| {
            e.transcript_ver
                .is_none_or(|t| t == (Tracked::id(&s.transcripts), s.own_transcript_version(id)))
                .then(|| { e.reads.read(); e.stamp })
        })
    });
    if let Some(stamp) = hit {
        return stamp;
    }
    let ((stamp, subagent_needs_t), reads) = rune::tracked_reads(|| {
        let mut h = FxHasher::default();
        let info = s.session_untracked(id);
        let (busy, executing) = (s.session_busy(id), s.session_executing(id));
        let dir = s.queue.starts.directory(id).or_else(|| info.map(|i| i.directory.as_str()));
        let generating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(crate::servers::runtime::active(s), id);
        (id, info.is_some(), dir, busy, executing, generating).hash(&mut h);
        let mut subagent_needs_t = false;
        if let Some(i) = info {
            let model = i.model.as_deref();
            let proj_id = crate::plugin_host::services::session::session_project_id(s, i);
            let subagent_dock = i.parent.is_some().then(|| {
                subagent_needs_t = model.is_none_or(|m| m.id.is_empty());
                (s.subtree_running(&i.id), i.outcome_str(), i.busy, i.idle, i.created, i.updated, subagent_needs_t.then(|| s.own_transcript_version(&i.id)))
            });
            (&*i.title, i.parent.as_deref(), i.fork_source(), i.project.as_str(), proj_id, i.revert(), i.archived(), i.agent.as_str(), model.map(|m| (m.provider.as_str(), m.id.as_str(), m.variant.as_str())), subagent_dock).hash(&mut h);
            super::super::header::hash_ancestors(s, i, &mut h);
        }
        (h.finish(), subagent_needs_t)
    });
    let stops = Tracked::untracked(&s.stops);
    let idle_t = !stops.pending(id) && !stops.has(id) && !Tracked::untracked(&s.running).contains(id);
    let transcript_ver = (idle_t || subagent_needs_t).then(|| (Tracked::id(&s.transcripts), s.own_transcript_version(id)));
    with_chrome_cache_mut(|entries| {
        if let Some(pos) = entries.iter().position(|e| e.id == id) {
            let e = &mut entries[pos];
            e.key = key; e.transcript_ver = transcript_ver; e.reads = reads; e.stamp = stamp;
        } else {
            if entries.len() >= CAP { entries.pop_front(); }
            entries.push_back(ChromeEntry { id: id.to_owned(), key, transcript_ver, reads, stamp });
        }
    });
    stamp
}

/// Narrow stamp of non-descendant sessions referenced directly by `shown`'s transcript or pending
/// inbox items (`@session:ses_…` mentions, inline `ses_…` chips, fork-copied subagent tool call
/// `subagent_session()` IDs, and finished-notice child IDs). Incrementally scans changed messages
/// via `transcript_changed_from` and tracks per-part append cursors on the trailing streaming
/// assistant step so steady deltas inspect only the newly appended suffix (+48 B boundary overlap);
/// returns `0` in O(1) when no cross-session links exist and falls back on >64 refs.
pub(super) fn transcript_refs_stamp(s: &App, shown: &str) -> u64 {
    use opencode_kit::model::{Message, NoticeKind, Part};
    const CAP: usize = 32;
    const MAX_IDS: usize = 64;
    // Covers `@session:ses_` (13 B) + max 32 B id body + preceding UTF-8 boundary char.
    const OVERLAP_BYTES: usize = 48;
    fn scan_window_start(text: &str, prev_len: usize) -> usize {
        let mut win = text.floor_char_boundary(prev_len.saturating_sub(OVERLAP_BYTES));
        // Walk back past any ASCII alphanumeric run and `@session:` / `ses_` prefix so an
        // arbitrarily long `@session:ses_<alnum+>` mention is never split across a delta.
        let bytes = text.as_bytes();
        while win > 0 && bytes[win - 1].is_ascii_alphanumeric() {
            win -= 1;
        }
        text.floor_char_boundary(win.saturating_sub(16))
    }
    fn push_id(ids: &mut Vec<String>, overflow: &mut bool, shown: &str, sid: &str) {
        if *overflow || sid.is_empty() || sid == shown || ids.iter().any(|x| x == sid) {
            return;
        }
        if ids.len() >= MAX_IDS {
            *overflow = true;
            ids.clear();
            ids.shrink_to_fit();
        } else {
            ids.push(sid.to_owned());
        }
    }
    fn scan_text(ids: &mut Vec<String>, overflow: &mut bool, shown: &str, text: &str) {
        if *overflow || !text.contains("ses_") {
            return;
        }
        for (_, sid) in opencode_kit::mention::session_tokens(text) {
            push_id(ids, overflow, shown, sid);
        }
        for (_, sid) in opencode_kit::mention::find_session_ids(text) {
            push_id(ids, overflow, shown, sid);
        }
    }
    fn scan_tool(ids: &mut Vec<String>, overflow: &mut bool, shown: &str, tool: &opencode_kit::model::ToolPart) {
        let sum = tool.payload.summary();
        if let Some(sid) = sum.subagent_session() {
            push_id(ids, overflow, shown, sid);
        } else if let Some(err) = sum.error() {
            scan_text(ids, overflow, shown, err);
        }
    }
    fn hash_ref(s: &App, sid: &str, clock: children::ClockContext, h: &mut FxHasher) {
        let act = child_activity(s, sid, clock);
        (sid, crate::session_state::is_missing(s, sid), act).hash(h);
        if let Some(i) = s.session_untracked(sid) {
            let live = act.running || {
                let _paused = rune::tracked::Paused::new();
                session_view::TimelineHost::is_session_live(s, sid)
            };
            let settled_updated = (!live).then_some(i.updated);
            (true, &*i.title, i.agent.as_str(), i.revert(), i.archived(), i.outcome_str(), (i.busy, i.idle, i.created, settled_updated, i.directory.as_str(), i.project.as_str())).hash(h);
        } else { false.hash(h); }
    }
    let t_cell_id = rune::Tracked::id(&s.transcripts);
    let own_ver = s.own_transcript_version(shown);
    let transcript = rune::Tracked::untracked(&s.transcripts).get(shown);
    let inbox = rune::Tracked::untracked(&s.inboxes).get(shown);
    let mut inbox_ids: Vec<&str> = Vec::new();
    if let Some(ib) = inbox {
        for item in &ib.items {
            if item.text.contains("ses_") {
                for (_, sid) in opencode_kit::mention::session_tokens(&item.text) {
                    if sid != shown && !inbox_ids.contains(&sid) {
                        inbox_ids.push(sid);
                    }
                }
                for (_, sid) in opencode_kit::mention::find_session_ids(&item.text) {
                    if sid != shown && !inbox_ids.contains(&sid) {
                        inbox_ids.push(sid);
                    }
                }
            }
        }
        for notice in ib.waiting_notices() {
            if let NoticeKind::Finished(f) = &notice.kind
                && let Some(cid) = f.child.as_deref()
                && cid != shown
                && !inbox_ids.contains(&cid)
            {
                inbox_ids.push(cid);
            }
        }
    }
    with_ref_cache_mut(|entries| {
        let ref_idx: Option<usize> = if let Some(t) = transcript {
            let pos = entries.iter().position(|e| e.shown == shown && e.t_cell_id == t_cell_id);
            let idx = match pos {
                Some(i) if entries[i].own_ver == own_ver && entries[i].msg_len == t.messages.len() => i,
                existing => {
                    let (prepended, from) = existing
                        .filter(|&i| t.messages.len() >= entries[i].msg_len)
                        .and_then(|i| s.transcript_change_since(shown, entries[i].own_ver))
                        .unwrap_or((0, 0));
                    let shift = existing.filter(|&i| {
                        prepended > 0 && from > prepended && !entries[i].first_id.is_empty()
                            && t.messages.get(prepended).is_some_and(|m| m.id() == entries[i].first_id)
                            && entries[i].msg_len.checked_add(prepended).is_some_and(|n| {
                                if from == usize::MAX { t.messages.len() == n } else { t.messages.len() >= n }
                            })
                    }).map_or(0, |_| prepended);
                    let from = if shift > 0 || prepended == 0 { from } else { 0 };
                    let idx = match existing {
                        Some(i) => {
                            if shift == 0 && from == 0 {
                                if !entries[i].ids.is_empty() {
                                    entries[i].ids.clear();
                                    entries[i].ids_rev = entries[i].ids_rev.wrapping_add(1);
                                }
                                entries[i].overflow = false;
                                entries[i].stamp_key = None;
                                entries[i].tail_msg_id.clear();
                                entries[i].tail_cursors.clear();
                            }
                            i
                        }
                        None => {
                            if entries.len() >= CAP {
                                entries.pop_front();
                            }
                            entries.push_back(RefCacheEntry {
                                t_cell_id, shown: shown.to_owned(), own_ver: 0, msg_len: 0,
                                first_id: String::new(), overflow: false, ids: Vec::new(), ids_rev: 0,
                                tail_msg_id: String::new(), tail_cursors: Vec::new(), stamp_key: None,
                                stamp_scope: String::new(), stamp_active: String::new(), cached_stamp: 0,
                            });
                            entries.len() - 1
                        }
                    };
                    let entry = &mut entries[idx];
                    let prev_ids_len = entry.ids.len();
                    let last_mi = t.messages.len().checked_sub(1);
                    let start = from.min(t.messages.len());
                    let reuse_tail = last_mi.is_some_and(|tail| {
                        start == tail
                            && entry.msg_len.checked_add(shift) == Some(t.messages.len())
                            && !entry.tail_msg_id.is_empty()
                            && t.messages[tail].id() == entry.tail_msg_id
                    });
                    if !reuse_tail && start < t.messages.len() {
                        entry.tail_msg_id.clear();
                        entry.tail_cursors.clear();
                    }
                    let rest = t.messages[start..].iter().enumerate().map(|(off, m)| (start + off, m));
                    for (mi, msg) in t.messages[..shift].iter().enumerate().chain(rest) {
                        if entry.overflow {
                            entry.tail_cursors.clear();
                            break;
                        }
                        match msg {
                            Message::User { text, .. } => { if text.may_have_session_id() { text.with_str(|s| scan_text(&mut entry.ids, &mut entry.overflow, shown, s)); } }
                            Message::Assistant(a) if last_mi == Some(mi) => {
                                if !reuse_tail || a.parts.len() < entry.tail_cursors.len() {
                                    entry.tail_msg_id.clear();
                                    entry.tail_msg_id.push_str(&a.id);
                                    entry.tail_cursors.clear();
                                }
                                for (pi, part) in a.parts.iter().enumerate() {
                                    if entry.overflow {
                                        entry.tail_cursors.clear();
                                        break;
                                    }
                                    let part_gen = a.part_gen(pi).map_or(0, std::num::NonZeroU64::get);
                                    let prev = entry.tail_cursors.get(pi).copied().filter(|c| c.part_idx == pi as u32);
                                    if let Some(c) = prev
                                        && part_gen != 0
                                        && c.part_gen == part_gen
                                    {
                                        continue;
                                    }
                                    #[allow(clippy::too_many_arguments)]
                                    fn scan_tail<'t>(
                                        ids: &mut Vec<String>, overflow: &mut bool, shown: &str,
                                        pi: usize, part_gen: u64, prev: Option<TailCursor>, epoch: u64,
                                        live: Option<&str>, may_have: bool, cow: impl FnOnce() -> std::borrow::Cow<'t, str>,
                                    ) -> TailCursor {
                                        if let Some(live) = live {
                                            if let Some(c) = prev && epoch != 0 && c.append_epoch == epoch && live.len() >= c.scanned_bytes {
                                                if live.len() > c.scanned_bytes {
                                                    let tail = &live[scan_window_start(live, c.scanned_bytes)..];
                                                    if tail.contains("ses_") {
                                                        // Fence-independent scan so a fence/backtick opening before `win` cannot hide a new ID.
                                                        for (_, sid) in opencode_kit::mention::session_tokens(tail) { push_id(ids, overflow, shown, sid); }
                                                        for (_, sid) in opencode_kit::mention::plain_session_mentions(tail) { push_id(ids, overflow, shown, sid); }
                                                    }
                                                }
                                            } else {
                                                scan_text(ids, overflow, shown, live);
                                            }
                                            TailCursor { part_idx: pi as u32, part_gen, append_epoch: epoch, scanned_bytes: live.len() }
                                        } else {
                                            if may_have { scan_text(ids, overflow, shown, &cow()); }
                                            TailCursor { part_idx: pi as u32, part_gen, append_epoch: 0, scanned_bytes: 0 }
                                        }
                                    }
                                    let next_cursor = match part {
                                        Part::Text { text } => scan_tail(&mut entry.ids, &mut entry.overflow, shown, pi, part_gen, prev, t.text_append_proof(mi, pi).map_or(0, |p| p.epoch.get()), text.as_live_str(), text.may_have_session_id(), || text.as_cow()),
                                        Part::Reasoning { text, .. } => scan_tail(&mut entry.ids, &mut entry.overflow, shown, pi, part_gen, prev, t.reasoning_append_proof(mi, pi).map_or(0, |p| p.epoch.get()), text.as_live_str(), text.may_have_session_id(), || text.as_cow()),
                                        Part::Tool(tool) => {
                                            scan_tool(&mut entry.ids, &mut entry.overflow, shown, tool);
                                            TailCursor { part_idx: pi as u32, part_gen, append_epoch: 0, scanned_bytes: 0 }
                                        }
                                    };
                                    if pi < entry.tail_cursors.len() {
                                        entry.tail_cursors[pi] = next_cursor;
                                    } else {
                                        entry.tail_cursors.push(next_cursor);
                                    }
                                }
                            }
                            Message::Assistant(a) => {
                                for part in &a.parts {
                                    match part {
                                        Part::Text { text } => {
                                            if text.may_have_session_id() {
                                                scan_text(&mut entry.ids, &mut entry.overflow, shown, &text.as_cow());
                                            }
                                        }
                                        Part::Reasoning { text, .. } => {
                                            if text.may_have_session_id() {
                                                scan_text(&mut entry.ids, &mut entry.overflow, shown, &text.as_cow());
                                            }
                                        }
                                        Part::Tool(tool) => scan_tool(&mut entry.ids, &mut entry.overflow, shown, tool),
                                    }
                                }
                            }
                            Message::Note { step, .. } => {
                                for part in &step.parts {
                                    if let Part::Tool(tool) = part {
                                        scan_tool(&mut entry.ids, &mut entry.overflow, shown, tool);
                                    }
                                }
                            }
                            Message::Notice(n) => {
                                if let NoticeKind::Finished(f) = &n.kind
                                    && let Some(cid) = f.child.as_deref()
                                {
                                    push_id(&mut entry.ids, &mut entry.overflow, shown, cid);
                                }
                            }
                            Message::Compaction(_) => {}
                        }
                    }
                    if entry.ids.len() != prev_ids_len {
                        entry.ids_rev = entry.ids_rev.wrapping_add(1);
                        entry.stamp_key = None;
                    }
                    if entry.overflow {
                        entry.stamp_key = None;
                    }
                    let first = t.messages.first().map_or("", Message::id);
                    if entry.first_id != first { entry.first_id.clear(); entry.first_id.push_str(first); }
                    entry.own_ver = own_ver;
                    entry.msg_len = t.messages.len();
                    idx
                }
            };
            Some(idx)
        } else {
            None
        };
        if ref_idx.is_some_and(|i| entries[i].overflow) {
            let mut h = FxHasher::default();
            (true, crate::session_cost::sessions_structural_version(s), rune::Tracked::version(&s.services.session_states),
                s.kernel.slots.version(&crate::agent_rows::AGENT_ROWS), s.subagent_jobs_stamp(None)).hash(&mut h);
            return h.finish();
        }
        if ref_idx.is_none_or(|i| entries[i].ids.is_empty()) && inbox_ids.is_empty() {
            return 0;
        }
        let (clock, activity, scope, active) = children::refs_activity_key(s, shown);
        let refs_key = (ref_idx.is_some() && inbox_ids.is_empty()).then(|| children::transcript_refs_key(s, activity));
        if let (Some(i), Some(rk)) = (ref_idx, refs_key) {
            let e = &entries[i];
            if e.stamp_key == Some((e.ids_rev, rk)) && e.stamp_scope == scope && e.stamp_active == active {
                return e.cached_stamp;
            }
        }
        let ids_ref: &[String] = ref_idx.map_or(&[], |i| entries[i].ids.as_slice());
        let mut h = FxHasher::default();
        false.hash(&mut h);
        for sid in ids_ref {
            hash_ref(s, sid, clock, &mut h);
        }
        for sid in inbox_ids {
            if !ids_ref.iter().any(|x| x == sid) {
                hash_ref(s, sid, clock, &mut h);
            }
        }
        let stamp = h.finish();
        if let (Some(i), Some(rk)) = (ref_idx, refs_key) {
            let e = &mut entries[i];
            e.stamp_key = Some((e.ids_rev, rk));
            if e.stamp_scope != scope { e.stamp_scope.clear(); e.stamp_scope.push_str(scope); }
            if e.stamp_active != active { e.stamp_active.clear(); e.stamp_active.push_str(active); }
            e.cached_stamp = stamp;
        }
        stamp
    })
}

/// Narrow per-session stamp covering every untracked `TimelineHost` state read inside
/// `timeline-fade-{shown}` and its memoized virtual rows (`expanded`, `copied`, `working`,
/// `line_hold`, `diagram`, `media_store`, `ends` `at_end`/`due`, `stops`, `starts`, liveness,
/// `pending`, `inboxes`, `turn_diffs`, `opening` partial output, `CODE_WRAP`, `FIND`, `REWIND`,
/// `QUOTE`, `AGENT_HOVER`, `tool_open`, `background`, `unsent`, and `QUESTION` secret drafts).
///
/// Computed outside `session-content-*`, `timeline-area`, and `timeline-fade-*` so toggling a
/// disclosure, copying, streaming, or scrolling in Tab B changes zero bits for resident Tab A
/// while any change in the displayed session immediately invalidates its own region.
pub(super) fn timeline_fx_stamp(s: &App, shown: &str) -> u64 {
    let mut h = FxHasher::default();

    let expanded = rune::Tracked::untracked(&s.timeline_fx.expanded).session_stamp(shown);
    let copied = rune::Tracked::untracked(&s.timeline_fx.copied).session_stamp(shown);
    let working = rune::Tracked::untracked(&s.timeline_fx.working).session_stamp(shown);
    let line_hold = rune::Tracked::untracked(&s.timeline_fx.line_hold).session_stamp(shown);
    let diagram_open = rune::Tracked::untracked(&s.timeline_fx.diagram).open_id();
    let (media_id, media_content) = session_media_content_stamp(s, shown);
    let ends = rune::Tracked::untracked(&s.timeline_fx.ends);
    let due = ends.due(shown);
    let clamped_sticky = ends.recall.is_clamped_sticky_untracked(shown);

    let stops = rune::Tracked::untracked(&s.stops);
    let (stopped, stop_pending) = (stops.has(shown), stops.pending(shown));
    let start_label = rune::Tracked::untracked(&s.queue.starts).status(shown);

    // Read `s.pending` through `Tracked` so reactivity is preserved while skipping `pending_for`
    // (zero `Vec` allocation and zero lineage walk) whenever no pending requests exist.
    let pending_empty = s.pending.is_empty();
    let (live, executing, waiting, pending_stamp, has_secret_form) = {
        let _paused = rune::tracked::Paused::new();
        let (pending_stamp, secret) = if pending_empty {
            (0, false)
        } else {
            let family = s.pending_for(shown);
            let mut ph = FxHasher::default();
            family.len().hash(&mut ph);
            let mut secret = false;
            for p in &family {
                (p.id(), p.session(), std::mem::discriminant(*p)).hash(&mut ph);
                if matches!(p, opencode_kit::model::Pending::Form { secret: Some(_), .. }) {
                    secret = true;
                    s.kernel.slots.untracked(&crate::permission::PERMISSION_SENT).for_server(s.checkout.active_untracked()).busy(p.id()).hash(&mut ph);
                }
            }
            (if family.is_empty() { 0 } else { ph.finish() }, secret)
        };
        (
            session_view::TimelineHost::is_session_live(s, shown),
            session_view::TimelineHost::is_session_executing(s, shown),
            session_view::TimelineHost::session_waiting(s, shown),
            pending_stamp,
            secret,
        )
    };
    // `timeline-fade` only depends on `at_end` during unprojected tail slicing or active `Working`;
    // gating to `live || !fully_projected` keeps 1 px bottom crossings on settled transcripts at 0
    // invalidated `fade_inputs` bits.
    let fully_projected = session_view::timeline::is_fully_projected(s, shown);
    let at_end = (live || !fully_projected) && ends.at_end(shown);
    let inbox_stamp = session_inbox_stamp(s, shown);

    let turn_diffs = rune::Tracked::untracked(&s.turn_diffs).session_stamp(shown);
    let partial_len = rune::Tracked::untracked(&s.opening)
        .as_ref()
        .filter(|o| o.id == shown)
        .and_then(|o| o.partial())
        .map(str::len);
    let code_wrap = s.kernel.slots.untracked(&crate::app::CODE_WRAP).session_stamp(shown);
    let find_ver = match &s.kernel.slots.untracked(&crate::find::FIND).state {
        crate::find::State::Open(open) if open.session == shown => s.kernel.slots.version(&crate::find::FIND),
        _ => 0,
    };
    let tool_open_stamp = rune::Tracked::untracked(&s.workspace_panes.tool_open)
        .as_ref()
        .filter(|o| o.session == shown)
        .map(|o| {
            let _paused = rune::tracked::Paused::new();
            (o.step.as_str(), o.tab.as_str(), s.tool_step_showing(&o.step))
        });
    let rewind_menu = s
        .kernel
        .slots
        .untracked(&crate::rewind::REWIND)
        .menu
        .as_ref()
        .filter(|(sid, _)| sid == shown)
        .map(|(_, mid)| mid.as_str());
    let quote_more = crate::quote::more_session_stamp(s, shown);
    let agent_hover = s
        .kernel
        .slots
        .untracked(&crate::app::AGENT_HOVER)
        .as_ref()
        .filter(|(sid, _)| sid.is_empty() || sid == shown)
        .map(|(_, call)| call.as_str());
    let bg_hint = session_view::TimelineHost::turn_tail_extra_version(s, shown);
    let unsent = {
        let log = rune::Tracked::untracked(&s.unsent);
        if log.has_unresolved_for_session(shown) || log.latest_for_session(shown).is_some() {
            rune::Tracked::version(&s.unsent)
        } else {
            0
        }
    };
    let secret_ver = if has_secret_form {
        s.kernel.slots.version(&crate::question::QUESTION)
    } else {
        0
    };
    let agent_rows_live = live.then(|| {
        let ar = s.kernel.slots.untracked(&crate::agent_rows::AGENT_ROWS);
        let clock = children::subagent_session_clock(s, shown, ar);
        (clock, ar.called.len())
    });

    (
        (expanded, copied, working, line_hold, diagram_open),
        (media_id, media_content, at_end, due, clamped_sticky),
        (stopped, stop_pending, start_label, live, executing, waiting, pending_stamp),
        (inbox_stamp, turn_diffs, partial_len, code_wrap, find_ver),
        (tool_open_stamp, rewind_menu, quote_more, agent_hover, bg_hint, unsent, secret_ver, agent_rows_live),
    )
        .hash(&mut h);
    h.finish()
}

/// O(1)-on-steady-stream per-session inbox content stamp cached by
/// `(Tracked::id(&s.inboxes), Tracked::version(&s.inboxes), shown)`. Every `Inbox` mutation
/// goes through `&mut s.inboxes` (zero interior mutability), so streaming tokens skip re-hashing
/// multi-KB queued `item.text` bytes while unrelated inbox edits in Tab B keep Tab A's hash stable.
fn session_inbox_stamp(s: &App, shown: &str) -> u64 {
    let inboxes = rune::Tracked::untracked(&s.inboxes);
    if inboxes.is_empty() { return 0; }
    let (cell_id, ver) = (rune::Tracked::id(&s.inboxes), rune::Tracked::version(&s.inboxes));
    const CAP: usize = 32;
    with_inbox_stamp_cache_mut(|entries| {
        if let Some(e) = entries.iter().find(|(cid, v, sid, _)| *cid == cell_id && *v == ver && sid == shown) {
            return e.3;
        }
        let stamp = match inboxes.get(shown) {
            None => 0u64,
            Some(ib) => {
                let mut ih = FxHasher::default();
                (ib.synced, ib.compaction.as_deref(), ib.items.len()).hash(&mut ih);
                for item in &ib.items {
                    (&item.id, &item.text, std::mem::discriminant(&item.delivery), item.files.len()).hash(&mut ih);
                }
                for n in ib.waiting_notices() { (n.id.as_str(), std::mem::discriminant(&n.kind)).hash(&mut ih); }
                ih.finish()
            }
        };
        if let Some(pos) = entries.iter().position(|(cid, _, sid, _)| *cid == cell_id && sid == shown) {
            entries[pos].1 = ver; entries[pos].3 = stamp;
        } else {
            if entries.len() >= CAP { entries.pop_front(); }
            entries.push_back((cell_id, ver, shown.to_owned(), stamp));
        }
        stamp
    })
}

const FOLLOW_SHELL_CAP: usize = 64;

fn scan_tool_part(tool: &opencode_kit::model::ToolPart, e: &mut SessionScanEntry) {
    if e.media_flags & MEDIA_FILES == 0 && !tool.files().is_empty() { e.media_flags |= MEDIA_FILES; }
    if e.media_flags & MEDIA_MD == 0 && (tool.name == "websearch" || tool.name == "webfetch") { e.media_flags |= MEDIA_MD; }
    if tool.name == "shell" && !e.follow_overflow {
        let call = session_view::tools::Call::from_payload(&tool.id, &tool.name, &tool.status, &tool.payload);
        if let Some((sid, _)) = session_view::tools::shell_follow(&call, |_| false) && !e.follow_shells.iter().any(|x| x.as_str() == sid) {
            if e.follow_shells.len() >= FOLLOW_SHELL_CAP { e.follow_overflow = true; } else { e.follow_shells.push(sid.to_owned()); }
        }
    }
}

/// Per-session fingerprint of inline/ref user-message attachments stored outside `Transcript`.
/// Invalidates `session-content-*` when a server page fills in `> INLINE_MAX` bytes omitted from a
/// preview while keeping unrelated tabs unchanged (`opencode#72415`).
fn user_files_stamp(messages: &[opencode_kit::model::Message]) -> (bool, u64) {
    use opencode_kit::model::{Message, has_user_files, user_files};
    if !has_user_files() {
        return (false, 0);
    }
    let mut any = false;
    let mut h = FxHasher::default();
    for m in messages {
        let Message::User { id, .. } = m else { continue };
        let files = user_files(id);
        if files.is_empty() {
            continue;
        }
        any = true;
        (id.as_str(), files.len()).hash(&mut h);
        for f in files.iter() {
            (f.mime.as_str(), f.name.as_str(), f.bytes.as_ptr() as usize, f.bytes.len(), f.media.as_deref()).hash(&mut h);
        }
    }
    (any, if any { h.finish() } else { 0 })
}

/// Incremental per-session transcript metadata cache (media channels + followable shell IDs).
/// Uses `transcript_changed_from` so streaming ticks inspect only newly added/updated messages and
/// live parts without rescanning or decompressing settled history.
fn with_session_scan<R>(s: &App, shown: &str, f: impl FnOnce(&mut SessionScanEntry) -> R) -> R {
    use opencode_kit::model::{Message, Part, prompt_extras_generation};
    const CAP: usize = 32;
    let (t_cell_id, own_ver, extras_gen) = (rune::Tracked::id(&s.transcripts), s.own_transcript_version(shown), prompt_extras_generation());
    let transcript = rune::Tracked::untracked(&s.transcripts).get(shown);
    let msg_len = transcript.map_or(0, |t| t.messages.len());
    with_session_scan_cache_mut(|entries| {
        let pos = entries.iter().position(|e| e.t_cell_id == t_cell_id && e.shown == shown);
        let idx = match pos {
            Some(i) if entries[i].own_ver == own_ver && entries[i].msg_len == msg_len && entries[i].extras_gen == extras_gen => {
                return f(&mut entries[i]);
            }
            Some(i) => i,
            None => {
                if entries.len() >= CAP { entries.pop_front(); }
                entries.push_back(SessionScanEntry { t_cell_id, shown: shown.to_owned(), last_follow_ver: u64::MAX, ..Default::default() });
                entries.len() - 1
            }
        };
        let e = &mut entries[idx];
        let Some(t) = transcript else {
            *e = SessionScanEntry { t_cell_id, shown: std::mem::take(&mut e.shown), own_ver, extras_gen, last_follow_ver: u64::MAX, ..Default::default() };
            return f(e);
        };
        let same_len = pos.is_some() && t.messages.len() == e.msg_len;
        let from = (pos.is_some() && t.messages.len() >= e.msg_len)
            .then(|| s.transcript_changed_from(shown, e.own_ver)).flatten().unwrap_or(0).min(t.messages.len());
        if from == 0 {
            e.media_flags = 0; e.files_stamp = 0; e.tail_msg_id.clear(); e.tail_part_gens.clear(); e.tail_text = None; e.follow_shells.clear(); e.follow_overflow = false; e.last_follow_ver = u64::MAX;
        }
        let need_files = pos.is_none()
            || from == 0
            || e.extras_gen != extras_gen
            || !same_len
            || t.messages[from..].iter().any(|m| matches!(m, Message::User { .. }));
        if need_files {
            let (has_files, stamp) = user_files_stamp(&t.messages);
            if has_files { e.media_flags |= MEDIA_FILES; }
            e.files_stamp = stamp;
        }
        let prev_shells = (e.follow_shells.len(), e.follow_overflow);
        let last_mi = t.messages.len().checked_sub(1);
        let reuse_tail = same_len && last_mi.is_some_and(|l| from == l && !e.tail_msg_id.is_empty() && t.messages[l].id() == e.tail_msg_id);
        if from < t.messages.len() && !reuse_tail { e.tail_part_gens.clear(); e.tail_text = None; e.tail_msg_id.clear(); if let Some(l) = last_mi { e.tail_msg_id.push_str(t.messages[l].id()); } }
        for (off, m) in t.messages[from..].iter().enumerate() {
            let (mi, is_last) = (from + off, Some(from + off) == last_mi);
            if is_last && !matches!(m, Message::Assistant(_)) { e.tail_part_gens.clear(); e.tail_text = None; }
            match m {
                Message::User { text, .. } => {
                    if e.media_flags & MEDIA_MD == 0 && (text.may_have_image() || text.may_have_url() || text.may_have_www()) {
                        e.media_flags |= MEDIA_MD;
                    }
                }
                Message::Assistant(a) if is_last => {
                    let completed = a.completed.is_some();
                    if a.parts.len() < e.tail_part_gens.len() { e.tail_part_gens.clear(); e.tail_text = None; }
                    for (pi, part) in a.parts.iter().enumerate() {
                        let part_gen = if matches!(part, Part::Reasoning { .. }) { 0 } else { a.part_gen(pi).map_or(0, |g| (g.get() << 1) | u64::from(matches!(part, Part::Text { text } if text.is_settled() || completed))) };
                        if part_gen != 0 && e.tail_part_gens.get(pi).copied() == Some(part_gen) { continue; }
                        if !matches!(part, Part::Text { .. }) && e.tail_text.is_some_and(|c| c.part_idx == pi) { e.tail_text = None; }
                        match part {
                            Part::Text { text } => scan_tail_text(text, (!completed).then(|| t.text_append_proof(mi, pi)).flatten(), pi, &mut e.media_flags, &mut e.tail_text),
                            Part::Tool(tool) => scan_tool_part(tool, e),
                            Part::Reasoning { .. } => {}
                        }
                        if pi < e.tail_part_gens.len() { e.tail_part_gens[pi] = part_gen; } else { e.tail_part_gens.push(part_gen); }
                    }
                }
                Message::Assistant(a) => {
                    for part in &a.parts {
                        match part {
                            Part::Text { text } => scan_prose_full(text, &mut e.media_flags),
                            Part::Tool(tool) => scan_tool_part(tool, e),
                            Part::Reasoning { .. } => {}
                        }
                    }
                }
                Message::Note { step, .. } => {
                    for part in &step.parts { if let Part::Tool(tool) = part { scan_tool_part(tool, e); } }
                }
                Message::Compaction(_) | Message::Notice(_) => {}
            }
        }
        if (e.follow_shells.len(), e.follow_overflow) != prev_shells { e.last_follow_ver = u64::MAX; }
        e.own_ver = own_ver; e.msg_len = t.messages.len(); e.extras_gen = extras_gen;
        f(e)
    })
}

/// Per-session `MediaStore` content stamp covering attachments, Markdown images/links/sources,
/// standalone video links, inline media galleries, and pending prompt Markdown.
fn session_media_content_stamp(s: &App, shown: &str) -> (u64, u64) {
    let (mut flags, files_stamp) = with_session_scan(s, shown, |e| (e.media_flags, e.files_stamp));
    if let Some(ib) = rune::Tracked::untracked(&s.inboxes).get(shown) {
        for it in &ib.items {
            if !it.files.is_empty() { flags |= MEDIA_FILES; }
            if it.text.contains("![") || it.text.contains("://") || it.text.contains("www.") { flags |= MEDIA_MD; }
        }
    }
    let rich = (flags & MEDIA_VIDEO != 0) || (s.settings.transcript_media() && (flags & MEDIA_GALLERY != 0 || crate::session::media::index(s, shown).is_some_and(|i| !i.is_empty())));
    let eff = (flags & (MEDIA_FILES | MEDIA_MD)) | if rich { MEDIA_VIDEO } else { 0 };
    if eff == 0 { return (0, 0); }
    let media_id = rune::Tracked::id(&s.composer_ext.attach.store);
    let store = rune::Tracked::untracked(&s.composer_ext.attach.store);
    let active_self = {
        let _paused = rune::tracked::Paused::new();
        matches!(rune::Tracked::untracked(&s.route), crate::Route::Session { id, .. } if s.displayed_session(id).unwrap_or(id.as_str()) == shown)
    };
    let mut h = FxHasher::default();
    eff.hash(&mut h);
    if eff & MEDIA_FILES != 0 { files_stamp.hash(&mut h); }
    if rich {
        if active_self || store.viewing.is_none() { store.content_stamp().hash(&mut h); }
        else { (store.markdown.version(), store.media.version()).hash(&mut h); }
    } else {
        if eff & MEDIA_FILES != 0 { store.media.version().hash(&mut h); }
        if eff & MEDIA_MD != 0 { store.markdown.version().hash(&mut h); }
        if active_self && store.viewing.is_some() { store.content_stamp().hash(&mut h); }
    }
    (media_id, h.finish())
}

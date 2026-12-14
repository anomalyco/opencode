//! Narrow untracked session/transcript/subagent stamps for the session page regions.

use crate::App;

/// Per-session stamp of running shells owned by `shown` (or its descendants) plus all
/// followable shell console outputs (running or ended, including forked transcripts) so shell
/// activity in Session B changes zero bits for Session A without freezing expanded consoles.
pub(super) fn running_shells_stamp(s: &App, shown: &str) -> (bool, u64) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let on = s.settings.timeline_tiles();
    let shells = s.kernel.slots.untracked(&crate::subagents::SHELLS);
    let _paused = rune::tracked::Paused::new();
    let mut sum = 0u64;
    let mut live_ids: Vec<&str> = Vec::new();
    for sh in shells.running().iter().filter(|sh| sh.session == shown || s.descends(&sh.session, shown)) {
        live_ids.push(sh.id.as_str());
        if on { let mut h = DefaultHasher::new(); sh.id.hash(&mut h); sum = sum.wrapping_add(h.finish()); }
    }
    if on && let Some(tr) = shells.jobs.get(opencode_feature_subagents::SubagentsHost::server_scope(s)) {
        for j in tr.running() {
            if let opencode_kit::model::JobKind::Shell { shell_id, .. } = &j.kind
                && (j.session_id == shown || s.descends(&j.session_id, shown))
            {
                // Job ownership can change while the same shell remains listed.
                if !live_ids.contains(&shell_id.as_str()) { live_ids.push(shell_id.as_str()); }
                let mut h = DefaultHasher::new();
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
        let (mut fh, mut any) = (DefaultHasher::new(), false);
        for sid in &e.follow_shells {
            if let Some(out) = shells.follow.output(sid) { any = true; (sid.as_str(), out).hash(&mut fh); }
        }
        let base = if any { fh.finish() } else { 0 };
        e.last_follow_ver = follow_ver;
        e.last_follow_hash = base;
        if !extra { return base; }
        let mut eh = DefaultHasher::new();
        base.hash(&mut eh);
        for &sid in &live_ids {
            if !e.follow_shells.iter().any(|x| x.as_str() == sid) && let Some(out) = shells.follow.output(sid) {
                any = true;
                (sid, out).hash(&mut eh);
            }
        }
        if any { eh.finish() } else { 0 }
    });
    if follow_hash != 0 {
        let mut h = DefaultHasher::new();
        (sum, follow_hash).hash(&mut h);
        sum = h.finish();
    }
    (on, sum)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ChromeKey {
    sessions_structural: (u64, u64), running: (u64, u64), stops: (u64, u64), inboxes: (u64, u64),
    starts: (u64, u64), menus: (u64, u64), checkout: (u64, u64), projects: (u64, u64),
    new_worktree: (u64, u64), sandboxes: u64, source: (u64, u64), unsent: (u64, u64),
}

struct ChromeEntry {
    id: String, key: ChromeKey, transcript_ver: Option<(u64, u64)>, reads: rune::Reads, stamp: u64,
}

/// Narrow structural session stamp covering `timeline-area`, `timeline-fade`, `composer-dock`, and
/// non-cost `session-header` chrome for `id` (excluding `SessionInfo.cost`/usage). Memoized per
/// `(id, ChromeKey)` so streaming ticks return in O(1) while replaying exact `Tracked` reads.
pub(crate) fn session_chrome_stamp(s: &App, id: &str) -> u64 {
    use rune::Tracked;
    use std::hash::{Hash, Hasher};
    const CAP: usize = 32;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::VecDeque<ChromeEntry>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    let key = ChromeKey {
        sessions_structural: crate::session_cost::sessions_structural_version(s),
        running: (Tracked::id(&s.running), Tracked::version(&s.running)),
        stops: (Tracked::id(&s.stops), Tracked::version(&s.stops)),
        inboxes: (Tracked::id(&s.inboxes), Tracked::version(&s.inboxes)),
        starts: (Tracked::id(&s.queue.starts), Tracked::version(&s.queue.starts)),
        menus: (s.kernel.slots.cell_id(&crate::session_menu::MENUS), s.kernel.slots.version(&crate::session_menu::MENUS)),
        checkout: (Tracked::id(s.checkout.tracked()), Tracked::version(s.checkout.tracked())),
        projects: (Tracked::id(&s.projects), Tracked::version(&s.projects)),
        new_worktree: (s.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE), s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE)),
        sandboxes: opencode_kit::model::project_sandboxes_version(),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        unsent: (Tracked::id(&s.unsent), Tracked::version(&s.unsent)),
    };
    let hit = CACHE.with_borrow(|entries| {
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
        let mut h = std::hash::DefaultHasher::new();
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
            (&*i.title, i.parent.as_deref(), i.project.as_str(), proj_id, i.revert(), i.archived(), i.agent.as_str(), model.map(|m| (m.provider.as_str(), m.id.as_str(), m.variant.as_str())), subagent_dock).hash(&mut h);
            super::super::header::hash_ancestors(s, i, &mut h);
        }
        (h.finish(), subagent_needs_t)
    });
    let stops = Tracked::untracked(&s.stops);
    let idle_t = !stops.pending(id) && !stops.has(id) && !Tracked::untracked(&s.running).contains(id);
    let transcript_ver = (idle_t || subagent_needs_t).then(|| (Tracked::id(&s.transcripts), s.own_transcript_version(id)));
    CACHE.with_borrow_mut(|entries| {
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

fn child_activity(s: &App, id: &str) -> (u64, bool, Option<i64>) {
    use crate::agent_rows::AgentRowsHost;
    let rows = s.kernel.slots.untracked(&crate::agent_rows::AGENT_ROWS);
    let job = s.child_job_running(id);
    let running = job || rows.is_child_running(id) || rune::Tracked::untracked(&s.running).contains(id);
    let clock = if running { rows.polled_ms() } else { None };
    (rows.child_stamp(id), job, clock)
}

/// Narrow stamp of descendant subagent `SessionInfo` fields read by `AgentRowsHost::session_info`
/// and subagent rows (`title`, `agent`, `revert`, `outcome_str`, `busy`, `idle`, `created`,
/// `updated`) for `shown`. Caches descendant indices per `(sessions_cell_id, lineage, shown)` so
/// sessions without subagents return `0` in O(1) and unrelated background session metadata ticks
/// never rebuild `timeline-area` or `timeline-fade`.
pub(super) fn subagent_children_stamp(s: &App, shown: &str, lineage: (u64, u64)) -> u64 {
    use std::hash::{Hash, Hasher};
    struct CacheEntry { lineage: (u64, u64), shown: String, indices: Vec<usize> }
    const CAP: usize = 32;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::VecDeque<CacheEntry>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    let sessions = rune::Tracked::untracked(&s.sessions);
    CACHE.with_borrow_mut(|entries| {
        let pos = entries.iter().position(|e| e.shown == shown && e.lineage.0 == lineage.0);
        let idx = match pos {
            Some(i) if entries[i].lineage == lineage => i,
            existing => {
                let mut indices = Vec::new();
                for (i, info) in sessions.iter().enumerate() {
                    if info.parent.is_some()
                        && info.id.as_str() != shown
                        && (info.parent.as_deref() == Some(shown) || s.descends(&info.id, shown))
                    {
                        indices.push(i);
                    }
                }
                indices.shrink_to_fit();
                if let Some(i) = existing {
                    entries[i].lineage = lineage;
                    entries[i].indices = indices;
                    i
                } else {
                    if entries.len() >= CAP {
                        entries.pop_front();
                    }
                    entries.push_back(CacheEntry { lineage, shown: shown.to_owned(), indices });
                    entries.len() - 1
                }
            }
        };
        let kids = &entries[idx].indices;
        if kids.is_empty() {
            return 0;
        }
        let mut h = std::hash::DefaultHasher::new();
        kids.len().hash(&mut h);
        for &i in kids {
            if let Some(info) = sessions.get(i) {
                (info.id.as_str(), &*info.title, info.agent.as_str(), info.revert(), info.outcome_str(), info.busy, info.idle, info.created, info.updated, child_activity(s, &info.id)).hash(&mut h);
            }
        }
        h.finish()
    })
}

/// Narrow stamp of non-descendant sessions referenced directly by `shown`'s transcript or pending
/// inbox items (`@session:ses_…` mentions, inline `ses_…` chips, fork-copied subagent tool call
/// `subagent_session()` IDs, and finished-notice child IDs). Incrementally scans changed messages
/// via `transcript_changed_from` and tracks per-part append cursors on the trailing streaming
/// assistant step so steady deltas inspect only the newly appended suffix (+48 B boundary overlap);
/// returns `0` in O(1) when no cross-session links exist and falls back on >64 refs.
pub(super) fn transcript_refs_stamp(s: &App, shown: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    use opencode_kit::model::{Message, NoticeKind, Part};
    #[derive(Clone, Copy)]
    struct TailCursor { part_idx: u32, part_gen: u64, append_epoch: u64, scanned_bytes: usize }
    struct RefCacheEntry {
        t_cell_id: u64, shown: String, own_ver: u64, msg_len: usize, overflow: bool,
        ids: Vec<String>, tail_msg_id: String, tail_cursors: Vec<TailCursor>,
    }
    const CAP: usize = 32;
    const MAX_IDS: usize = 64;
    // Covers `@session:ses_` (13 B) + max 32 B id body + preceding UTF-8 boundary char.
    const OVERLAP_BYTES: usize = 48;
    thread_local! {
        static REF_CACHE: std::cell::RefCell<std::collections::VecDeque<RefCacheEntry>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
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
    fn hash_ref(s: &App, sid: &str, h: &mut std::hash::DefaultHasher) {
        (sid, crate::session_state::is_missing(s, sid), child_activity(s, sid)).hash(h);
        if let Some(i) = s.session_untracked(sid) {
            (true, &*i.title, i.agent.as_str(), i.revert(), i.archived(), i.outcome_str(), (i.busy, i.idle, i.created, i.updated, i.directory.as_str(), i.project.as_str())).hash(h);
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
    REF_CACHE.with_borrow_mut(|entries| {
        let (overflow, ids_ref): (bool, &[String]) = if let Some(t) = transcript {
            let pos = entries.iter().position(|e| e.shown == shown && e.t_cell_id == t_cell_id);
            let idx = match pos {
                Some(i) if entries[i].own_ver == own_ver && entries[i].msg_len == t.messages.len() => i,
                existing => {
                    let from = existing
                        .filter(|&i| t.messages.len() >= entries[i].msg_len)
                        .and_then(|i| s.transcript_changed_from(shown, entries[i].own_ver))
                        .unwrap_or(0);
                    let idx = match existing {
                        Some(i) => {
                            if from == 0 {
                                entries[i].ids.clear();
                                entries[i].overflow = false;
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
                                overflow: false, ids: Vec::new(), tail_msg_id: String::new(), tail_cursors: Vec::new(),
                            });
                            entries.len() - 1
                        }
                    };
                    let entry = &mut entries[idx];
                    let last_mi = t.messages.len().checked_sub(1);
                    let start = from.min(t.messages.len());
                    let reuse_tail = last_mi.is_some_and(|tail| {
                        start == tail
                            && t.messages.len() == entry.msg_len
                            && !entry.tail_msg_id.is_empty()
                            && t.messages[tail].id() == entry.tail_msg_id
                    });
                    if !reuse_tail && start < t.messages.len() {
                        entry.tail_msg_id.clear();
                        entry.tail_cursors.clear();
                    }
                    for (off, msg) in t.messages[start..].iter().enumerate() {
                        if entry.overflow {
                            entry.tail_cursors.clear();
                            break;
                        }
                        let mi = start + off;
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
                                                let win = scan_window_start(live, c.scanned_bytes);
                                                if live[win..].contains("ses_") { scan_text(ids, overflow, shown, live); }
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
                    entry.own_ver = own_ver;
                    entry.msg_len = t.messages.len();
                    idx
                }
            };
            (entries[idx].overflow, entries[idx].ids.as_slice())
        } else {
            (false, &[])
        };
        if overflow {
            let mut h = std::hash::DefaultHasher::new();
            (true, crate::session_cost::sessions_structural_version(s), rune::Tracked::version(&s.services.session_states),
                s.kernel.slots.version(&crate::agent_rows::AGENT_ROWS), s.kernel.slots.version(&crate::subagents::SHELLS)).hash(&mut h);
            return h.finish();
        }
        if ids_ref.is_empty() && inbox_ids.is_empty() {
            return 0;
        }
        let mut h = std::hash::DefaultHasher::new();
        false.hash(&mut h);
        for sid in ids_ref {
            hash_ref(s, sid, &mut h);
        }
        for sid in inbox_ids {
            if !ids_ref.iter().any(|x| x == sid) {
                hash_ref(s, sid, &mut h);
            }
        }
        h.finish()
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
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();

    let expanded = rune::Tracked::untracked(&s.timeline_fx.expanded).session_stamp(shown);
    let copied = rune::Tracked::untracked(&s.timeline_fx.copied).session_stamp(shown);
    let working = rune::Tracked::untracked(&s.timeline_fx.working).session_stamp(shown);
    let line_hold = rune::Tracked::untracked(&s.timeline_fx.line_hold).session_stamp(shown);
    let diagram_open = rune::Tracked::untracked(&s.timeline_fx.diagram).open_id();
    let (media_id, media_content) = session_media_content_stamp(s, shown);
    let ends = rune::Tracked::untracked(&s.timeline_fx.ends);
    let due = ends.due(shown);

    let stops = rune::Tracked::untracked(&s.stops);
    let (stopped, stop_pending) = (stops.has(shown), stops.pending(shown));
    let start_label = rune::Tracked::untracked(&s.queue.starts).status(shown);

    // Read `s.pending` through `Tracked` so reactivity is preserved while skipping `pending_for`
    // (zero `Vec` allocation and zero lineage walk) whenever no pending requests exist.
    let pending_empty = s.pending.is_empty();
    let (live, executing, waiting, awaited, pending_stamp, has_secret_form) = {
        let _paused = rune::tracked::Paused::new();
        let (pending_stamp, secret) = if pending_empty {
            (0, false)
        } else {
            let family = s.pending_for(shown);
            let mut ph = DefaultHasher::new();
            family.len().hash(&mut ph);
            let mut secret = false;
            for p in &family {
                (p.id(), p.session(), std::mem::discriminant(*p)).hash(&mut ph);
                if matches!(p, opencode_kit::model::Pending::Form { .. }) { secret = true; }
            }
            (if family.is_empty() { 0 } else { ph.finish() }, secret)
        };
        (
            session_view::TimelineHost::is_session_live(s, shown),
            session_view::TimelineHost::is_session_executing(s, shown),
            session_view::TimelineHost::session_waiting(s, shown),
            session_view::TimelineHost::subagents_awaited(s, shown),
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
        let polled = ar.polled_ms().filter(|_| {
            let _paused = rune::tracked::Paused::new();
            crate::agent_rows::has_shown_running_subagent_row(s, shown)
        });
        (polled, ar.called.len())
    });

    (
        (expanded, copied, working, line_hold, diagram_open),
        (media_id, media_content, at_end, due),
        (stopped, stop_pending, start_label, live, executing, waiting, awaited, pending_stamp),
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
    use std::hash::{DefaultHasher, Hash, Hasher};
    let inboxes = rune::Tracked::untracked(&s.inboxes);
    if inboxes.is_empty() { return 0; }
    let (cell_id, ver) = (rune::Tracked::id(&s.inboxes), rune::Tracked::version(&s.inboxes));
    const CAP: usize = 32;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::VecDeque<(u64, u64, String, u64)>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    CACHE.with_borrow_mut(|entries| {
        if let Some(e) = entries.iter().find(|(cid, v, sid, _)| *cid == cell_id && *v == ver && sid == shown) {
            return e.3;
        }
        let stamp = match inboxes.get(shown) {
            None => 0u64,
            Some(ib) => {
                let mut ih = DefaultHasher::new();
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

const MEDIA_FILES: u8 = 1 << 0;
const MEDIA_MD: u8 = 1 << 1;
const MEDIA_VIDEO: u8 = 1 << 2;
const MEDIA_GALLERY: u8 = 1 << 3;
const FOLLOW_SHELL_CAP: usize = 64;

#[derive(Default)]
struct SessionScanEntry {
    t_cell_id: u64, shown: String, own_ver: u64, msg_len: usize, extras_gen: u64,
    media_flags: u8, tail_msg_id: String, tail_settled_parts: usize,
    follow_shells: Vec<String>, follow_overflow: bool, last_follow_ver: u64, last_follow_hash: u64,
}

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

/// Incremental per-session transcript metadata cache (media channels + followable shell IDs).
/// Uses `transcript_changed_from` so streaming ticks inspect only newly added/updated messages and
/// live parts without rescanning or decompressing settled history.
fn with_session_scan<R>(s: &App, shown: &str, f: impl FnOnce(&mut SessionScanEntry) -> R) -> R {
    use opencode_kit::model::{Message, Part, prompt_extras_generation, user_files};
    const CAP: usize = 32;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::VecDeque<SessionScanEntry>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    let (t_cell_id, own_ver, extras_gen) = (rune::Tracked::id(&s.transcripts), s.own_transcript_version(shown), prompt_extras_generation());
    let transcript = rune::Tracked::untracked(&s.transcripts).get(shown);
    let msg_len = transcript.map_or(0, |t| t.messages.len());
    CACHE.with_borrow_mut(|entries| {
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
            e.media_flags = 0; e.tail_msg_id.clear(); e.tail_settled_parts = 0; e.follow_shells.clear(); e.follow_overflow = false; e.last_follow_ver = u64::MAX;
        } else if e.extras_gen != extras_gen && e.media_flags & MEDIA_FILES == 0 {
            for m in &t.messages[..from] {
                if let Message::User { id, .. } = m && !user_files(id).is_empty() { e.media_flags |= MEDIA_FILES; break; }
            }
        }
        let prev_shells = (e.follow_shells.len(), e.follow_overflow);
        let last_mi = t.messages.len().checked_sub(1);
        let skip_tail = if same_len && last_mi.is_some_and(|l| from == l && t.messages[l].id() == e.tail_msg_id) { e.tail_settled_parts } else { 0 };
        if let Some(l) = last_mi { if e.tail_msg_id != t.messages[l].id() { e.tail_msg_id.clear(); e.tail_msg_id.push_str(t.messages[l].id()); e.tail_settled_parts = 0; } } else { e.tail_msg_id.clear(); e.tail_settled_parts = 0; }
        for (off, m) in t.messages[from..].iter().enumerate() {
            let is_last = Some(from + off) == last_mi;
            match m {
                Message::User { id, text } => {
                    if e.media_flags & MEDIA_FILES == 0 && !user_files(id).is_empty() { e.media_flags |= MEDIA_FILES; }
                    if e.media_flags & MEDIA_MD == 0 && (text.may_have_image() || text.may_have_url() || text.with_str(|b| b.contains("www."))) {
                        e.media_flags |= MEDIA_MD;
                    }
                }
                Message::Assistant(a) => {
                    let mut settled_prefix = if is_last { skip_tail.min(a.parts.len()) } else { 0 };
                    for (pi, part) in a.parts.iter().enumerate().skip(settled_prefix) {
                        match part {
                            Part::Text { text } => {
                                if e.media_flags & MEDIA_MD == 0 && (text.may_have_image() || text.may_have_url()) { e.media_flags |= MEDIA_MD; }
                                if e.media_flags & MEDIA_VIDEO == 0 && text.with_str(|b| b.contains('[') && opencode_kit::path::mentions_video(b)) {
                                    e.media_flags |= MEDIA_VIDEO;
                                }
                                if e.media_flags & MEDIA_GALLERY == 0 && text.may_have_tick()
                                    && text.with_str(|b| !session_view::media::parse::media_mentions(b).is_empty())
                                {
                                    e.media_flags |= MEDIA_GALLERY;
                                }
                                if is_last && pi == settled_prefix && text.as_live_str().is_none() { settled_prefix += 1; }
                            }
                            Part::Tool(tool) => { scan_tool_part(tool, e); }
                            Part::Reasoning { .. } => {}
                        }
                    }
                    if is_last { e.tail_settled_parts = settled_prefix; }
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
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut flags = with_session_scan(s, shown, |e| e.media_flags);
    if let Some(ib) = rune::Tracked::untracked(&s.inboxes).get(shown) {
        for it in &ib.items {
            if !it.files.is_empty() { flags |= MEDIA_FILES; }
            if it.text.contains("![") || it.text.contains("://") || it.text.contains("www.") { flags |= MEDIA_MD; }
        }
    }
    let rich = (flags & MEDIA_VIDEO != 0) || (s.settings.transcript_media() && (flags & MEDIA_GALLERY != 0));
    let eff = (flags & (MEDIA_FILES | MEDIA_MD)) | if rich { MEDIA_VIDEO } else { 0 };
    if eff == 0 { return (0, 0); }
    let media_id = rune::Tracked::id(&s.composer_ext.attach.store);
    let store = rune::Tracked::untracked(&s.composer_ext.attach.store);
    let active_self = {
        let _paused = rune::tracked::Paused::new();
        matches!(rune::Tracked::untracked(&s.route), crate::Route::Session { id, .. } if s.displayed_session(id).unwrap_or(id.as_str()) == shown)
    };
    let mut h = DefaultHasher::new();
    eff.hash(&mut h);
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

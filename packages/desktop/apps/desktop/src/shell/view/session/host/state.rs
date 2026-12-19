//! Untracked `TimelineHost` state accessors and script-file fallback helpers.
//!
//! Every reader in this module avoids subscribing enclosing `session-content-*`, `timeline-area`,
//! `timeline-fade-*`, and per-row `rune::memo` caches to global `Tracked<T>` cells (`route`,
//! `now_ms`, `transcripts`, `running`, `stops`, `starts`, `inboxes`, `pending`, `turn_diffs`,
//! `opening`, `pages`, `launch`, `timeline_fx.*`, `attach.store`, and feature slots). Reactivity
//! for the displayed session is driven by narrow per-session stamps computed outside the regions
//! in `session::stamps::timeline_fx_stamp`, keeping unrelated resident tabs at 0% cross-tab memo
//! invalidation.

use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::model::{Inbox, Transcript};
use rune::Tx;

use crate::app::{AGENT_HOVER, CODE_WRAP};
use crate::{
    App, Route, Source, agent_rows, background, copied, diagram, disclosure, jump, line_reveal,
    send_failed, subagents, working,
};

/// Per-code-block soft-wrap overrides paired with per-session monotonic versions so toggling
/// Wrap in Session B produces zero hash changes in Session A's `timeline_fx_stamp`, plus a
/// per-row-prefix index (`(hash_sum, total_count, unwrap_count)`) for O(1) row stamp lookups.
#[derive(Default)]
pub(crate) struct CodeWrapState {
    pub(super) overrides: HashMap<String, bool>,
    key_sessions: rustc_hash::FxHashMap<String, String>,
    session_vers: rustc_hash::FxHashMap<String, u64>,
    by_row: rustc_hash::FxHashMap<String, (u64, u32, u32)>,
    fallback: u64,
}

impl CodeWrapState {
    pub(super) fn get(&self, key: &str) -> Option<bool> { self.overrides.get(key).copied() }

    pub(super) fn set(&mut self, session: Option<&str>, key: String, value: Option<bool>) -> bool {
        let sid_opt = session.filter(|s| !s.is_empty());
        let old = self.overrides.get(&key).copied();
        let changed = old != value;
        match value {
            Some(v) => {
                match sid_opt {
                    Some(sid) => { self.key_sessions.insert(key.clone(), sid.to_owned()); }
                    None => { self.key_sessions.remove(&key); }
                }
                if changed {
                    self.update_row_index(&key, old, Some(v));
                    self.overrides.insert(key, v);
                }
            }
            None => {
                self.key_sessions.remove(&key);
                if changed {
                    self.update_row_index(&key, old, None);
                    self.overrides.remove(&key);
                }
            }
        }
        if changed {
            match sid_opt {
                Some(sid) => if let Some(v) = self.session_vers.get_mut(sid) {
                    *v = v.wrapping_add(1);
                } else {
                    self.session_vers.insert(sid.to_owned(), 1);
                },
                None => self.fallback = self.fallback.wrapping_add(1),
            }
        }
        changed
    }

    fn update_row_index(&mut self, key: &str, old: Option<bool>, new: Option<bool>) {
        if old == new { return; }
        let old_h = old.map_or(0, |v| session_view::code_wrap_entry_hash(key, v));
        let new_h = new.map_or(0, |v| session_view::code_wrap_entry_hash(key, v));
        session_view::for_each_code_wrap_row(key, |row| match (old, new) {
            (None, Some(v)) => if let Some(e) = self.by_row.get_mut(row) {
                e.0 = e.0.wrapping_add(new_h); e.1 = e.1.saturating_add(1); e.2 = e.2.saturating_add(u32::from(!v));
            } else {
                self.by_row.insert(row.to_owned(), (new_h, 1, u32::from(!v)));
            },
            (Some(_), Some(nv)) => if let Some(e) = self.by_row.get_mut(row) {
                e.0 = e.0.wrapping_add(new_h.wrapping_sub(old_h));
                e.2 = if nv { e.2.saturating_sub(1) } else { e.2.saturating_add(1) };
            },
            (Some(ov), None) => {
                let drop_row = self.by_row.get_mut(row).is_some_and(|e| {
                    if e.1 <= 1 { return true; }
                    e.0 = e.0.wrapping_sub(old_h); e.1 -= 1; e.2 = e.2.saturating_sub(u32::from(!ov));
                    false
                });
                if drop_row { self.by_row.remove(row); }
            }
            (None, None) => {}
        });
    }

    #[inline]
    pub(super) fn row_info(&self, row_key: &str) -> (u64, bool) {
        if self.by_row.is_empty() { return (0, false); }
        self.by_row.get(row_key).map_or((0, false), |&(stamp, _, unwrapped)| (stamp, unwrapped > 0))
    }

    #[inline]
    pub(crate) fn session_stamp(&self, session: &str) -> u64 {
        let sv = self.session_vers.get(session).copied().unwrap_or(0);
        if self.fallback == 0 {
            sv
        } else {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut h = DefaultHasher::new();
            (sv, self.fallback).hash(&mut h);
            h.finish()
        }
    }

    /// Untracked pre-check whether any closed session's wrap overrides, version counters, or
    /// oversized map slack can be reclaimed.
    pub(crate) fn has_prunable_sessions(&self, keep: impl Fn(&str) -> bool) -> bool {
        let has_slack = |len: usize, cap: usize| (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2);
        self.session_vers.keys().any(|sid| !keep(sid))
            || self.key_sessions.values().any(|sid| !keep(sid))
            || has_slack(self.overrides.len(), self.overrides.capacity())
            || has_slack(self.key_sessions.len(), self.key_sessions.capacity())
            || has_slack(self.session_vers.len(), self.session_vers.capacity())
            || has_slack(self.by_row.len(), self.by_row.capacity())
    }

    /// Retains wrap overrides and per-session version stamps belonging to `keep` sessions.
    pub(crate) fn retain_sessions(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        let before = self.overrides.len() + self.key_sessions.len() + self.session_vers.len();
        self.session_vers.retain(|sid, _| keep(sid));
        let mut drop_keys = Vec::new();
        self.key_sessions.retain(|k, sid| if keep(sid) { true } else { drop_keys.push(k.clone()); false });
        for k in drop_keys {
            if let Some(old) = self.overrides.remove(&k) { self.update_row_index(&k, Some(old), None); }
        }
        shrink_code_wrap_map(&mut self.overrides);
        shrink_code_wrap_map(&mut self.key_sessions);
        shrink_code_wrap_map(&mut self.session_vers);
        shrink_code_wrap_map(&mut self.by_row);
        self.overrides.len() + self.key_sessions.len() + self.session_vers.len() != before
    }

    /// Drops wrap overrides and version counter for closed session `sid`.
    pub(crate) fn forget_session(&mut self, sid: &str) -> bool { self.retain_sessions(|id| id != sid) }

    /// Approximate heap bytes retained by `CodeWrapState` maps and keys.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let table = |cap: usize, v: usize| cap.saturating_mul(size_of::<String>() + v + 1);
        let mut total = table(self.overrides.capacity(), size_of::<bool>())
            .saturating_add(table(self.key_sessions.capacity(), size_of::<String>()))
            .saturating_add(table(self.session_vers.capacity(), size_of::<u64>()))
            .saturating_add(table(self.by_row.capacity(), size_of::<(u64, u32, u32)>()));
        for k in self.overrides.keys().chain(self.session_vers.keys()).chain(self.by_row.keys()) {
            total = total.saturating_add(k.capacity());
        }
        for (k, v) in &self.key_sessions {
            total = total.saturating_add(k.capacity()).saturating_add(v.capacity());
        }
        total
    }
}

fn shrink_code_wrap_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(map: &mut HashMap<K, V, S>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
        }
    } else if map.capacity() > map.len().max(16).saturating_mul(2) {
        let len = map.len();
        map.shrink_to(len);
    }
}

#[inline]
pub(super) fn active_session_id(app: &App) -> Option<&str> {
    match rune::Tracked::untracked(&app.route) {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    }
}

#[inline]
pub(super) fn active_displayed_session(app: &App) -> Option<&str> {
    let _paused = rune::tracked::Paused::new();
    match rune::Tracked::untracked(&app.route) {
        Route::Session { id, .. } => Some(app.displayed_session(id).unwrap_or(id.as_str())),
        _ => None,
    }
}

#[inline]
pub(super) fn for_each_tracked_session(app: &App, mut f: impl FnMut(&str)) {
    let transcripts = rune::Tracked::untracked(&app.transcripts);
    let running = rune::Tracked::untracked(&app.running);
    for id in transcripts.keys().chain(running.iter()) {
        f(id);
    }
}

#[inline]
pub(super) fn is_session_live(app: &App, session: &str) -> bool {
    let _paused = rune::tracked::Paused::new();
    app.timeline_live(session)
}

#[inline]
pub(super) fn is_session_executing(app: &App, session: &str) -> bool {
    let _paused = rune::tracked::Paused::new();
    app.session_executing(session)
}

#[inline]
pub(super) fn working_label_for(app: &App, session: &str) -> Option<&'static str> {
    rune::Tracked::untracked(&app.queue.starts).status(session)
}

#[inline]
pub(super) fn is_session_stopped(app: &App, session: &str) -> bool {
    rune::Tracked::untracked(&app.stops).has(session)
}

pub(super) fn run_state(app: &App, session: &str) -> session_view::run_state::SessionRunState {
    use session_view::run_state::{SessionRunState, derive};
    let _paused = rune::tracked::Paused::new();
    // Liveness and stops each have one owner here (`App::timeline_live`, `Stops`);
    // this is where the tail reads them together.
    match derive(app, session) {
        SessionRunState::Interrupted if rune::Tracked::untracked(&app.stops).pending(session) => {
            SessionRunState::Stopping
        }
        run => run,
    }
}

pub(super) fn session_waiting(app: &App, session: &str) -> Option<session_view::working::Waiting> {
    let _paused = rune::tracked::Paused::new();
    let family = app.pending_for(session);
    if family
        .iter()
        .any(|p| matches!(p, opencode_kit::model::Pending::Permission { .. }))
    {
        return Some(session_view::working::Waiting::Approval);
    }
    if family
        .iter()
        .any(|p| matches!(p, opencode_kit::model::Pending::Form { .. }))
    {
        return Some(session_view::working::Waiting::Answer);
    }
    None
}

#[inline]
pub(super) fn expanded(app: &App) -> &disclosure::Disclosures {
    rune::Tracked::untracked(&app.timeline_fx.expanded)
}

#[inline]
pub(super) fn copied_state(app: &App) -> &copied::Copied {
    rune::Tracked::untracked(&app.timeline_fx.copied)
}

#[inline]
pub(super) fn working_state(app: &App) -> &working::Working {
    rune::Tracked::untracked(&app.timeline_fx.working)
}

#[inline]
pub(super) fn diagrams(app: &App) -> &diagram::Diagrams {
    rune::Tracked::untracked(&app.timeline_fx.diagram)
}

#[inline]
pub(super) fn media_store(app: &App) -> &session_view::images::MediaStore {
    rune::Tracked::untracked(&app.composer_ext.attach.store)
}

#[inline]
pub(super) fn line_hold(app: &App) -> &line_reveal::Hold {
    rune::Tracked::untracked(&app.timeline_fx.line_hold)
}

#[inline]
pub(super) fn ends(app: &App) -> &jump::Ends {
    rune::Tracked::untracked(&app.timeline_fx.ends)
}

#[inline]
pub(super) fn code_wrap_overrides(app: &App) -> Option<&HashMap<String, bool>> {
    Some(&app.kernel.slots.untracked(&CODE_WRAP).overrides)
}

#[inline]
pub(super) fn turn_diff<'a>(app: &'a App, session: &str, from: &str) -> session_view::turn_diff::State<'a> {
    rune::Tracked::untracked(&app.turn_diffs).view(session, from)
}

#[inline]
pub(super) fn can_switch_model(app: &App) -> bool {
    let Route::Session { id, .. } = rune::Tracked::untracked(&app.route) else {
        return true;
    };
    app.session_untracked(id).is_none_or(|i| i.parent.is_none())
}

#[inline]
pub(super) fn tool_row_action_version(app: &App, id: &str) -> u64 {
    let _paused = rune::tracked::Paused::new();
    u64::from(app.tool_step_showing(id))
}

#[inline]
pub(super) fn resolve_subagent<'a>(
    app: &'a App,
    parent: &str,
    target: session_view::activity::events::SubagentTarget<'a>,
) -> Option<&'a str> {
    let _paused = rune::tracked::Paused::new();
    if let session_view::activity::events::SubagentTarget::Unconfirmed(id) = target
        && crate::session_state::is_missing(app, id)
    {
        return None;
    }
    subagents::resolve_target(app, parent, target)
}

#[inline]
pub(super) fn subagent_run(
    app: &App,
    parent: &str,
    call: &str,
    child: Option<&str>,
    status: &opencode_kit::model::ToolStatus,
) -> agent_rows::Run {
    let _paused = rune::tracked::Paused::new();
    app.agent_run(parent, call, child, status)
}

#[inline]
pub(super) fn subagent_waiting(app: &App, child: &str) -> bool {
    let _paused = rune::tracked::Paused::new();
    rune::Tracked::untracked(&app.pending)
        .iter()
        .any(|p| app.descends(p.session(), child))
}

pub(super) fn shell_running(app: &App, shell: &str) -> bool {
    use opencode_feature_subagents::SubagentsHost;
    let _paused = rune::tracked::Paused::new();
    let shells = app.kernel.slots.untracked(&crate::subagents::SHELLS);
    let scope = SubagentsHost::server_scope(app);
    shells.running_in(scope, |a, b| SubagentsHost::same_server_scope(app, a, b)).any(|sh| sh.id == shell)
        || session_view::TimelineHost::shell_job_running(app, shell)
}

#[inline]
pub(super) fn subagent_hover(app: &App) -> Option<&str> {
    let active = active_displayed_session(app);
    app.kernel
        .slots
        .untracked(&AGENT_HOVER)
        .as_ref()
        .filter(|(sid, _)| sid.is_empty() || active == Some(sid.as_str()))
        .map(|(_, call)| call.as_str())
}

#[inline]
pub(super) fn session_ref(app: &App, id: &str) -> Option<session_view::session_chips::SessionRef> {
    let _paused = rune::tracked::Paused::new();
    app.session_ref_of(id)
}

#[inline]
pub(super) fn loading_error<'a>(app: &'a App, session: &str) -> Option<&'a str> {
    rune::Tracked::untracked(&app.opening)
        .as_ref()
        .filter(|o| o.id == session)
        .and_then(|o| o.error())
}

#[inline]
pub(super) fn partial_output<'a>(app: &'a App, session: &str) -> Option<&'a str> {
    rune::Tracked::untracked(&app.opening)
        .as_ref()
        .filter(|o| o.id == session)
        .and_then(|o| o.partial())
}

#[inline]
pub(super) fn loading_older(app: &App, session: &str) -> bool {
    rune::Tracked::untracked(&app.pages).loading_older(session)
}

pub(super) fn more_above(app: &App, session: &str) -> bool {
    // The boot record's preview of a longer session: its older messages land above it once
    // its server answers, so it is drawn as it will stand under them from the first frame.
    // Read `pages`, `transcripts`, and `launch` untracked so unrelated background session deltas
    // never subscribe `timeline-fade` or `VirtualList::row_reads` to global cells; `session_body`
    // stamps `more_above(shown)` directly into `fade_inputs`.
    rune::Tracked::untracked(&app.pages).more_above(session)
        || rune::Tracked::untracked(&app.transcripts)
            .get(session)
            .is_some_and(opencode_kit::model::Transcript::has_cold)
        || rune::Tracked::untracked(&app.launch)
            .cold_transcripts
            .get(session)
            .copied()
            .unwrap_or(false)
}

#[inline]
pub(super) fn find_row_version(app: &App, row_key: &str) -> u64 {
    app.kernel.slots.untracked(&crate::find::FIND).row_version(row_key)
}

#[inline]
pub(super) fn find_text_highlights(app: &App, p: &crate::palette::Pal, row_key: &str) -> Vec<rune::TextHighlight> {
    app.kernel.slots.untracked(&crate::find::FIND).text_highlights(p, row_key)
}

#[inline]
pub(super) fn find_markdown_highlights<'a>(
    app: &'a App,
    p: &crate::palette::Pal,
    row_key: &str,
) -> Vec<(&'a [std::ops::Range<usize>], rune_kit::Highlight)> {
    app.kernel.slots.untracked(&crate::find::FIND).markdown_highlights(p, row_key)
}

#[inline]
pub(super) fn find_row_hits<'a>(
    app: &'a App,
    row_key: &str,
) -> Option<(&'a [Vec<std::ops::Range<usize>>], Option<usize>)> {
    app.kernel.slots.untracked(&crate::find::FIND).row_hits(row_key)
}

#[inline]
pub(super) fn user_menu_open_on(app: &App, id: &str) -> bool {
    app.kernel.slots.untracked(&crate::rewind::REWIND).menu_open_on(id)
}

#[inline]
pub(super) fn quote_more_open(app: &App, id: &str) -> bool {
    crate::quote::is_more_open(app, id)
}

#[inline]
pub(super) fn user_status_version(app: &App, id: &str) -> u64 {
    let _paused = rune::tracked::Paused::new();
    send_failed::footer_version(app, id)
}

#[inline]
pub(super) fn inbox_for<'a>(app: &'a App, session: &str) -> Option<&'a Inbox> {
    let _paused = rune::tracked::Paused::new();
    App::inbox_for(app, session)
}

#[inline]
pub(super) fn queued_compaction<'a>(app: &'a App, session: &str) -> Option<&'a str> {
    rune::Tracked::untracked(&app.inboxes)
        .get(session)
        .and_then(|i| i.compaction.as_deref())
}

#[inline]
pub(super) fn turn_tail_extra_version<'a>(app: &'a App, session: &str) -> Option<(&'a str, u64)> {
    let _paused = rune::tracked::Paused::new();
    background::hint_version(app, session)
}

#[inline]
pub(super) fn secret_form_pending(
    app: &App,
    call_id: &str,
    name: &str,
) -> Option<session_view::dock::secret::PendingSecretForm> {
    let _paused = rune::tracked::Paused::new();
    app.pending_secret_form(call_id, name)
}

#[inline]
pub(super) fn secret_draft<'a>(app: &'a App, form_id: &str) -> Option<&'a session_view::dock::secret::Draft> {
    app.kernel.slots.untracked(&crate::question::QUESTION).secret.get(form_id)
}

#[inline]
pub(super) fn code_links(
    app: &App,
    session: &str,
    body: &str,
    live: bool,
) -> Option<Rc<HashMap<String, Option<String>>>> {
    let _paused = rune::tracked::Paused::new();
    app.reply_code_links(session, body, live)
}

#[inline]
pub(super) fn code_links_version(app: &App, session: &str) -> u64 {
    let sid = if session.is_empty() { active_session_id(app) } else { Some(session) };
    sid.zip(crate::files::split::ready_module(app)).map_or(0, |(sid, m)| (m.reply_versions)(app, sid).0.wrapping_add(1))
}

pub(super) fn composer_rim_card(app: &App) -> bool {
    let Route::Session { id, .. } = rune::Tracked::untracked(&app.route) else {
        return false;
    };
    let _paused = rune::tracked::Paused::new();
    if app.session_untracked(id).is_some_and(|i| i.parent.is_some())
        || crate::location_missing::replaces_composer(app)
        || session_view::dock::bare(app)
    {
        return false;
    }
    let has_queued = rune::Tracked::untracked(&app.inboxes)
        .get(id)
        .is_some_and(|i| i.queued().next().is_some());
    let has_ops = app.kernel.slots.untracked(&crate::queue::QUEUE_OPS).has(app, id);
    !((has_queued || has_ops) && !crate::queue::rows(app, id).is_empty())
        && !crate::go_limit::shown_for(app, id)
}

pub(super) fn script_file_fallback<'a>(
    app: &'a App,
    session: &str,
    msg: &str,
    path: &str,
    request_load: bool,
) -> session_view::ScriptFileFallback<'a> {
    use session_view::ScriptFileFallback;

    let dir = app.session_untracked(session).map(|i| i.directory.as_str());
    let turn_diffs = rune::Tracked::untracked(&app.turn_diffs);
    if !msg.is_empty()
        && turn_diffs.has_ready_for(session)
        && let Some(t) = rune::Tracked::untracked(&app.transcripts).get(session)
        && let Some(from) = turn_prompt_for_msg(t, msg)
        && let Some(tf) = turn_diffs.file_in_turn(session, from, path, dir)
    {
        return ScriptFileFallback::Diff(tf);
    }

    let Some(key) = script_doc_path(path, dir) else {
        return ScriptFileFallback::Failed;
    };
    if let Some(m) = crate::files::split::ready_module(app) {
        return (m.script_file_fallback)(app, session, dir, &key, request_load);
    }
    if request_load && can_auto_read_script_file(app, dir, &key) {
        crate::files::split::request_load_from_render(app, false);
        return ScriptFileFallback::Loading;
    }
    ScriptFileFallback::Unloaded
}

pub(crate) fn script_file_fallback_impl<'a>(app: &'a App, session: &str, dir: Option<&str>, key: &str, request_load: bool) -> session_view::ScriptFileFallback<'a> {
    use opencode_code_view::Content;
    use session_view::ScriptFileFallback;
    let pane = app.kernel.slots.untracked(&crate::files::FILES);
    let origin = script_origin(app);
    let ws = pane.sessions.get(session).filter(|ws| crate::files::ops::script_binding_matches(ws, origin, dir));
    if ws.is_some() && pane.reads.running(session, key) { return ScriptFileFallback::Loading; }
    if let Some(ws) = ws && let Some(doc) = ws.docs.get(key) {
        return match doc.content() {
            Content::Text { .. } => { if request_load { pane.pin_script_doc(session, key); } ScriptFileFallback::Text(doc.text()) }
            Content::Binary { size } => {
                if request_load { pane.pin_script_doc(session, key); }
                if ws.pdfs.contains_key(key) { ScriptFileFallback::Pdf }
                else if ws.images.contains_key(key) || ws.has_evicted_image(key) || crate::files::image::is_image(key) { ScriptFileFallback::Image }
                else { ScriptFileFallback::Binary(*size) }
            }
            Content::Missing => ScriptFileFallback::Missing,
            Content::Failed { .. } => ScriptFileFallback::Failed,
            Content::Loading if request_load && can_auto_read_script_file(app, dir, key) => { pane.queue_script_read(session, key.to_owned(), origin, dir.unwrap_or("")); ScriptFileFallback::Loading }
            Content::Loading => ScriptFileFallback::Unloaded,
        };
    }
    if request_load && can_auto_read_script_file(app, dir, key) {
        pane.queue_script_read(session, key.to_owned(), origin, dir.unwrap_or(""));
        return ScriptFileFallback::Loading;
    }
    ScriptFileFallback::Unloaded
}

pub(super) fn script_file_version(app: &App, session: &str) -> u64 {
    let need = rune::Tracked::untracked(&app.settings).timeline_detail.expanded(session_view::detail::Category::Edit)
        || rune::Tracked::untracked(&app.timeline_fx.expanded).any_script_file_active();
    let docs = crate::files::split::ready_module(app).map_or_else(|| crate::files::split::split_version(app), |m| (m.script_file_version)(app, session, need));
    docs.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ rune::Tracked::untracked(&app.turn_diffs).ready_stamp(session)
}

pub(crate) fn script_file_version_impl(app: &App, session: &str, need: bool) -> u64 {
    let f = app.kernel.slots.untracked(&crate::files::FILES);
    if need { f.docs_version(session) } else { f.clear_script_pins(session); 0 }
}

pub(super) fn load_script_file(app: &mut App, session: &str, path: &str) {
    let dir = app.session_untracked(session).map(|i| i.directory.as_str().to_owned());
    let Some(key) = script_doc_path(path, dir.as_deref()) else { return };
    crate::files::split::load_script_file(app, session, dir.as_deref(), &key);
}

pub(crate) fn load_script_file_impl(app: &mut App, session: &str, dir: Option<&str>, key: &str) {
    if matches!(*rune::Tracked::untracked(&app.source), Source::Live { .. }) {
        let force = app.kernel.slots.untracked(&crate::files::FILES).sessions.get(session)
            .filter(|w| crate::files::ops::script_binding_matches(w, script_origin(app), dir))
            .and_then(|w| w.docs.get(key))
            .is_some_and(|d| d.content().is_missing() || d.content().is_failed());
        crate::files::read_script_file(app, session, key, force);
    } else {
        app.ensure_file_loaded(session, key);
    }
}

pub(super) fn unpin_script_file(app: &mut App, session: &str, path: &str) {
    let dir = app.session_untracked(session).map(|i| i.directory.as_str());
    let Some(key) = script_doc_path(path, dir) else { return };
    if !has_open_script_disclosure(app, session, dir, &key) && let Some(m) = crate::files::split::ready_module(app) {
        (m.script_file_unpin)(app, session, &key);
    }
}

pub(crate) fn unpin_script_file_impl(app: &App, session: &str, key: &str) {
    app.kernel.slots.untracked(&crate::files::FILES).unpin_script_doc(session, key);
}

pub(super) fn open_script_file(app: &mut App, session: &str, path: &str, tx: &mut Tx) {
    let dir = app.session_untracked(session).map(|i| i.directory.as_str());
    let Some(key) = script_doc_path(path, dir) else { return };
    app.open_workspace_file_viewer(session, &key, false, None, true, tx);
}

/// Returns the first user prompt of the run containing `msg` (matching `TurnDiffs`'s storage key
/// so mid-run steers still resolve the run's ready diff).
fn turn_prompt_for_msg<'a>(t: &'a Transcript, msg: &str) -> Option<&'a str> {
    let pos = t.messages.iter().position(|m| m.id() == msg)?;
    let run_begin = t.messages[..pos]
        .iter()
        .rposition(|m| {
            matches!(
                m,
                opencode_kit::model::Message::Notice(n)
                    if matches!(n.kind, opencode_kit::model::NoticeKind::Idle(_))
            )
        })
        .map_or(0, |i| i + 1);
    t.messages[run_begin..pos].iter().find_map(|m| match m {
        opencode_kit::model::Message::User { id, .. } => Some(id.as_str()),
        _ => None,
    })
}

/// Normalizes a script-reported file path into the exact `SessionFiles::docs` key used by
/// `opencode-feature-files` for both workspace-relative files and outside absolute paths.
fn script_doc_path(path: &str, directory: Option<&str>) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || browser_policy::is_raw_unc_href(trimmed) {
        return None;
    }
    if crate::files::data::is_virtual(trimmed) {
        let key = crate::files::data::document_path(trimmed);
        return (!key.is_empty()).then_some(key);
    }
    if opencode_kit::path::is_absolute(trimmed) {
        if let Some(dir) = directory.filter(|d| !d.is_empty())
            && let Some(rel) = crate::files::data::relative_path(trimmed, dir)
        {
            return Some(rel);
        }
        let key = crate::files::data::document_path(trimmed);
        return (!key.is_empty()).then_some(key);
    }
    let fwd = trimmed.replace('\\', "/");
    let rel = crate::files::data::normalize_path(fwd.trim_start_matches("./"));
    (!rel.is_empty()).then_some(rel)
}

fn script_origin(app: &App) -> Option<&str> {
    match rune::Tracked::untracked(&app.source) {
        Source::Live { server, .. } => Some(server.base.as_str()),
        Source::Fixture => None,
    }
}

fn can_auto_read_script_file(app: &App, dir: Option<&str>, key: &str) -> bool {
    match &*rune::Tracked::untracked(&app.source) {
        Source::Live { .. } => dir.is_some_and(|d| {
            !d.is_empty() || (!crate::files::data::is_virtual(key) && opencode_kit::path::is_absolute(key))
        }),
        Source::Fixture => !rune::Tracked::untracked(&app.fixture_run.fixture).is_null(),
    }
}

fn script_change_in_transcript(t: &Transcript, change: &str) -> bool {
    t.messages.iter().any(|m| {
        let a: &opencode_kit::model::Assistant = match m {
            opencode_kit::model::Message::Assistant(a) => a,
            opencode_kit::model::Message::Note { step, .. } => step,
            _ => return false,
        };
        let Some(rest) = change.strip_prefix(a.id.as_str()).and_then(|r| r.strip_prefix('-')) else {
            return false;
        };
        a.parts.iter().any(|p| {
            matches!(
                p,
                opencode_kit::model::Part::Tool(tp)
                    if rest.strip_prefix(&*tp.id).is_some_and(|tail| tail.starts_with("-file-"))
            )
        })
    })
}

/// True when any currently open script file disclosure in `session` still references `key`.
fn has_open_script_disclosure(app: &App, session: &str, dir: Option<&str>, key: &str) -> bool {
    let Some(t) = rune::Tracked::untracked(&app.transcripts).get(session) else {
        return false;
    };
    let expanded = rune::Tracked::untracked(&app.timeline_fx.expanded);
    if expanded.iter().any(|k| {
        let Some((change, shown)) = k.strip_prefix("tool:").and_then(|r| r.split_once("/file:")) else {
            return false;
        };
        change.contains("-file-")
            && script_doc_path(shown, dir).as_deref() == Some(key)
            && script_change_in_transcript(t, change)
    }) {
        return true;
    }
    if !rune::Tracked::untracked(&app.settings)
        .timeline_detail
        .expanded(session_view::detail::Category::Edit)
    {
        return false;
    }
    let mut run_discs: Vec<(&str, String, bool)> = Vec::new();
    let flush = |run: &mut Vec<(&str, String, bool)>| {
        run.drain(..).any(|(_, disc, has_lazy)| {
            has_lazy && expanded.get(&disc).is_none_or(session_view::disclosure::Disclosure::is_open)
        })
    };
    for m in &t.messages {
        let a: &opencode_kit::model::Assistant = match m {
            opencode_kit::model::Message::Assistant(a) => a,
            opencode_kit::model::Message::Note { step, .. } => step,
            _ => {
                if flush(&mut run_discs) {
                    return true;
                }
                continue;
            }
        };
        for p in &a.parts {
            let opencode_kit::model::Part::Tool(tp) = p else {
                if flush(&mut run_discs) {
                    return true;
                }
                continue;
            };
            let mut had_change = false;
            for (raw_index, file) in session_view::activity::rules::script_change_summaries(
                tp.name.as_str(),
                &tp.status,
                tp.payload.summary(),
            ) {
                had_change = true;
                let expandable = file.is_card()
                    || file.status != Some(opencode_kit::model::FileChangeStatus::Deleted);
                if expandable && script_doc_path(&file.file, dir).as_deref() == Some(key) {
                    let is_lazy = !file.is_card();
                    match run_discs.iter_mut().find(|entry| entry.0 == &*file.file) {
                        Some((_, _, has_lazy)) => *has_lazy |= is_lazy,
                        None => {
                            let shown = session_view::tools::relative(&file.file, dir);
                            let disc = session_view::tools::sub_key(
                                &session_view::tools::script::change_id(&a.id, &tp.id, raw_index),
                                format!("file:{shown}"),
                            );
                            run_discs.push((&file.file, disc, is_lazy));
                        }
                    }
                }
            }
            if (!had_change || tp.payload.summary().has_clean_output()) && flush(&mut run_discs) {
                return true;
            }
        }
    }
    flush(&mut run_discs)
}
//! Desktop host adapter for `opencode-feature-subagents` (`features/subagents`).
//!
//! `SHELLS`, `WORKING_JOBS`, `ACTIVITY_CLOCK`, and `SUBAGENT_FAILURES` stay registered eagerly in
//! `main.wasm` so unmodified callers reading them via `StateSlots::get` / `untracked` / `version`
//! keep working without churn. `CAPSULE_FILL`/`CAPSULE_RING`, `activity`, `chip` (routed through
//! `chip_with_knobs`), and trivial synchronous `App` predicates stay in `main.wasm` without forming
//! a `dyn SubagentsHost` vtable. The activity popover, shell/job polling and wire requests, failure
//! mark ingestion, reply status bar, and `dyn SubagentsHost` vtable construction sit behind
//! `#[rune::split("subagents")]` in [`split`].

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod jump_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod reveal_split;
#[cfg(target_arch = "wasm32")]
mod shells_split;
mod split;

use std::cell::Cell;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

pub use opencode_feature_subagents::activity;
use opencode_feature_subagents::shells::PollChange;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_subagents::execute_request;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_subagents::{JobListReply, SubagentReply, SubagentRequest};
use opencode_feature_subagents::{
    Running, Shells, SubagentFailures, SubagentJob, SubagentModel, SubagentsHost, apply_reply,
};
use opencode_kernel::{CommandEntry, EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{JobInfo, JobKind, JobTracker, SessionInfo, Transcript};
use opencode_kit::servers::ServerKey;
use rune::{El, Tracked, Tx};
use rune_knobs::Knobs;
use session_view::activity::events::SubagentTarget;
use session_view::palette::Pal;

use crate::jobs::Apply;
use crate::keymap::Bind;
use crate::{App, Route, Source};

pub(crate) static SHELLS: Slot<Shells> = Slot::new();
/// List views subscribe here instead of following shell output and job progress.
pub(crate) static WORKING_JOBS: Slot<u64> = Slot::new();
/// Whole-second elapsed-time clock for the open activity panel, isolated from [`SHELLS`] so
/// 1-second ticks dirty only the open activity overlay, never the timeline or capsule (`ours.md` §3.2).
pub(crate) static ACTIVITY_CLOCK: Slot<Option<i64>> = Slot::new();
/// Per-server sessions whose latest live step failed or is waiting to retry over SSE, isolated
/// from [`SHELLS`] so only the open activity panel subscribes to it.
pub(crate) static SUBAGENT_FAILURES: Slot<SubagentFailures> = Slot::new();

#[derive(Clone, Copy, PartialEq, Eq)]
struct PollStamp {
    shells: u64, route: u64, running: (u64, u64), sessions_lineage: (u64, u64), running_started: u64,
    active_transcript: (u64, u64), expanded: u64, settings: u64, checkout: u64, source: (u64, u64), agent_rows: u64, visible: bool,
}

/// Pure-integer raw version guard covering every input to [`PollStamp`], allowing steady frames
/// to short-circuit in O(1) with zero map lookups, TLS borrows, or session scans.
#[derive(Clone, Copy, PartialEq, Eq)]
struct QuickStamp {
    shells: u64, route: u64, running: (u64, u64), sessions: (u64, u64), active_transcript: (u64, u64),
    expanded: u64, settings: u64, checkout: u64, source: (u64, u64), agent_rows: u64, visible: bool,
}

#[derive(Clone, Copy)]
struct CachedPollStamp { quick: QuickStamp, sessions_structural: (u64, u64), resolved: PollStamp }

#[derive(Default)]
struct PollStampCell(Cell<Option<CachedPollStamp>>);

static POLL_STAMP: Slot<PollStampCell> = Slot::new();

fn server_scope_of(s: &App) -> &str {
    if s.live() { crate::servers::runtime::active(s).as_str() } else { "" }
}

/// Order-independent stamp of `(created, idle, busy)` for currently running sessions and running
/// background jobs' ancestor chains (`App::run_started` reads `created` and `idle`); returns `0`
/// in O(1) when nothing runs.
fn running_started_stamp(s: &App) -> u64 {
    let running = Tracked::untracked(&s.running);
    let tracker = s.kernel.slots.untracked(&SHELLS).jobs.get(server_scope_of(s));
    if running.is_empty() && !tracker.is_some_and(|t| t.running().next().is_some()) { return 0; }
    let mut sum = 0u64;
    let mut add = |sid: &str| {
        let mut h = rustc_hash::FxHasher::default();
        sid.hash(&mut h);
        if let Some(info) = s.session_untracked(sid) { (info.created, info.idle, info.busy).hash(&mut h); }
        sum = sum.wrapping_add(h.finish());
    };
    for sid in running { add(sid); }
    if let Some(tracker) = tracker {
        for job in tracker.running() {
            for anc in s.ancestors(job.owner()).take(32) { add(anc); }
        }
    }
    sum
}

fn quick_stamp(s: &App, visible: bool) -> QuickStamp {
    let slots = &s.kernel.slots;
    // `shells::poll` and `shells::sync_capsule` read only the active session's tool/step parts
    // (`task`/`subagent`/`shell`/`execute`), never `Part::Text`/`Part::Reasoning` streaming deltas
    // or other sessions' transcripts.
    let t_cell = Tracked::id(&s.transcripts);
    let active_transcript = match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => (t_cell, s.own_transcript_summary_version(id)),
        _ => (t_cell, 0),
    };
    QuickStamp {
        shells: slots.version(&SHELLS), route: Tracked::version(&s.route),
        running: (Tracked::id(&s.running), Tracked::version(&s.running)),
        sessions: (Tracked::id(&s.sessions), Tracked::version(&s.sessions)),
        active_transcript, expanded: Tracked::version(&s.timeline_fx.expanded),
        settings: Tracked::version(&s.settings), checkout: s.checkout.version(),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        agent_rows: slots.version(&crate::agent_rows::AGENT_ROWS), visible,
    }
}

/// Refines [`QuickStamp`] into [`PollStamp`], reusing cached sub-stamps whose raw inputs did
/// not move (so streaming text deltas and pure `.cost` updates skip session/job scans).
fn resolve_poll_stamp(s: &App, quick: QuickStamp, prev: Option<CachedPollStamp>) -> CachedPollStamp {
    let sessions_structural = match prev {
        Some(p) if p.quick.sessions == quick.sessions => p.sessions_structural,
        _ => crate::session_cost::sessions_structural_version(s),
    };
    let (sessions_lineage, running_started) = match prev {
        Some(p) if p.sessions_structural == sessions_structural && p.quick.running == quick.running
            && p.quick.shells == quick.shells && p.quick.checkout == quick.checkout && p.quick.source == quick.source =>
            (p.resolved.sessions_lineage, p.resolved.running_started),
        _ => (crate::session_cost::sessions_lineage_version(s), running_started_stamp(s)),
    };
    let resolved = PollStamp {
        shells: quick.shells, route: quick.route, running: quick.running, sessions_lineage, running_started,
        active_transcript: quick.active_transcript, expanded: quick.expanded, settings: quick.settings,
        checkout: quick.checkout, source: quick.source, agent_rows: quick.agent_rows, visible: quick.visible,
    };
    CachedPollStamp { quick, sessions_structural, resolved }
}

/// Shared composer pill shell, routed through `chip_with_knobs` so callers stay in `main.wasm`
/// without materializing the `dyn SubagentsHost` vtable.
pub fn chip(host: &App, p: &Pal, key: &str, label: String, open: bool) -> El {
    opencode_feature_subagents::chip_with_knobs(&host.diag.knobs, p, key, label, open)
}

pub(crate) fn fallback_visual_tag(s: &App, id: &str) -> u8 {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _unused = (s, id); 0 }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if split::ready_module(s).is_some() { shells_split::visual_tag(s, id) } else { split::lazy::fallback_visual_tag(s, id) }
}

pub fn counts(s: &App, id: &str) -> (usize, usize, usize) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().counts)(s, id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) { let c = (m.counts)(s, id); if c == (0, 0, 0) && shells_split::has_pending_for(s, id) { shells_split::ANCHOR_SENTINEL } else { c } } else { split::lazy::fallback_counts(s, id) }
}

pub fn has_capsule(s: &App, id: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().has_capsule)(s, id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) { (m.has_capsule)(s, id) || shells_split::has_pending_for(s, id) }
    else { split::lazy::fallback_counts(s, id) != (0, 0, 0) }
}

pub fn capsule(s: &App, p: &Pal, id: &str) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().capsule)(s, p, id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) { (m.capsule)(s, p, id).or_else(|| shells_split::anchor_capsule(s, p, id)) } else { split::lazy::fallback_capsule(s, p, id) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_known_child_unloaded(s: &App, parent: &str, child: &str) -> bool {
    use opencode_kit::model::{Message, NoticeKind, Part};
    if let Some(info) = s.session_untracked(child) {
        if info.parent.as_deref() != Some(parent) { return false; }
        if info.created > 0 || info.updated > 0 || server_scope_of(s).is_empty() { return true; }
    }
    let Some(t) = Tracked::untracked(&s.transcripts).get(parent) else { return false };
    let has_tool = |parts: &[Part]| parts.iter().any(|p| {
        matches!(p, Part::Tool(tool) if matches!(tool.name.as_str(), "task" | "subagent")
            && tool.payload.summary().meta_session_id() == Some(child))
    });
    t.messages.iter().any(|m| match m {
        Message::Assistant(a) => has_tool(&a.parts),
        Message::Note { step, .. } => has_tool(&step.parts),
        Message::Notice(n) => matches!(&n.kind, NoticeKind::Finished(f) if f.subagent && f.child.as_deref() == Some(child)),
        _ => false,
    })
}

pub fn resolve_target<'a>(s: &'a App, parent: &str, target: SubagentTarget<'a>) -> Option<&'a str> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().resolve_target)(s, parent, target) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.resolve_target)(s, parent, target)
    } else {
        match target {
            SubagentTarget::Confirmed(id) => Some(id),
            SubagentTarget::Unconfirmed(id) => is_known_child_unloaded(s, parent, id).then_some(id),
            SubagentTarget::ByTitle(description) => Tracked::untracked(&s.sessions).iter()
                .filter(|x| x.parent.as_deref() == Some(parent) && (description.is_empty() || x.title.starts_with(description)))
                .max_by_key(|x| x.created).map(|x| x.id.as_str()),
            SubagentTarget::None => None,
        }
    }
}

pub mod shells {
    use serde_json::Value;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use super::shells_split;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use super::split::lazy::{self, SyncOp};
    use super::split;
    use crate::App;

    pub fn set_open(s: &mut App, open: bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().shells_set_open)(s, open);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) {
            if !open && shells_split::suppress_synthetic_close(s) { return; }
            (m.shells_set_open)(s, open);
        } else if open { lazy::request_open(s, None); } else { lazy::cancel_pending(s, false, None); }
    }

    pub fn list(s: &mut App, directory: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().shells_list)(s, directory);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.shells_list)(s, directory); shells_split::drain_list_probes(s); }
        else { lazy::sync(s, SyncOp::ListShell(directory)); }
    }

    pub fn forget_lists(s: &mut App) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().shells_forget_lists)(s);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.shells_forget_lists)(s); shells_split::forget_lists(s); }
        else { lazy::sync(s, SyncOp::ForgetShells); }
    }

    pub fn event(s: &mut App, ty: &str, data: &Value) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().shells_event)(s, ty, data) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.shells_event)(s, ty, data) } else { lazy::sync(s, SyncOp::ShellEvent(ty, data)); false }
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub fn dispatch(s: &mut App, event: opencode_feature_subagents::activity::Event) {
        opencode_feature_subagents::shells::dispatch(s, event);
    }
}

pub mod jobs {
    use serde_json::Value;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use super::split::lazy::{self, SyncOp};
    use super::split;
    use crate::App;

    pub fn list_all(s: &mut App) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().jobs_list_all)(s);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.jobs_list_all)(s); } else { lazy::sync(s, SyncOp::ListAllJobs); }
    }

    pub fn list(s: &mut App, session: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().jobs_list)(s, session);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.jobs_list)(s, session); } else { lazy::sync(s, SyncOp::ListJob(session)); }
    }

    pub fn reset(s: &mut App) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().jobs_reset)(s);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.jobs_reset)(s); } else { lazy::sync(s, SyncOp::ResetJobs); }
    }

    pub fn event(s: &mut App, ty: &str, data: &Value) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().jobs_event)(s, ty, data) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.jobs_event)(s, ty, data) } else { lazy::sync(s, SyncOp::JobEvent(ty, data)); false }
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub fn scripts(s: &App, id: &str) -> Vec<opencode_feature_subagents::jobs::Script> {
        opencode_feature_subagents::jobs::scripts(s, id)
    }
}

pub mod marks {
    use opencode_kit::model::Message;
    use serde_json::Value;
    use super::split;
    use crate::App;

    pub fn event(s: &mut App, ty: &str, data: &Value, sid: &str, deleted: &[String]) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().marks_event)(s, ty, data, sid, deleted) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.marks_event)(s, ty, data, sid, deleted) }
        else { split::lazy::mark_event(s, ty, data, sid, deleted); false }
    }
    pub fn reset(s: &mut App) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().marks_reset)(s);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.marks_reset)(s); } else { split::lazy::reset_marks(s); }
    }
    pub fn note_messages(s: &mut App, id: &str, messages: &[Message]) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().marks_note_messages)(s, id, messages) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.marks_note_messages)(s, id, messages) }
        else { split::lazy::note_messages(s, id, messages); false }
    }
    pub fn note_transcript(s: &mut App, id: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().marks_note_transcript)(s, id) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(s) { (m.marks_note_transcript)(s, id) }
        else { split::lazy::note_transcript(s, id); false }
    }
}

pub mod reply {
    use rune::El;
    use session_view::palette::Pal;
    use super::split;
    use crate::App;

    /// Whether bare Escape on a subagent page may return to its parent once higher layers,
    /// queue-edit cancel, and Stop have passed. An unsent draft or active IME composition keeps
    /// Escape on the composer so typing never loses its place; the bar's button still goes back.
    pub fn can_escape_to_parent(s: &App) -> bool {
        s.subagent_page().is_some()
            && s.has_parent()
            && (!s.has_composer()
                || crate::location_missing::replaces_composer(s)
                || (s.composer_draft_is_empty()
                    && s.composer_ext.attach.context.is_empty()
                    && !s.composer.is_composing()))
    }

    /// Whether `SubagentBar` shows its `ESC` keycap beside `Main session`: hidden below `sm:`,
    /// while a request dock owns `Escape`, or while a busy/stopping child's composer uses `Escape`
    /// to stop the run. Read untracked so `composer-child-*` never subscribes to `route` or
    /// `composer`; `dock.rs` hashes the result into `status_hash`.
    pub fn shows_esc_keycap(s: &App) -> bool {
        if !s.layout.narrow.sm() { return false; }
        let _paused = rune::tracked::Paused::new();
        if s.dock_shown() { return false; }
        let esc = rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() };
        let crate::Route::Session { id, .. } = rune::Tracked::untracked(&s.route) else { return true };
        !(session_view::composer::is_stop_shortcut(&esc)
            && s.has_composer() && !crate::location_missing::replaces_composer(s)
            && (s.busy(id) || s.stopping(id)))
    }

    pub fn status_line(s: &App, p: &Pal, id: &str) -> Option<El> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().reply_status_line)(s, p, id) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::lazy::ready_tracked(s) { (m.reply_status_line)(s, p, id) } else { split::lazy::status_line_unloaded(s, p, id) }
    }
}

fn open_subagent_session_impl(s: &mut App, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
    if crate::session_state::is_missing(s, child) {
        crate::session_state::note_parent(s, child, parent);
        s.fetch_info(child);
    } else if s.session(child).is_none() {
        let from = s.session(parent).cloned().unwrap_or_default();
        s.sessions.push(SessionInfo {
            id: opencode_kit::model::SharedStr::new(child),
            parent: opencode_kit::model::intern_parent(parent),
            project: from.project, directory: from.directory, title: Box::from(title),
            agent: opencode_kit::model::intern_agent_opt(agent), ..Default::default()
        });
        s.fetch_info(child);
    }
    s.open(child, tx);
}

impl SubagentsHost for App {
    fn shells(&self) -> &Shells { self.kernel.slots.get(&SHELLS) }
    fn shells_mut(&mut self) -> &mut Shells { self.kernel.slots.get_mut(&SHELLS) }
    fn working_jobs_changed(&mut self) {
        self.bump_working_jobs();
        let mut missing: Vec<_> = self.running_jobs_untracked()
            .filter(|job| job.is_working_background() && !job.session_id.is_empty())
            .filter_map(|job| self.missing_ancestor(&job.session_id)).collect();
        missing.sort_unstable();
        missing.dedup();
        for id in missing { self.fetch_info(&id); }
    }
    fn host_cache_id(&self) -> (u64, u64, u64) {
        (self.kernel.slots.cell_id(&SHELLS), Tracked::id(&self.running), Tracked::id(&self.sessions))
    }
    fn shells_version(&self) -> Option<u64> { Some(self.kernel.slots.version(&SHELLS)) }
    fn running_sessions_version(&self) -> Option<u64> { Some(Tracked::version(&self.running)) }
    fn session_infos_version(&self) -> Option<(u64, u64)> { Some(crate::session_cost::sessions_structural_version(self)) }
    fn session_info(&self, id: &str) -> Option<&SessionInfo> { self.session_untracked(id) }
    fn sessions(&self) -> &[SessionInfo] { Tracked::untracked(&self.sessions) }
    fn transcript(&self, id: &str) -> Option<&Transcript> { Tracked::untracked(&self.transcripts).get(id) }
    fn transcripts_version(&self) -> Option<u64> { Some(Tracked::version(&self.transcripts)) }
    fn transcript_version(&self, session: &str) -> Option<u64> { Some(self.own_transcript_version(session)) }
    fn transcript_tools_version(&self, session: &str) -> Option<u64> { Some(self.own_transcript_summary_version(session)) }
    fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> { App::transcript_changed_from(self, session, since) }
    fn running_sessions(&self) -> &HashSet<String> { &self.running }
    fn run_started(&self, child: &str, call: Option<i64>) -> i64 { App::run_started(self, child, call) }
    fn background_activity_enabled(&self) -> bool { self.settings.background_activity != crate::settings::BackgroundActivity::Off }
    fn software_decorative_reduced(&self) -> bool { session_view::TimelineHost::software_decorative_reduced(self) }
    fn shows_esc_keycap(&self) -> bool { reply::shows_esc_keycap(self) }
    fn subagent_model(&self, id: &str) -> Option<SubagentModel> {
        let m = session_view::TimelineHost::subagent_model_ref(self, id)?;
        Some(SubagentModel {
            provider: self.composer_ext.pickers.provider_label(m),
            provider_icon: opencode_pickers::mark::icon_for(&m.provider, None, Some(&m.id)),
            name: self.composer_ext.pickers.model_name(m),
            variant: (!m.variant.is_empty() && m.variant != "default").then(|| m.variant.clone()),
        })
    }
    fn subagent_waiting(&self, id: &str) -> bool { session_view::TimelineHost::subagent_waiting(self, id) }
    fn subagent_failed(&self, id: &str) -> bool { self.kernel.slots.get(&SUBAGENT_FAILURES).contains(self.server_scope(), id) }
    fn subagent_failures_untracked(&self) -> Option<&SubagentFailures> { Some(self.kernel.slots.untracked(&SUBAGENT_FAILURES)) }
    fn subagent_failures_mut(&mut self) -> Option<&mut SubagentFailures> { Some(self.kernel.slots.get_mut(&SUBAGENT_FAILURES)) }
    fn is_shell_console_open(&self, call: &session_view::tools::Call<'_>) -> bool { session_view::tools::console_open(self, call) }
    fn shell_console_open_version(&self) -> Option<(u64, u64)> {
        Some((Tracked::version(&self.timeline_fx.expanded), Tracked::version(&self.settings)))
    }
    fn knobs(&self) -> &Knobs { &self.diag.knobs }
    fn prefetch_session(&self, id: &str) { App::prefetch_session(self, id); }
    fn open_subagent_session(&mut self, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
        open_subagent_session_impl(self, parent, child, title, agent, tx);
    }
    fn navigate_to_session(&mut self, id: &str, tx: &mut Tx) { self.open(id, tx); }
    fn on_activity_open_changed(&mut self, open: bool) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        shells_split::on_activity_open_changed(self, open);
        crate::pill_menu::set(self, crate::pill_menu::PillMenu::Activity, open);
    }
    fn spawn_shell_request(&mut self, job: SubagentJob) {
        let SubagentJob::Server { request, sync_if_headless } = job;
        #[cfg(not(target_arch = "wasm32"))]
        if sync_if_headless && crate::headless() && !crate::harness_writes() {
            if let Source::Live { server, .. } = &*self.source {
                let srv = server.clone();
                let reply = opencode_kit::async_task::block_on_fast(execute_request(&srv, request));
                apply_reply(self, reply);
            }
            return;
        }
        #[cfg(target_arch = "wasm32")]
        let _synced = sync_if_headless;
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match request {
            SubagentRequest::ListJobs { attempt, scope } => self.job_async(move |srv| async move {
                let result = match srv.list_jobs(&scope.query()).await {
                    Ok(opencode_kit::client::JobEndpoint::Supported(jobs)) => JobListReply::Supported(jobs),
                    Ok(opencode_kit::client::JobEndpoint::Unsupported) => JobListReply::Unsupported,
                    Err(_) => JobListReply::Failed,
                };
                Box::new(move |s: &mut App, _tx: &mut Tx| apply_reply(s, SubagentReply::Jobs { attempt, result })) as Apply
            }),
            other => shells_split::spawn_request(self, other),
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        self.job_async(move |srv| async move {
            let reply = execute_request(&srv, request).await;
            Box::new(move |s: &mut App, _tx: &mut Tx| apply_reply(s, reply)) as Apply
        });
    }
    fn reconcile_subagent_stop(&mut self) {
        crate::reconnect::request_active(self, false);
        if let Route::Session { id, server } = (*self.route).clone()
            && crate::servers::runtime::same_peer_key(&server, crate::servers::runtime::active(self))
            && !self.queue.starts.has(&id)
        {
            opencode_feature_subagents::jobs::list(self, &id);
        }
    }
    fn server_scope(&self) -> &str { server_scope_of(self) }
    fn same_server_scope(&self, a: &str, b: &str) -> bool {
        if a.is_empty() || b.is_empty() { return a.is_empty() && b.is_empty(); }
        a == b || crate::servers::runtime::same_peer_key(&ServerKey::new(a), &ServerKey::new(b))
    }
    fn active_route_matches_server(&self) -> bool {
        match &*self.route {
            Route::Session { server, .. } => crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(self)),
            _ => true,
        }
    }
    fn activity_clock_sec(&self) -> i64 { (*self.kernel.slots.get(&ACTIVITY_CLOCK)).unwrap_or_else(|| self.now_ms.div_euclid(1000)) }
    fn stored_activity_clock_sec(&self) -> Option<i64> { *self.kernel.slots.untracked(&ACTIVITY_CLOCK) }
    fn set_activity_clock_sec(&mut self, second: i64) { *self.kernel.slots.get_mut(&ACTIVITY_CLOCK) = Some(second); }
}

impl App {
    fn bump_working_jobs(&mut self) {
        let version = self.kernel.slots.get_mut(&WORKING_JOBS);
        *version = version.wrapping_add(1);
    }

    /// A replaced server half drops its reply channel. Drop its hydration state too.
    pub(crate) fn forget_server_jobs(&mut self, key: &ServerKey) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { split::lazy::forget_server(self, key); shells_split::cancel_for_server(self, key); }
        if self.kernel.slots.try_untracked(&SHELLS).is_none_or(|s| !s.jobs.contains_key(key.as_str())) { return; }
        if let Some(tracker) = self.kernel.slots.get_mut(&SHELLS).jobs.remove(key.as_str())
            && tracker.running().any(|job| job.is_working_background())
        {
            self.bump_working_jobs();
        }
    }

    fn job_tracker_on(&self, server: &ServerKey) -> Option<&JobTracker> {
        let scope = if matches!(Tracked::untracked(&self.source), Source::Fixture) && server == self.checkout.active_untracked() {
            ""
        } else {
            server.as_str()
        };
        self.kernel.slots.untracked(&SHELLS).jobs.get(scope)
    }

    pub(crate) fn working_jobs_version(&self, server: &ServerKey) -> u64 {
        self.job_tracker_on(server).map_or(0, JobTracker::working_version)
    }

    pub(crate) fn working_jobs_on(&self, server: &ServerKey) -> impl Iterator<Item = &JobInfo> {
        self.job_tracker_on(server).into_iter().flat_map(JobTracker::running).filter(|job| job.is_working_background())
    }

    /// Timeline memos stamp only the jobs referenced by the displayed session.
    pub(crate) fn running_jobs_untracked(&self) -> impl Iterator<Item = &JobInfo> {
        self.job_tracker_on(self.checkout.active_untracked()).into_iter().flat_map(JobTracker::running)
    }

    /// Order-independent stamp of running `JobKind::Subagent` child session IDs on the active
    /// server, optionally scoped to descendants of `ancestor` (`0` in O(1) when none run).
    /// Avoids bumping on shell output, timers, activity-panel state, or unrelated tabs' jobs.
    pub(crate) fn subagent_jobs_stamp(&self, ancestor: Option<&str>) -> u64 {
        let Some(tracker) = self.job_tracker_on(self.checkout.active_untracked()) else { return 0 };
        if tracker.is_empty() { return 0; }
        let (mut sum, mut any) = (0u64, false);
        for job in tracker.running() {
            let JobKind::Subagent { child_session_id, .. } = &job.kind else { continue };
            if child_session_id.is_empty() { continue; }
            if let Some(root) = ancestor
                && (child_session_id.as_str() == root || (!self.descends(child_session_id, root) && !self.descends(&job.session_id, root)))
            {
                continue;
            }
            let mut h = rustc_hash::FxHasher::default();
            child_session_id.hash(&mut h);
            sum = sum.wrapping_add(h.finish());
            any = true;
        }
        if any { sum.max(1) } else { 0 }
    }

    /// Whether `id` is `ancestor` or a session below it.
    pub fn descends(&self, id: &str, ancestor: &str) -> bool {
        std::iter::successors(Some(id), |cur| self.session_untracked(cur)?.parent.as_deref()).take(32).any(|cur| cur == ancestor)
    }

    /// Whether `id` or anything below it is running.
    pub fn subtree_running(&self, id: &str) -> bool { self.running.iter().any(|r| self.descends(r, id)) }

    /// The sessions running below `id`, oldest first.
    pub fn running_subagents(&self, id: &str) -> Vec<Running> {
        if let Some(m) = split::ready_module(self) { (m.running_subagents)(self, id) } else { Vec::new() }
    }

    /// Opens a subagent's session from its parent's timeline.
    pub fn open_child(&mut self, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
        shells::set_open(self, false);
        open_subagent_session_impl(self, parent, child, title, agent, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split::lazy::ensure_loaded_for_child(self, child, tx);
    }

    /// The open session is a subagent's, with the session that started it known.
    pub fn has_parent(&self) -> bool {
        self.active_session_id().and_then(|id| self.session_untracked(id)).is_some_and(|s| s.parent.is_some())
    }

    /// Navigates from a subagent's session back to the session that started it.
    pub fn open_parent(&mut self, tx: &mut Tx) -> bool {
        let Some(id) = self.active_session_id() else { return false };
        let Some(parent) = self.session_untracked(id).and_then(|s| s.parent.clone().into_option()) else { return false };
        self.open(&parent, tx);
        true
    }

    /// The open page's session when it's a subagent's.
    pub fn subagent_page(&self) -> Option<&SessionInfo> {
        self.session_untracked(self.active_session_id()?).filter(|i| i.parent.is_some())
    }

    /// The write that sends `prompt` to `session`.
    pub fn send_write(&self, session: &str, prompt: Prompt) -> Write {
        Write::Send { session: session.to_owned(), prompt }
    }
}

/// Kernel feature registration for subagents activity and background shells polling.
pub struct SubagentsFeature;

impl Feature<App> for SubagentsFeature {
    fn id(&self) -> &'static str { "feature.subagents" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        // Neither has a `/name` in Desktop (`use-session-commands.tsx:476-482`, `session-identity-header.tsx`).
        builder.add_command(
            CommandEntry::<App>::from_key(
                "background", opencode_i18n::key!("command.session.background"), crate::commands::order::BACKGROUND,
                |s, tx| { s.move_to_background(tx); },
            )
            .bind_id(Bind::Background.id())
            .when(|s| s.active_session_id().is_some_and(|id| !crate::background::blocking(s, id).is_empty())),
        );
        let child_escape = EscapeLayer::<App>::new(
            "escape.child_session", crate::overlays::escape_band::FALLBACK,
            |s| reply::can_escape_to_parent(s) || crate::session_state::can_return_to_parent(s),
            |s, ev, tx| {
                if crate::keys::is_bare_escape(ev, tx) && !crate::session_state::try_return_to_parent(s, tx) {
                    s.open_parent(tx);
                }
            },
        )
        .after("escape.tool_step");
        #[cfg(not(target_arch = "wasm32"))]
        let child_escape = child_escape.after("escape.dictation_error");
        builder.register_escape_layer(child_escape);
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        builder.add_setup("subagent_shells.eager", |_, _| shells_split::install_eager());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("subagent_shells.waker", shells_split::setup_waker);
            builder.add_close("subagent_shells.close", shells_split::on_close);
        }
        builder.add_setup("subagents.split_waker", split::setup_waker);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        builder.add_setup("timeline_jump.waker", jump_split::setup_waker);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        builder.add_setup("line_reveal.waker", reveal_split::setup_waker);
        builder.register_slot(&split::SUBAGENTS_SPLIT);
        builder.register_slot(&SHELLS);
        builder.register_slot(&WORKING_JOBS);
        builder.register_slot(&ACTIVITY_CLOCK);
        builder.register_slot(&SUBAGENT_FAILURES);
        builder.register_slot(&POLL_STAMP);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.subagents")
                .with_is_open(|s| {
                    if !matches!(*s.route, Route::Session { .. }) { return false; }
                    if split::is_open(s) { return true; }
                    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                    if shells_split::is_pending_open(s) { return true; }
                    false
                })
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                    if shells_split::is_pending_open(s) { return shells_split::render_pending_overlay(s, cx); }
                    split::render_overlay(s, cx)
                })
                .above("overlay.pickers"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.activity", crate::overlays::escape_band::PAGE_POPOVER,
                |s| {
                    if split::is_open(s) { return true; }
                    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                    if shells_split::is_pending_open(s) { return true; }
                    false
                },
                |s, _, tx| {
                    tx.instant();
                    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                    if shells_split::dismiss_pending(s, true, tx) { return; }
                    split::dismiss(s, true, tx);
                },
            )
            .after("escape.home_menu"),
        );
        builder.schedule(crate::tick::stage::DERIVE_TIMELINE, "subagents.shells", |s, now, tx| {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let split_changed = split::lazy::poll(s, tx);
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            let split_changed = false;
            let Some(module) = split::ready_module(s) else { return split_changed };
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let split_changed = split_changed | shells_split::poll_if_pending(s, tx);
            let prev = s.kernel.slots.untracked(&POLL_STAMP).0.get();
            let quick = quick_stamp(s, tx.window_visible());
            let timers_quiet = s.kernel.slots.untracked(&SHELLS).timers_quiet(*s.now_ms, now);
            if prev.is_some_and(|p| p.quick == quick) && timers_quiet { return split_changed; }
            let cur = resolve_poll_stamp(s, quick, prev);
            if prev.is_some_and(|p| p.resolved == cur.resolved) && timers_quiet {
                s.kernel.slots.untracked(&POLL_STAMP).0.set(Some(cur));
                return split_changed;
            }
            let was_open = s.kernel.slots.untracked(&SHELLS).activity.is_open();
            let outcome = (module.shells_poll)(s, tx);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let split_changed = split_changed | shells_split::poll_if_pending(s, tx);
            let active = match &*s.route {
                Route::Session { id, server }
                    if crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) => Some(id.as_str()),
                _ => None,
            };
            let same_route = prev.is_some_and(|p| p.resolved.route == cur.resolved.route && p.resolved.source == cur.resolved.source);
            if (module.shells_sync_capsule)(s, active) && same_route
                && !matches!(s.kernel.slots.untracked(&crate::events::TAIL_CHANGE), crate::events::TailChange::Page)
                && session_view::TimelineHost::smooth_timeline(s)
            {
                tx.animated();
            }
            let after_quick = quick_stamp(s, tx.window_visible());
            let after = resolve_poll_stamp(s, after_quick, Some(cur));
            s.kernel.slots.untracked(&POLL_STAMP).0.set(Some(after));
            let shells_changed = match outcome {
                PollChange::None => false,
                PollChange::CapsuleOnly if !was_open && !s.kernel.slots.untracked(&SHELLS).activity.is_open()
                    && crate::view::invalidate_session_jump_controls(s, tx) => false,
                PollChange::CapsuleOnly | PollChange::Full => true,
            };
            split_changed || shells_changed
        });
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories {
    //! A finished subagent's page: its timeline, and the composer that answers it.

    use rune::Tx;

    use crate::fixture_ids::CHILD;
    use crate::stories::{Story, Trigger};
    use crate::{App, Route};

    /// The fixture's finished reviewer, opened from its parent.
    pub fn open_child(s: &mut App) {
        crate::scenes::open_scene(s);
        s.finish_stream();
        *s.route = Route::here(CHILD.into());
    }

    const KEYS: &[Trigger] = &[Trigger { key: 'w', label: "It works on a reply, or finishes", run: |s, tx| work(s, tx) }];

    fn work(s: &mut App, tx: &mut Tx) {
        tx.instant();
        if !s.running.remove(CHILD) {
            s.running.insert(CHILD.into());
        }
    }

    /// Side tabs with the open session's subagent running and two more tabs working, so the
    /// sidebar's spinners, the subagent capsule's and the card's sit on one screen.
    fn busy_glyphs(s: &mut App) {
        crate::scenes::open_scene(s);
        s.finish_stream();
        crate::scenes::side_tabs(s);
        s.running.extend([CHILD, crate::fixture_ids::THIRD, crate::fixture_ids::SIXTH].map(String::from));
    }

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [("subagent", open_child), ("busy-glyphs", busy_glyphs)]);

    rune_register::register!(crate::stories::STORY_LIST: Story = [
        Story { path: "Composer/Subagent reply", scene: |s| {
            open_child(s);
            crate::stories::stage(s, crate::stories::composer_view);
        }, knobs: &[], keys: KEYS, variants: &[] },
    ]);
}

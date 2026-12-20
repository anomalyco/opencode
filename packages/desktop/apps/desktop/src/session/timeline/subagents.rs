//! Desktop host adapter for `opencode-feature-subagents` (`features/subagents`).

pub use opencode_feature_subagents::*;

use std::collections::HashSet;

use opencode_kernel::{CommandEntry, EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{JobInfo, JobTracker, SessionInfo, Transcript};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune_knobs::Knobs;

use crate::jobs::Apply;
use crate::keymap::Bind;
use crate::{App, Source};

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
    shells: u64,
    route: u64,
    running: (u64, u64),
    sessions_lineage: (u64, u64),
    running_started: u64,
    active_transcript: (u64, u64),
    expanded: u64,
    settings: u64,
    checkout: u64,
    source: (u64, u64),
    agent_rows: u64,
}

/// Pure-integer raw version guard covering every input to [`PollStamp`], allowing steady frames
/// to short-circuit in O(1) with zero map lookups, TLS borrows, or session scans.
#[derive(Clone, Copy, PartialEq, Eq)]
struct QuickStamp {
    shells: u64,
    route: u64,
    running: (u64, u64),
    sessions: (u64, u64),
    active_transcript: (u64, u64),
    expanded: u64,
    settings: u64,
    checkout: u64,
    source: (u64, u64),
    agent_rows: u64,
}

#[derive(Clone, Copy)]
struct CachedPollStamp {
    quick: QuickStamp,
    sessions_structural: (u64, u64),
    resolved: PollStamp,
}

#[derive(Default)]
struct PollStampCell(std::cell::Cell<Option<CachedPollStamp>>);

static POLL_STAMP: Slot<PollStampCell> = Slot::new();

/// Order-independent stamp of `(created, idle, busy)` for currently running sessions and running
/// background jobs' ancestor chains (`App::run_started` reads `created` and `idle`); returns `0`
/// in O(1) when nothing runs.
fn running_started_stamp(s: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let running = rune::Tracked::untracked(&s.running);
    let shells = s.kernel.slots.untracked(&SHELLS);
    let tracker = shells.jobs.get(SubagentsHost::server_scope(s));
    let has_jobs = tracker.is_some_and(|t| t.running().next().is_some());
    if running.is_empty() && !has_jobs {
        return 0;
    }
    let mut sum = 0u64;
    let mut add = |sid: &str| {
        let mut h = rustc_hash::FxHasher::default();
        sid.hash(&mut h);
        if let Some(info) = s.session_untracked(sid) {
            (info.created, info.idle, info.busy).hash(&mut h);
        }
        sum = sum.wrapping_add(h.finish());
    };
    for sid in running {
        add(sid);
    }
    if let Some(tracker) = tracker {
        for job in tracker.running() {
            for anc in s.ancestors(job.owner()).take(32) {
                add(anc);
            }
        }
    }
    sum
}

fn quick_stamp(s: &App) -> QuickStamp {
    use rune::Tracked;
    let slots = &s.kernel.slots;
    // `shells::poll` and `shells::sync_capsule` read only the active session's tool/step parts
    // (`task`/`subagent`/`shell`/`execute`), never `Part::Text`/`Part::Reasoning` streaming deltas
    // or other sessions' transcripts.
    let t_cell = Tracked::id(&s.transcripts);
    let active_transcript = match Tracked::untracked(&s.route) {
        crate::Route::Session { id, .. } => (t_cell, s.own_transcript_summary_version(id)),
        _ => (t_cell, 0),
    };
    QuickStamp {
        shells: slots.version(&SHELLS),
        route: Tracked::version(&s.route),
        running: (Tracked::id(&s.running), Tracked::version(&s.running)),
        sessions: (Tracked::id(&s.sessions), Tracked::version(&s.sessions)),
        active_transcript,
        expanded: Tracked::version(&s.timeline_fx.expanded),
        settings: Tracked::version(&s.settings),
        checkout: s.checkout.version(),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        agent_rows: slots.version(&crate::agent_rows::AGENT_ROWS),
    }
}

/// Refines [`QuickStamp`] into [`PollStamp`], reusing cached sub-stamps whose raw inputs did
/// not move (so streaming text deltas and pure `.cost` updates skip session/job scans).
fn resolve_poll_stamp(s: &App, quick: QuickStamp, prev: Option<CachedPollStamp>) -> CachedPollStamp {
    let active_transcript = quick.active_transcript;
    let sessions_structural = match prev {
        Some(p) if p.quick.sessions == quick.sessions => p.sessions_structural,
        _ => crate::session_cost::sessions_structural_version(s),
    };
    let (sessions_lineage, running_started) = match prev {
        Some(p)
            if p.sessions_structural == sessions_structural
                && p.quick.running == quick.running
                && p.quick.shells == quick.shells
                && p.quick.checkout == quick.checkout
                && p.quick.source == quick.source =>
        {
            (p.resolved.sessions_lineage, p.resolved.running_started)
        }
        _ => (
            crate::session_cost::sessions_lineage_version(s),
            running_started_stamp(s),
        ),
    };
    let resolved = PollStamp {
        shells: quick.shells,
        route: quick.route,
        running: quick.running,
        sessions_lineage,
        running_started,
        active_transcript,
        expanded: quick.expanded,
        settings: quick.settings,
        checkout: quick.checkout,
        source: quick.source,
        agent_rows: quick.agent_rows,
    };
    CachedPollStamp { quick, sessions_structural, resolved }
}

impl SubagentsHost for App {
    fn shells(&self) -> &Shells {
        self.kernel.slots.get(&SHELLS)
    }

    fn shells_mut(&mut self) -> &mut Shells {
        self.kernel.slots.get_mut(&SHELLS)
    }

    fn working_jobs_changed(&mut self) {
        self.bump_working_jobs();
        // Info replies continue up the parent chain, just as for /session/active.
        let mut missing: Vec<_> = self.running_jobs_untracked()
            .filter(|job| job.is_working_background() && !job.session_id.is_empty())
            .filter_map(|job| self.missing_ancestor(&job.session_id))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        for id in missing {
            self.fetch_info(&id);
        }
    }

    fn host_cache_id(&self) -> (u64, u64, u64) {
        (
            self.kernel.slots.cell_id(&SHELLS),
            rune::Tracked::id(&self.running),
            rune::Tracked::id(&self.sessions),
        )
    }

    fn shells_version(&self) -> Option<u64> {
        Some(self.kernel.slots.version(&SHELLS))
    }

    fn running_sessions_version(&self) -> Option<u64> {
        Some(rune::Tracked::version(&self.running))
    }

    fn session_infos_version(&self) -> Option<(u64, u64)> {
        Some(crate::session_cost::sessions_structural_version(self))
    }

    fn session_info(&self, id: &str) -> Option<&SessionInfo> {
        self.session_untracked(id)
    }

    fn sessions(&self) -> &[SessionInfo] {
        rune::Tracked::untracked(&self.sessions)
    }

    fn transcript(&self, id: &str) -> Option<&Transcript> {
        rune::Tracked::untracked(&self.transcripts).get(id)
    }

    fn transcripts_version(&self) -> Option<u64> {
        Some(rune::Tracked::version(&self.transcripts))
    }

    fn transcript_version(&self, session: &str) -> Option<u64> {
        Some(self.own_transcript_version(session))
    }

    fn transcript_tools_version(&self, session: &str) -> Option<u64> {
        Some(self.own_transcript_summary_version(session))
    }

    fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        App::transcript_changed_from(self, session, since)
    }

    fn running_sessions(&self) -> &HashSet<String> {
        &self.running
    }

    fn run_started(&self, child: &str, call: Option<i64>) -> i64 {
        App::run_started(self, child, call)
    }

    fn background_activity_enabled(&self) -> bool {
        self.settings.background_activity != crate::settings::BackgroundActivity::Off
    }

    fn software_decorative_reduced(&self) -> bool {
        session_view::TimelineHost::software_decorative_reduced(self)
    }

    fn composer_is_empty(&self) -> bool {
        self.composer.text.trim().is_empty() && !self.composer_ext.attach.any() && !self.kernel.slots.get(&crate::quote::QUOTE).any()
    }

    fn shows_esc_keycap(&self) -> bool {
        self.layout.narrow.sm()
    }

    fn subagent_model(&self, id: &str) -> Option<SubagentModel> {
        let m = session_view::TimelineHost::subagent_model_ref(self, id)?;
        let provider = self.composer_ext.pickers.provider_label(m);
        let provider_icon = opencode_pickers::mark::icon_for(&m.provider, None, Some(&m.id));
        let name = self.composer_ext.pickers.model_name(m);
        let variant = (!m.variant.is_empty() && m.variant != "default").then(|| m.variant.clone());
        Some(SubagentModel { provider, provider_icon, name, variant })
    }

    fn subagent_waiting(&self, id: &str) -> bool {
        session_view::TimelineHost::subagent_waiting(self, id)
    }

    fn subagent_failed(&self, id: &str) -> bool {
        self.kernel.slots.get(&SUBAGENT_FAILURES).contains(self.server_scope(), id)
    }

    fn subagent_failures_untracked(&self) -> Option<&SubagentFailures> {
        Some(self.kernel.slots.untracked(&SUBAGENT_FAILURES))
    }

    fn subagent_failures_mut(&mut self) -> Option<&mut SubagentFailures> {
        Some(self.kernel.slots.get_mut(&SUBAGENT_FAILURES))
    }

    fn is_shell_console_open(&self, call: &session_view::tools::Call<'_>) -> bool {
        session_view::tools::console_open(self, call)
    }

    fn shell_console_open_version(&self) -> Option<(u64, u64)> {
        Some((
            rune::Tracked::version(&self.timeline_fx.expanded),
            rune::Tracked::version(&self.settings),
        ))
    }

    fn knobs(&self) -> &Knobs {
        &self.diag.knobs
    }

    fn prefetch_session(&self, id: &str) {
        App::prefetch_session(self, id);
    }

    fn open_subagent_session(&mut self, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
        if crate::session_state::is_missing(self, child) {
            crate::session_state::note_parent(self, child, parent);
            self.fetch_info(child);
        } else if self.session(child).is_none() {
            let from = self.session(parent).cloned().unwrap_or_default();
            self.sessions.push(SessionInfo {
                id: opencode_kit::model::SharedStr::new(child),
                parent: opencode_kit::model::intern_parent(parent),
                project: from.project,
                directory: from.directory,
                title: Box::from(title),
                agent: opencode_kit::model::intern_agent_opt(agent),
                ..Default::default()
            });
            self.fetch_info(child);
        }
        self.open(child, tx);
    }

    fn navigate_to_session(&mut self, id: &str, tx: &mut Tx) {
        self.open(id, tx);
    }

    fn on_activity_open_changed(&mut self, open: bool) {
        crate::pill_menu::set(self, crate::pill_menu::PillMenu::Activity, open);
    }

    fn spawn_shell_request(&mut self, job: SubagentJob) {
        match job {
            SubagentJob::Server { request, sync_if_headless } => {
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
                let _ = sync_if_headless;
                self.job_async(move |srv| async move {
                    let reply = execute_request(&srv, request).await;
                    Box::new(move |s: &mut App, _tx: &mut Tx| apply_reply(s, reply)) as Apply
                });
            }
        }
    }

    fn reconcile_subagent_stop(&mut self) {
        crate::reconnect::request_active(self, false);
        if let crate::Route::Session { id, server } = (*self.route).clone()
            && crate::servers::runtime::same_peer_key(&server, crate::servers::runtime::active(self))
            && !self.queue.starts.has(&id)
        {
            jobs::list(self, &id);
        }
    }

    fn server_scope(&self) -> &str {
        if self.live() { crate::servers::runtime::active(self).as_str() } else { "" }
    }

    fn same_server_scope(&self, a: &str, b: &str) -> bool {
        if a.is_empty() || b.is_empty() {
            return a.is_empty() && b.is_empty();
        }
        a == b
            || crate::servers::runtime::same_peer_key(
                &opencode_kit::servers::ServerKey::new(a),
                &opencode_kit::servers::ServerKey::new(b),
            )
    }

    fn active_route_matches_server(&self) -> bool {
        match &*self.route {
            crate::Route::Session { server, .. } => {
                crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(self))
            }
            _ => true,
        }
    }

    fn activity_clock_sec(&self) -> i64 {
        (*self.kernel.slots.get(&ACTIVITY_CLOCK)).unwrap_or_else(|| self.now_ms.div_euclid(1000))
    }

    fn stored_activity_clock_sec(&self) -> Option<i64> {
        *self.kernel.slots.untracked(&ACTIVITY_CLOCK)
    }

    fn set_activity_clock_sec(&mut self, second: i64) {
        *self.kernel.slots.get_mut(&ACTIVITY_CLOCK) = Some(second);
    }
}

impl App {
    fn bump_working_jobs(&mut self) {
        let version = self.kernel.slots.get_mut(&WORKING_JOBS);
        *version = version.wrapping_add(1);
    }

    /// A replaced server half drops its reply channel. Drop its hydration state too.
    pub(crate) fn forget_server_jobs(&mut self, key: &ServerKey) {
        if self.kernel.slots.try_untracked(&SHELLS).is_none_or(|s| !s.jobs.contains_key(key.as_str())) {
            return;
        }
        if let Some(tracker) = self.kernel.slots.get_mut(&SHELLS).jobs.remove(key.as_str())
            && tracker.running().any(|job| job.is_working_background())
        {
            self.bump_working_jobs();
        }
    }

    fn job_tracker_on(&self, server: &ServerKey) -> Option<&JobTracker> {
        let scope = if matches!(rune::Tracked::untracked(&self.source), Source::Fixture)
            && server == self.checkout.active_untracked()
        {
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
        self.job_tracker_on(server).into_iter().flat_map(JobTracker::running)
            .filter(|job| job.is_working_background())
    }

    /// Timeline memos stamp only the jobs referenced by the displayed session.
    pub(crate) fn running_jobs_untracked(&self) -> impl Iterator<Item = &JobInfo> {
        self.job_tracker_on(self.checkout.active_untracked())
            .into_iter().flat_map(JobTracker::running)
    }

    /// Order-independent stamp of running `JobKind::Subagent` child session IDs on the active
    /// server, optionally scoped to descendants of `ancestor` (`0` in O(1) when none run).
    /// Avoids bumping on shell output, timers, activity-panel state, or unrelated tabs' jobs.
    pub(crate) fn subagent_jobs_stamp(&self, ancestor: Option<&str>) -> u64 {
        let Some(tracker) = self.job_tracker_on(self.checkout.active_untracked()) else {
            return 0;
        };
        if tracker.is_empty() {
            return 0;
        }
        use std::hash::{Hash, Hasher};
        let (mut sum, mut any) = (0u64, false);
        for job in tracker.running() {
            let opencode_kit::model::JobKind::Subagent { child_session_id, .. } = &job.kind else {
                continue;
            };
            if child_session_id.is_empty() {
                continue;
            }
            if let Some(root) = ancestor
                && (child_session_id.as_str() == root
                    || (!self.descends(child_session_id, root)
                        && !self.descends(&job.session_id, root)))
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
        descends(self, id, ancestor)
    }

    /// Whether `id` or anything below it is running.
    pub fn subtree_running(&self, id: &str) -> bool {
        subtree_running(self, id)
    }

    /// The sessions running below `id`, oldest first.
    pub fn running_subagents(&self, id: &str) -> Vec<Running> {
        running_subagents(self, id)
    }

    /// Opens a subagent's session from its parent's timeline.
    pub fn open_child(&mut self, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
        open_child(self, parent, child, title, agent, tx);
    }

    /// The open session is a subagent's, with the session that started it known.
    pub fn has_parent(&self) -> bool {
        has_parent(self)
    }

    /// Navigates from a subagent's session back to the session that started it.
    pub fn open_parent(&mut self, tx: &mut Tx) -> bool {
        open_parent(self, tx)
    }

    /// The open page's session when it's a subagent's.
    pub fn subagent_page(&self) -> Option<&SessionInfo> {
        reply::subagent_page(self)
    }

    /// The write that sends `prompt` to `session`.
    pub fn send_write(&self, session: &str, prompt: Prompt) -> Write {
        reply::send_write(self, session, prompt)
    }
}

/// Kernel feature registration for subagents activity and background shells polling.
pub struct SubagentsFeature;

impl Feature<App> for SubagentsFeature {
    fn id(&self) -> &'static str {
        "feature.subagents"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        // Neither has a `/name` in Desktop (`use-session-commands.tsx:476-482`, `session-identity-header.tsx`).
        builder.add_command(
            CommandEntry::<App>::from_key(
                "background",
                opencode_i18n::key!("command.session.background"),
                crate::commands::order::BACKGROUND,
                |s, tx| {
                    s.move_to_background(tx);
                },
            )
            .bind_id(Bind::Background.id())
            .when(|s| s.active_session_id().is_some_and(|id| !crate::background::blocking(s, id).is_empty())),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.child_session",
                crate::overlays::escape_band::FALLBACK,
                |s| (s.subagent_page().is_some() && s.has_parent()) || crate::session_state::can_return_to_parent(s),
                |s, _, tx| {
                    if !crate::session_state::try_return_to_parent(s, tx) {
                        s.open_parent(tx);
                    }
                },
            )
            .after("escape.tool_step"),
        );
        builder.register_slot(&SHELLS);
        builder.register_slot(&WORKING_JOBS);
        builder.register_slot(&ACTIVITY_CLOCK);
        builder.register_slot(&SUBAGENT_FAILURES);
        builder.register_slot(&POLL_STAMP);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.subagents")
                .with_is_open(|s| matches!(*s.route, crate::Route::Session { .. }) && s.kernel.slots.get(&SHELLS).activity.is_open())
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    if let crate::Route::Session { id, server } = &*s.route
                        && crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s))
                        && let Some(panel) = panel(s, p, id)
                    {
                        let dismiss = rune::el()
                            .key("activity-dismiss")
                            .a11y_hidden()
                            .absolute(0.0, 0.0)
                            .w_full()
                            .h_full()
                            .transition(rune::Transition::none())
                            .on_background_press(|s: &mut App, tx: &mut Tx| {
                                tx.instant();
                                shells::set_open(s, false);
                            });
                        vec![dismiss, panel]
                    } else {
                        Vec::new()
                    }
                })
                .above("overlay.pickers"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.activity",
                crate::overlays::escape_band::PAGE_POPOVER,
                |s| s.kernel.slots.get(&SHELLS).activity.is_open(),
                |s, _, tx| {
                    tx.instant();
                    shells::set_open(s, false);
                },
            )
            .after("escape.home_menu"),
        );
        builder.schedule(crate::tick::stage::DERIVE_TIMELINE, "subagents.shells", |s, now, tx| {
            let now_ms = *s.now_ms;
            let prev = s.kernel.slots.untracked(&POLL_STAMP).0.get();
            let quick = quick_stamp(s);
            let timers_quiet = s.kernel.slots.untracked(&SHELLS).timers_quiet(now_ms, now);
            if prev.is_some_and(|p| p.quick == quick) && timers_quiet {
                return false;
            }
            let cur = resolve_poll_stamp(s, quick, prev);
            if prev.is_some_and(|p| p.resolved == cur.resolved) && timers_quiet {
                s.kernel.slots.untracked(&POLL_STAMP).0.set(Some(cur));
                return false;
            }
            let was_open = s.kernel.slots.untracked(&SHELLS).activity.is_open();
            let outcome = shells::poll(s, tx);
            let active = match &*s.route {
                crate::Route::Session { id, server }
                    if crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) =>
                {
                    Some(id.as_str())
                }
                _ => None,
            };
            let same_route = prev.is_some_and(|p| {
                p.resolved.route == cur.resolved.route && p.resolved.source == cur.resolved.source
            });
            if shells::sync_capsule(s, active)
                && same_route
                && !matches!(s.kernel.slots.untracked(&crate::events::TAIL_CHANGE), crate::events::TailChange::Page)
                && session_view::TimelineHost::smooth_timeline(s)
            {
                tx.animated();
            }
            let after_quick = quick_stamp(s);
            let after = resolve_poll_stamp(s, after_quick, Some(cur));
            s.kernel.slots.untracked(&POLL_STAMP).0.set(Some(after));
            match outcome {
                shells::PollChange::None => false,
                shells::PollChange::CapsuleOnly
                    if !was_open
                        && !s.kernel.slots.untracked(&SHELLS).activity.is_open()
                        && crate::view::invalidate_session_jump_controls(s, tx) =>
                {
                    false
                }
                shells::PollChange::CapsuleOnly | shells::PollChange::Full => true,
            }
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

//! Subagents as Desktop shows them: the running-work capsule above the composer
//! (`app/src/session/composer/activity-chips.tsx`), background shell tracking and output
//! followers (`shells`), and a subagent's own page status bar (`reply`).
//!
//! A subagent runs while its child session, or any session below it, runs, or while its tree
//! still runs a background job. A background call's tool part finishes at once, so the call's
//! own status only counts until it names its child.

#![forbid(unsafe_code)]

pub mod activity;
mod cache;
pub mod jobs;
pub mod marks;
pub mod reply;
pub mod shells;

pub use cache::running_subagents;
pub use marks::SubagentFailures;

use std::collections::HashSet;
use std::rc::Rc;

use opencode_kit::model::{SessionInfo, Transcript};
use rune::{Edge, Effect, El, KeyEvent, Reveal, SpringPair, Transition, Tx, col, el, row, text};
use rune_knobs::Knobs;
use session_view::focus::FocusExt;
use session_view::inline::InlineSwap;
use session_view::odometer::odometer;
use session_view::palette::{Elevate as _, Pal};
use session_view::roll::SLIDE;
use session_view::style::{UI, activity_ring_sized, activity_ring_static};
use session_view::virtual_key::{with_prefixed_key, with_stack_key_parts};

pub use session_view::knobs::{CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING};
pub use session_view::subagent_card::{elapsed, run_time};
pub use shells::follow as shell_follow;
pub use shells::tail as shell_tail;
pub use shells::view as shells_view;
pub use shells::{JobListReply, Shell, Shells, StopTarget, SubagentJob, SubagentReply, SubagentRequest, apply_reply, execute_request};

/// A composer pill's height (`composer-lane.css:7`).
pub const CHIP_H: f32 = session_view::jump::CHIP_H;

/// One running subagent of a session, for the capsule's list.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub session: String,
    pub agent: String,
    pub label: String,
    pub started: i64,
}

/// Display labels and provider logo for a subagent's model in `SubagentBar` and activity rows
/// (`subagent-bar.tsx:16`, `activity-chips.tsx:22`, `opencode#68460`).
#[derive(Clone, Debug)]
pub struct SubagentModel {
    pub provider: Option<String>,
    pub provider_icon: Option<&'static rune::Icon>,
    pub name: String,
    pub variant: Option<String>,
}

/// Object-safe host boundary for the subagents activity capsule, background shells, shell output
/// followers, and subagent reply bar.
pub trait SubagentsHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    /// Background shells state (tracked read).
    fn shells(&self) -> &Shells;
    /// Background shells state (tracked write — callers only invoke when mutating).
    fn shells_mut(&mut self) -> &mut Shells;

    /// Invalidate session lists and resolve missing owners after a change to working jobs.
    fn working_jobs_changed(&mut self);

    /// Metadata for session `id`, if loaded.
    fn session_info(&self, id: &str) -> Option<&SessionInfo>;
    /// All loaded session metadata (used by [`child_of`] to resolve unnamed subagent calls).
    fn sessions(&self) -> &[SessionInfo];
    /// Transcript for session `id`, if loaded (untracked read preferred to avoid unrelated rebuilds).
    fn transcript(&self, id: &str) -> Option<&Transcript>;
    /// Monotonic version of the host's transcripts map, used to memoize followable shell calls
    /// across polls. Returns `None` when the host does not track transcript versions.
    fn transcripts_version(&self) -> Option<u64> {
        None
    }
    /// Monotonic version of `session`'s own transcript, used to memoize followable shell calls
    /// across interleaved subagent/background streams.
    fn transcript_version(&self, _session: &str) -> Option<u64> {
        self.transcripts_version()
    }
    /// Monotonic version of `session`'s transcript for edits that can affect tool/step state
    /// (`Part::Tool`, open-step completion, message/key changes, cold unpacks, or unaccounted
    /// writes), skipping steady `Part::Text` / `Part::Reasoning` deltas, empty
    /// `session.text.started`, `session.step.first-token`, `session.step.streamed`, and
    /// `session.retry.scheduled`.
    fn transcript_tools_version(&self, session: &str) -> Option<u64> {
        self.transcript_version(session)
    }
    /// Session `session`'s first message that may have changed since version `since` of
    /// [`Self::transcripts_version`], when only a streamed reply's writes came between; `None`
    /// when anything else may have changed it.
    fn transcript_changed_from(&self, _session: &str, _since: u64) -> Option<usize> {
        None
    }
    /// Unique `(shells_cell, running_cell, sessions_cell)` identity disambiguating thread-local
    /// caches across multiple host windows sharing `ServerData`.
    fn host_cache_id(&self) -> (u64, u64, u64) {
        (0, 0, 0)
    }
    /// Monotonic version of `shells()` when tracked by the host.
    fn shells_version(&self) -> Option<u64> {
        None
    }
    /// Monotonic version of `running_sessions()` when tracked by the host.
    fn running_sessions_version(&self) -> Option<u64> {
        None
    }
    /// Monotonic `(cell_id, version)` stamp of `sessions()` when tracked by the host.
    fn session_infos_version(&self) -> Option<(u64, u64)> {
        None
    }
    /// Set of currently running session IDs.
    fn running_sessions(&self) -> &HashSet<String>;
    /// When `child`'s current run started (epoch ms), combining `created`, `idle`, `call`, and
    /// any live-observed start timestamp tracked by the host.
    fn run_started(&self, child: &str, call: Option<i64>) -> i64 {
        let info = self.session_info(child);
        let created = info.map_or(0, |i| i.created);
        let idle = info.and_then(|i| i.idle.get()).unwrap_or(0);
        created.max(idle).max(call.unwrap_or(0))
    }

    /// Whether background activity (subagents and background shells) is shown over the composer.
    fn background_activity_enabled(&self) -> bool {
        true
    }
    /// Whether decorative capsule animations and 30-fps spinners should render in a static state
    /// on settled software renderers (always `false` on hardware GPUs, pending handover frames, or
    /// when `smoothTimelineV2` is explicitly enabled).
    fn software_decorative_reduced(&self) -> bool {
        false
    }
    /// Whether the composer has no text, attachments, or quotes (used for Esc-to-parent on a
    /// subagent's page).
    fn composer_is_empty(&self) -> bool {
        false
    }
    /// Whether the window is at least 640 pt wide (`sm:` breakpoint), showing the `ESC` keycap
    /// on the subagent status bar.
    fn shows_esc_keycap(&self) -> bool {
        true
    }
    /// Resolved provider, model name, and optional variant for subagent `id`
    /// (`packages/app/src/session/composer/region.tsx:565-583`).
    fn subagent_model(&self, _id: &str) -> Option<SubagentModel> {
        None
    }
    /// Whether subagent `id`, or a session below it, waits on a permission or question.
    fn subagent_waiting(&self, _id: &str) -> bool {
        false
    }
    /// Whether subagent `id`'s latest live step failed or is waiting to retry over SSE.
    fn subagent_failed(&self, _id: &str) -> bool {
        false
    }
    /// Untracked read of the host's live subagent step-failure tracker, used to skip no-op
    /// mutations without dirtying [`rune::Tracked`] state.
    fn subagent_failures_untracked(&self) -> Option<&SubagentFailures> {
        None
    }
    /// Tracked mutable access to the host's live subagent step-failure tracker (invoked only
    /// after [`Self::subagent_failures_untracked`] confirms the set will change).
    fn subagent_failures_mut(&mut self) -> Option<&mut SubagentFailures> {
        None
    }
    /// Whether shell call `call`'s timeline console is currently open (and thus follows its
    /// shell's live output).
    fn is_shell_console_open(&self, call: &session_view::tools::Call<'_>) -> bool {
        let _ = call;
        false
    }
    /// Monotonic stamp of host inputs read by [`Self::is_shell_console_open`] (disclosure state
    /// and timeline-detail defaults) when tracked by the host.
    fn shell_console_open_version(&self) -> Option<(u64, u64)> {
        None
    }

    /// Live look-and-feel knobs (capsule fill/ring/radius, popover motion).
    fn knobs(&self) -> &Knobs;

    /// Prefetches session `id` in the background (as its row shows or is hovered in the activity list).
    fn prefetch_session(&self, id: &str) {
        let _ = id;
    }
    /// Opens subagent `child` from `parent` (inserting placeholder `SessionInfo` + fetching info
    /// when not yet loaded, then navigating to `child`).
    fn open_subagent_session(&mut self, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx);
    /// Navigates to session `id` (used when returning from a subagent to its parent).
    fn navigate_to_session(&mut self, id: &str, tx: &mut Tx);
    /// Called whenever the activity list opens or closes, however it happened (the capsule, a
    /// console row, Escape, or the work ending), so the host can keep sibling composer lists shut.
    fn on_activity_open_changed(&mut self, open: bool) {
        let _ = open;
    }
    /// Schedules a background shell/subagent server request (or executes inline when
    /// `sync_if_headless` is true in headless mode).
    fn spawn_shell_request(&mut self, job: SubagentJob);
    /// Reconciles active sessions and background jobs with the server after a subagent stop
    /// settles, clearing stale entries if the server already settled them or an SSE event was
    /// missed.
    fn reconcile_subagent_stop(&mut self) {}

    /// Identifies the currently active server so per-server job trackers and `Unsupported` flags
    /// stay isolated across server switches.
    fn server_scope(&self) -> &str {
        ""
    }

    /// Whether two [`Self::server_scope`] values identify the same server (alias-aware when a host
    /// maps multiple keys onto one shared peer). Empty fixture scopes match only each other.
    fn same_server_scope(&self, a: &str, b: &str) -> bool {
        a == b
    }

    /// Whether the active route belongs to the currently checked-out server.
    fn active_route_matches_server(&self) -> bool {
        true
    }

    /// Dedicated whole-second clock for the open activity panel's elapsed labels. Kept outside
    /// [`Shells`] so 1-second ticks dirty only the open panel, never the timeline (`ours.md` §3.2).
    fn activity_clock_sec(&self) -> i64 {
        self.now_ms().div_euclid(1000)
    }

    /// Stored whole-second value of the host's activity-panel clock (`None` before the first
    /// write). Used by `shells::poll` so the first active tick seeds the slot instead of
    /// comparing against the `now_ms` fallback.
    fn stored_activity_clock_sec(&self) -> Option<i64> {
        Some(self.activity_clock_sec())
    }

    /// Updates the host's dedicated activity-panel clock second.
    fn set_activity_clock_sec(&mut self, _second: i64) {}
}

/// `id` and its loaded parents, up to 32 steps.
pub fn ancestors<'a>(host: &'a dyn SubagentsHost, id: &'a str) -> impl Iterator<Item = &'a str> {
    std::iter::successors(Some(id), move |cur| host.session_info(cur)?.parent.as_deref()).take(33)
}

/// Whether `id` is `ancestor` or a session below it.
pub fn descends(host: &dyn SubagentsHost, id: &str, ancestor: &str) -> bool {
    ancestors(host, id).take(32).any(|cur| cur == ancestor)
}

/// Whether `id` or anything below it is running.
pub fn subtree_running(host: &dyn SubagentsHost, id: &str) -> bool {
    host.running_sessions().iter().any(|r| descends(host, r, id))
}

/// Subscribe the status bar's region to whole seconds, even while a tool emits no events.
/// The visible-run poll in `timeline-extras::agent_rows` owns the existing 1 Hz wake.
pub fn run_clock(host: &dyn SubagentsHost) -> i64 {
    host.now_second_ms()
}

/// The open activity panel's elapsed-time clock, backed by the host's dedicated clock slot so
/// ticking never dirties [`Shells`] or the timeline (`ours.md` §3.2).
pub(crate) fn panel_clock(host: &dyn SubagentsHost) -> i64 {
    host.activity_clock_sec() * 1000
}

/// Closes the activity menu and opens a subagent's session from its parent's timeline.
pub fn open_child(host: &mut dyn SubagentsHost, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
    shells::set_open(host, false);
    host.open_subagent_session(parent, child, title, agent, tx);
}

/// The open session is a subagent's, with the session that started it known.
pub fn has_parent(host: &dyn SubagentsHost) -> bool {
    host.active_session_id().and_then(|id| host.session_info(id)).is_some_and(|s| s.parent.is_some())
}

/// Navigates from a subagent's session back to the session that started it.
pub fn open_parent(host: &mut dyn SubagentsHost, tx: &mut Tx) -> bool {
    let Some(id) = host.active_session_id() else { return false };
    let Some(parent) = host.session_info(id).and_then(|s| s.parent.clone().into_option()) else { return false };
    host.navigate_to_session(&parent, tx);
    true
}

/// The child session a call runs in: the one it names, or before it says, the parent's newest
/// child whose title starts with the call's description (`taskSession`).
pub fn child_of<'a>(host: &'a dyn SubagentsHost, parent: &str, named: Option<&'a str>, description: &str) -> Option<&'a str> {
    named.or_else(|| {
        host.sessions()
            .iter()
            .filter(|x| x.parent.as_deref() == Some(parent) && (description.is_empty() || x.title.starts_with(description)))
            .max_by_key(|x| x.created)
            .map(|x| x.id.as_str())
    })
}

/// Whether `child` is a confirmed child session of `parent`: either via a server-backed
/// `SessionInfo` (or fixture entry when offline) whose `parent == Some(parent)`, or via an
/// earlier server-confirmed call or report in `parent`'s own transcript.
pub fn is_known_child(host: &dyn SubagentsHost, parent: &str, child: &str) -> bool {
    if let Some(info) = host.session_info(child) {
        if info.parent.as_deref() != Some(parent) {
            return false;
        }
        if info.created > 0 || info.updated > 0 || host.server_scope().is_empty() {
            return true;
        }
    }
    let Some(t) = host.transcript(parent) else { return false };
    t.messages.iter().any(|m| match m {
        opencode_kit::model::Message::Assistant(a) => a.parts.iter().any(|p| {
            matches!(p, opencode_kit::model::Part::Tool(tool)
                if matches!(tool.name.as_str(), "task" | "subagent")
                    && tool.payload.summary().meta_session_id() == Some(child))
        }),
        opencode_kit::model::Message::Note { step, .. } => step.parts.iter().any(|p| {
            matches!(p, opencode_kit::model::Part::Tool(tool)
                if matches!(tool.name.as_str(), "task" | "subagent")
                    && tool.payload.summary().meta_session_id() == Some(child))
        }),
        opencode_kit::model::Message::Notice(n) => {
            matches!(&n.kind, opencode_kit::model::NoticeKind::Finished(f)
                if f.subagent && f.child.as_deref() == Some(child))
        }
        _ => false,
    })
}

/// Resolves a timeline subagent event's [`SubagentTarget`](session_view::activity::events::SubagentTarget)
/// against `host`, refusing to link failed calls to unverified `input.sessionID` values or
/// sibling title-prefix guesses.
pub fn resolve_target<'a>(
    host: &'a dyn SubagentsHost,
    parent: &str,
    target: session_view::activity::events::SubagentTarget<'a>,
) -> Option<&'a str> {
    use session_view::activity::events::SubagentTarget;
    match target {
        SubagentTarget::Confirmed(id) => Some(id),
        SubagentTarget::Unconfirmed(id) => is_known_child(host, parent, id).then_some(id),
        SubagentTarget::ByTitle(description) => child_of(host, parent, None, description),
        SubagentTarget::None => None,
    }
}

/// Toggles the activity capsule popover and notifies the host and popover motion system when
/// open state actually changed.
pub fn toggle_activity(host: &mut dyn SubagentsHost, tx: &mut Tx) {
    let was_open = host.shells().activity.is_open();
    shells::set_open(host, !was_open);
    let open = host.shells().activity.is_open();
    if open != was_open {
        session_view::popover::motion::toggled(host.knobs(), tx, open);
    }
}

/// Whether the activity capsule currently has any running work to show for session `id`.
pub fn has_capsule(host: &dyn SubagentsHost, id: &str) -> bool {
    let (subs, scr, sh) = counts(host, id);
    subs + scr + sh > 0
}

/// The counts the capsule shows: the session's live counts, kept steady across the rapid
/// back-to-back shells of a running turn (see `shells::capsule`), or the live ones at once
/// while its list is open, which always tells the truth.
pub fn counts(host: &dyn SubagentsHost, id: &str) -> (usize, usize, usize) {
    if !host.background_activity_enabled() {
        return (0, 0, 0);
    }
    if host.shells().activity.is_open() {
        return live_counts(host, id);
    }
    host.shells()
        .capsule_counts(host.server_scope(), id)
        .unwrap_or_else(|| live_counts(host, id))
}

/// The session's counts as the shells, background jobs (scripts and media generations) and
/// subagents stand right now.
pub(crate) fn live_counts(host: &dyn SubagentsHost, id: &str) -> (usize, usize, usize) {
    let subs = cache::running_subagents_rc(host, id);
    let scr = jobs::scripts(host, id);
    let media = jobs::media(host, id);
    let sh = shells::running_for(host, id);
    let same_panel = host.same_server_scope(&host.shells().activity.panel_scope, host.server_scope());
    let (extra_scr, extra_sh) = match &host.shells().activity.panel {
        activity::Panel::Script { script, .. } if same_panel && script.session == id && !scr.iter().any(|s| s.id == script.id) => (1, 0),
        activity::Panel::Shell { shell, .. } if same_panel && shell.session == id && !sh.iter().any(|r| r.id == shell.id) => (0, 1),
        _ => (0, 0),
    };
    (subs.len(), scr.len() + media.len() + extra_scr, sh.len() + extra_sh)
}

/// "2 subagents · 1 script · 1 shell" over the composer while anything below the session or one
/// of its background scripts or shells runs; it opens a list. Desktop's capsule
/// (`activity-chips.tsx`): a 28pt hairline capsule filled like the composer (layer 1 in dark,
/// the page in light) with its raised shadow, 10pt insets, the 16pt spinner and the counts in
/// 13pt text, the separator faint (`session.activity.summary`).
pub fn capsule<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    let (subs, scr, sh) = counts(host, id);
    if subs + scr + sh == 0 {
        return None;
    }
    Some(build_capsule_shell(host, p, id, subs, scr, sh).on_press(|s: &mut H, tx: &mut Tx| toggle_activity(s, tx)))
}

/// How fast an outgoing activity group (and the separator before it) fades, ahead of the
/// pill's `SLIDE` width shrink so its clipped right edge never cuts through the words.
const CAPSULE_EXIT: rune::Spring = rune::Spring::new(0.1, 0.0);

struct CapsuleStyle<'a> {
    p: &'a Pal,
    id: &'a str,
    seen: bool,
    reduced: bool,
}

fn capsule_group(st: &CapsuleStyle<'_>, key: &str, label: &str, n: usize, trailing_sep: Option<&str>, is_trailing: bool) -> El {
    let (p, id, seen, reduced) = (st.p, st.id, st.seen, st.reduced);
    let num_end = label.find(char::is_whitespace).unwrap_or(label.len());
    let num_str = &label[..num_end];
    let (count_el, noun_str) = if num_str.parse::<usize>().is_ok() {
        let num = if reduced {
            text(num_str.to_owned()).key("n").font(UI.features("'tnum' 1")).color(p.text)
        } else {
            odometer(format!("chip-{key}-{id}"), num_str.to_owned(), n as f64, UI, p.text)
        };
        (Some(num), &label[num_end..])
    } else {
        (None, label)
    };

    let mut grp = with_stack_key_parts(&["chip-grp-", key, "-", id], |k| row().key(k)).gap(0.0).center_y();
    if !reduced {
        grp = grp.animate_layout().animated_changes().motion(SLIDE);
    }
    if let Some(num) = count_el {
        grp = grp.child(num);
    }
    if !noun_str.is_empty() {
        grp = grp.child(
            InlineSwap::new(format!("chip-word-{key}-{id}"), noun_str, UI, p.text)
                .extend(true)
                .reduced(reduced)
                .build(),
        );
    }
    if let Some(sep) = trailing_sep {
        let mut sep_el = text(sep.to_owned()).key("sep").px(8.0).font(UI).color(p.faint);
        if seen && !reduced {
            sep_el = sep_el.transition(
                Transition::opacity()
                    .springs(SpringPair::new(SLIDE, CAPSULE_EXIT))
                    .hold_layout(),
            );
        }
        grp = grp.child(sep_el);
    }
    if seen && !reduced {
        // Trailing groups fade cleanly behind the pill's clipped right edge on both add and
        // remove; front/middle groups use a tight 8 pt leading wipe while gliding.
        let fade = Effect { opacity: 0.0, ..Effect::IDENTITY };
        let wipe = Effect {
            reveal: Some(Reveal { edge: Edge::Leading, feather: 8.0 }),
            ..Effect::IDENTITY
        };
        let effect = if is_trailing { fade } else { wipe };
        // A trailing group fades out on `CAPSULE_EXIT`, well before the pill's width glide
        // (`SLIDE`) brings its clipped right edge in: at the same speed the clip sliced
        // "1 script · 1 she" mid-frame while the words were still leaving.
        let exit = if is_trailing { CAPSULE_EXIT } else { SLIDE };
        grp = grp.transition(
            Transition { insertion: effect, removal: effect, ..Transition::identity() }
                .springs(SpringPair::new(SLIDE, exit))
                .hold_layout(),
        );
    }
    grp
}

fn build_capsule_shell(host: &dyn SubagentsHost, p: &Pal, id: &str, subs: usize, scr: usize, sh: usize) -> El {
    let sw_quiet = host.software_decorative_reduced();
    let reduced = host.reduced_motion() || sw_quiet;
    let seen = host.shells().capsule_seen(id);
    let summary = activity::summary(subs, scr, jobs::media_count(&jobs::media(host, id)), sh);
    // Leading glyph sits 8 in and 6 from the words, which keep their own 8 apart
    // (`composer-lane.css:62-66`, `session-activity-summary`'s `gap-2`).
    let glyph = if sw_quiet { activity_ring_static(p, 16.0) } else { activity_ring_sized(p, 16.0) };
    let mut chip = with_prefixed_key("activity-chip-", id, |k| chip(host, p, k, summary.label, host.shells().activity.is_open()))
        .pl(8.0)
        .gap(6.0)
        .child(glyph);
    if !reduced {
        chip = chip.animate_layout().animated_changes().motion(SLIDE);
    }
    // Clip words horizontally at the capsule's animated inner width so the odometer's vertical
    // roll and glyph ink stay unclipped, while keeping the outer chip's raised box_shadow intact.
    let mut words = with_prefixed_key("chip-summary-", id, |k| row().key(k)).h(session_view::jump::chip_height()).gap(0.0).center_y().clip_x();
    if !reduced {
        words = words.animate_layout().animated_changes().motion(SLIDE);
    }
    let active: Vec<(&str, &str, usize)> = [
        ("count", summary.subagents.as_str(), subs),
        ("scripts", summary.jobs.as_str(), scr),
        ("shells", summary.shells.as_str(), sh),
    ]
    .into_iter()
    .filter(|g| g.2 > 0)
    .collect();
    let style = CapsuleStyle { p, id, seen, reduced };
    let len = active.len();
    for (i, (key, label, n)) in active.into_iter().enumerate() {
        let sep = (i + 1 < len).then_some(summary.between.as_str());
        let is_trailing = i > 0 && i + 1 == len;
        words = words.child(capsule_group(&style, key, label, n, sep, is_trailing));
    }
    chip.child(words)
}

/// The capsule every pill over the composer shares (`[data-composer-pill]`,
/// `composer-lane.css:2-56`): 32 tall, 10 in, 8 between its parts, 8 pt corners (the Capsule
/// radius knob), filled like the composer and raised (`--v2-elevation-raised`); hover and
/// press lay their overlays on it. While its list is `open` it steps onto the list's layer
/// (layer 1, layer 2 in dark) with no overlay. The Capsule fill and ring knobs thin its
/// surface and hairline.
pub fn chip(host: &dyn SubagentsHost, p: &Pal, key: &str, label: String, open: bool) -> El {
    chip_with_knobs(host.knobs(), p, key, label, open)
}

/// [`chip`] parameterized directly by `knobs`, usable without a full [`SubagentsHost`].
pub fn chip_with_knobs(knobs: &Knobs, p: &Pal, key: &str, label: String, open: bool) -> El {
    chip_with_knobs_expanded(knobs, p, key, label, Some(open))
}

/// [`chip_with_knobs`] with an optional `aria-expanded` state; pass `None` for action-only pills.
pub fn chip_with_knobs_expanded(knobs: &Knobs, p: &Pal, key: &str, label: String, expanded: Option<bool>) -> El {
    let open = expanded.unwrap_or(false);
    let solid = knobs.get(&CAPSULE_FILL);
    let bg = match (open, p.dark) {
        (false, _) => session_view::composer::composer_fill(p),
        (true, false) => p.layer1,
        (true, true) => p.layer2,
    };
    let [far, near, ring, edge] = p.raised;
    let thin = |sh: rune::Shadow| rune::Shadow { color: sh.color.alpha(sh.color.a * solid), ..sh };
    let ring = rune::Shadow { color: p.border_muted.mix(ring.color, knobs.get(&CAPSULE_RING)), ..ring };
    let chip = row()
        .key(key)
        .role("button")
        .label(label)
        .focus_default(p)
        .h(session_view::jump::chip_height())
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(knobs.get(&CAPSULE_RADIUS))
        .fill(bg.alpha(bg.a * solid))
        .box_shadow(thin(far))
        .box_shadow(thin(near))
        .box_shadow(ring)
        .box_shadow(thin(edge));
    let chip = if let Some(expanded) = expanded { chip.expanded(expanded) } else { chip };
    if open { chip } else { chip.hover(p.hover).press(p.pressed) }
}

/// The capsule's list (`session-activity-panel`): a floating menu above the capsule, start
/// edges aligned, one 28pt row per running subagent with its model's provider logo (or fallback kind mark, `marks`), a named agent's badge
/// (none for the default `general`), its task in muted text, and its run time in a shared
/// right-aligned 11pt trailing column, then one per background script or shell with its mark
/// and command. The task fills the space before the trailing column and fades out where it's
/// cut once the menu reaches [`PANEL_W`], the width a shell's panel opens at, so a list with
/// shells in it opens at that width and drilling in doesn't jump. Hovering a row swaps its run
/// time for a Stop pill pinned to the same right edge that asks once more before it stops
/// anything (`shells_view::end`). Past 270pt the rows scroll inside the menu, fading only where
/// rows hide under its edge, and nothing draws outside it. Its corners are concentric with the
/// rows' (`PANEL_PAD` + `ROW_RADIUS`), the lit row on `row_active` as every popover's is.
pub fn panel<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    if !host.shells().activity.is_open() {
        return None;
    }
    if host.shells().activity.is_detail() {
        return shells_view::panel(host, p, id);
    }
    let layout = prepare_panel_layout(host, id)?;
    let clock = panel_clock(host);
    let mut list = col().key("activity-list").w_full().padding(PANEL_PAD);
    let mut names = layout.names.into_iter();
    for it in layout.items.iter() {
        let (parent, child, title, agent) = (id.to_owned(), it.session.clone(), it.label.clone(), it.agent.clone());
        let (visible, hover, stop_key) = (child.clone(), child.clone(), child.clone());
        let name = names.next().unwrap_or_else(|| subagent_name(it));
        let model = host.subagent_model(&it.session);
        let ms = (it.started > 0).then(|| clock - it.started);
        let end_el = shells_view::end(host, p, &it.session, activity::Kind::Subagent, ms, layout.time_w);
        let provider_icon = model.as_ref().and_then(|m| m.provider_icon);
        let lead = marks::subagent_lead(p, provider_icon, marks::subagent_dot(host, p, &it.session));
        list = list.child(
            build_subagent_row_shell(p, it, name, model.as_ref(), lead, end_el)
                .on_visible(move |s: &mut H, on, tx: &mut Tx| prefetch_on_visible(s, &visible, on, tx))
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| prefetch_on_hover(s, &hover, inside, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| open_child_instant(s, &parent, &child, &title, &agent, tx))
                .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| shells_view::stop_on_delete(s, &stop_key, activity::Kind::Subagent, ev, tx)),
        );
    }
    if !layout.items.is_empty() && (!layout.scripts.is_empty() || !layout.media.is_empty() || !layout.shell_items.is_empty()) {
        list = list.child(el().key("activity-sep").w_full().py(4.0).child(session_view::popover::divider(p, "rule")));
    }
    for sc in &layout.scripts {
        list = list.child(shells_view::script_row(host, p, sc, layout.time_w));
    }
    for m in &layout.media {
        list = list.child(shells_view::media_row(host, p, m, layout.time_w));
    }
    for sh in &layout.shell_items {
        list = list.child(shells_view::row_of(host, p, sh, layout.time_w));
    }
    // `MenuScroll` (`activity-chips.tsx:214`). What it holds comes in with the list, not on fades
    // of its own.
    let rows = session_view::scroller::scroller(format!("activity-scroll-{id}"))
        .bar(session_view::scroller::Bar::MenuScroll)
        .build::<H>(p, col().w_full().h(layout.h).scroll_edge_fade(12.0).scroll_margin(PANEL_PAD).instant_changes(), list);
    Some(build_panel_frame(host.knobs(), p, id, layout.width, layout.label, rows).on_press(|_: &mut H| {}))
}

struct PanelLayout {
    items: Rc<[Running]>,
    names: Vec<String>,
    scripts: Vec<jobs::Script>,
    media: Vec<jobs::Media>,
    shell_items: Vec<Shell>,
    time_w: f32,
    width: f32,
    h: f32,
    label: String,
}

/// Keep the same width from list to detail, leaving Rune's 8pt popover margin on both sides.
pub(crate) fn panel_width() -> f32 {
    rune::memo::window_width().map_or(PANEL_W, |w| (w - 16.0).clamp(0.0, PANEL_W))
}

fn prepare_panel_layout(host: &dyn SubagentsHost, id: &str) -> Option<PanelLayout> {
    let items = cache::running_subagents_rc(host, id);
    let scripts = jobs::scripts(host, id);
    let media = jobs::media(host, id);
    let shell_items: Vec<Shell> = shells::running_for(host, id).into_iter().cloned().collect();
    if items.is_empty() && scripts.is_empty() && media.is_empty() && shell_items.is_empty() {
        return None;
    }
    let clock = panel_clock(host);
    let starts = items.iter().map(|it| it.started).chain(scripts.iter().map(|sc| sc.started)).chain(media.iter().map(|m| m.started)).chain(shell_items.iter().map(|sh| sh.started));
    let time_w = shells_view::max_time_w(clock, starts);
    // A list with scripts or shells opens as wide as the detail panel, so drilling in doesn't
    // jump; skip measuring labels and commands whose natural width would be discarded.
    let (names, width) = if scripts.is_empty() && shell_items.is_empty() {
        // Parley shapes an empty string as a synthetic space for caret metrics (`full_width()` > 0),
        // so an unguarded `measure("")` would count a ghost width.
        let text_w = |t: &str, style| if t.is_empty() { 0.0 } else { rune::text::measure(t, &[], style, None).0 };
        let names: Vec<String> = items.iter().map(subagent_name).collect();
        // A named agent's badge and its gap, then the task: each row's own, with no shared column.
        let label_w = items.iter().zip(&names).map(|(it, name)| {
            let badge = if name.is_empty() { 0.0 } else { shells_view::badge_w(name) + 6.0 };
            badge + text_w(&it.label, UI)
        }).fold(0.0, f32::max);
        // A media row's file name, then its model and progress 6 after it.
        let media_w = |m: &jobs::Media| {
            text_w(&m.file, shells_view::COMMAND)
                + shells_view::media_detail(m).map_or(0.0, |d| 6.0 + text_w(&d, UI))
        };
        let span = label_w.max(media.iter().map(media_w).fold(0.0, f32::max));
        // Panel inset 4 + hairline 0.5, row inset 4, then the mark, the task and the shared
        // trailing column, 6 after the mark and 2 (`6 + END_GAP_EXTRA`) before the column.
        let natural = 2.0 * (PANEL_PAD + 0.5 + 4.0) + 16.0 + 6.0 + span + 6.0 + shells_view::END_GAP_EXTRA + shells_view::panel_end_w(time_w);
        (names, natural.clamp(PANEL_MIN_W, PANEL_W).ceil().min(panel_width()))
    } else {
        (Vec::new(), panel_width())
    };
    let n = items.len() + scripts.len() + media.len() + shell_items.len();
    let sep_h = if !items.is_empty() && (!scripts.is_empty() || !media.is_empty() || !shell_items.is_empty()) { 9.0 } else { 0.0 };
    let h = (n as f32 * panel_row() + sep_h + 2.0 * PANEL_PAD).min(PANEL_MAX_H);
    let label = activity::summary(items.len(), scripts.len() + media.len(), jobs::media_count(&media), shell_items.len()).label;
    Some(PanelLayout { items, names, scripts, media, shell_items, time_w, width, h, label })
}

/// The agent's name in its column: none for the default `general` agent (`events::agent_name`).
fn subagent_name(it: &Running) -> String {
    session_view::activity::events::agent_name(Some(&it.agent)).unwrap_or_default()
}

fn build_subagent_row_shell(p: &Pal, it: &Running, name: String, model: Option<&SubagentModel>, leading: El, end_el: El) -> El {
    // Leading 16x16 glyph is the model's provider logo when known (falling back to the subagent
    // kind glyph), matching Desktop (`activity-chips.tsx:373-387`, `opencode#68460`), with an
    // optional corner status dot for waiting or failed steps.
    let mut r = with_prefixed_key("sub-", &it.session, |k| row().key(k))
        .role("menuitem")
        .label(if name.is_empty() { it.label.clone() } else { format!("{name} {}", it.label) })
        .w_full()
        .h(panel_row())
        .px(4.0)
        .gap(6.0)
        .center_y()
        .radius(ROW_RADIUS)
        .focus_default(p)
        .hover(p.row_active)
        .hover_group_focus()
        .child(leading)
        // A `general` row's task sits right after the leading glyph; a named agent's compact badge
        // comes before its task.
        .children((!name.is_empty()).then(|| session_view::popover::badge(p, &name).key("agent")))
        .child(text(it.label.clone()).key("label").dir(rune::Direction::Auto).font(UI).color(p.muted).truncate_fade_width(shells_view::TITLE_FADE_EM).grow(1.0).shrink().min_w(0.0))
        .child(end_el);
    if let Some(m) = model {
        let mut tip = match &m.variant {
            Some(v) => format!("{} {}", m.name, opencode_kit::model::capitalize(v)),
            None => m.name.clone(),
        };
        if let Some(provider) = m.provider.as_deref().filter(|pr| !pr.is_empty() && !m.name.starts_with(*pr)) {
            tip = format!("{tip} · {provider}");
        }
        let side = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl { rune::Side::Right } else { rune::Side::Left };
        r = r.help(tip).help_side(side);
    }
    r
}

fn build_panel_frame(knobs: &Knobs, p: &Pal, id: &str, width: f32, label: String, rows: El) -> El {
    with_prefixed_key("activity-panel-", id, |k| col().key(k))
        .role("menu")
        .label(label)
        .above(format!("activity-chip-{id}"), 8.0)
        .w(width)
        .radius(PANEL_RADIUS)
        .fill(p.layer1)
        .elevate(p.floating)
        .clip_soft(0.0)
        .transition(session_view::popover::motion::transition(knobs, rune::Side::Top, rune::Align::Start))
        .child(rows)
}

/// A row coming on screen prefetches its session; one scrolling within the list asks nothing
/// more (`on_layout` would ask on every frame of the scroll).
fn prefetch_on_visible(host: &mut dyn SubagentsHost, id: &str, on: bool, tx: &mut Tx) {
    tx.live_only();
    if on {
        host.prefetch_session(id);
    }
}

fn prefetch_on_hover(host: &mut dyn SubagentsHost, id: &str, inside: bool, tx: &mut Tx) {
    tx.live_only();
    if inside {
        host.prefetch_session(id);
    }
}

fn open_child_instant(host: &mut dyn SubagentsHost, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
    tx.instant();
    open_child(host, parent, child, title, agent, tx);
}

pub(crate) const PANEL_PAD: f32 = 4.0;
/// A row's corners inside the list's 4 pt inset.
pub(crate) const ROW_RADIUS: f32 = 4.0;
/// The list's corners: concentric with its rows' (`popover::Look::radius`).
pub(crate) const PANEL_RADIUS: f32 = PANEL_PAD + ROW_RADIUS;
/// The list's width bounds; a shell's panel opens at the widest, so drilling in never jumps.
const PANEL_MIN_W: f32 = 240.0;
pub(crate) const PANEL_W: f32 = 420.0;
pub(crate) fn panel_row() -> f32 {
    if session_view::style::hover_none() { 44.0 } else { 28.0 }
}
/// Desktop's `max-height: min(270px, …)`.
const PANEL_MAX_H: f32 = 270.0;

/// The run time in the list: 11pt, tabular figures.
pub(crate) const ELAPSED: rune::TextStyle = rune::TextStyle::new(11.0, 440.0).lh(16.0).features("\"tnum\"");

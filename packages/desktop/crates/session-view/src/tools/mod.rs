//! A tool call's row inside a turn's open group, as Desktop draws it
//! (`session-ui/src/tools/tool-renderer.tsx`, `components/basic-tool.tsx`): a one-line trigger
//! (title, subtitle, `key=value` args), and under it, once pressed open, what the call did:
//! a shell's console, an edit's diff, a search's results, a failure's message.
//!
//! Each call shows in one of five phases, collapsed or expanded ([`Display`]). A call opens
//! while it runs only where Desktop lets it (`allowOpenWhilePending`: shell and execute), and
//! only when it has something to show. What it shows folds open and shut on the group's fold
//! spring (`disclosure::reveal`), the rows below sliding with it.
//! The host may add a button beside a row that opens what the call touched in its side panel
//! ([`TimelineHost::tool_row_action`]).
//!
//! A row builds again only when its call, its open parts or its look change ([`memo`]): the
//! console's text, a diff's lines and their colours are worked out once per change, not once
//! per commit.

pub mod codemode;
mod console;
mod details;
mod diff;
mod diff_cache;
pub mod error;
mod execute;
pub(crate) mod fallback;
mod files;
mod lists;
mod log;
pub mod media;
pub mod script;
pub mod secret;
pub(crate) mod plain;

use std::borrow::Cow;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{ToolPayload, ToolStatus, ToolSummary};
use rune::{El, col, el, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, INSTANT, TOOL_CODE, UI, arrow, readable};

pub(crate) use console::{MAX_H as CONSOLE_MAX_H, current_output, current_output_len, script_console};
mod activity;
pub use activity::{CallActivity, owns_call};
pub use console::{console_open, follow as shell_follow};
pub use details::{is_open as details_open, on_key as details_key, overlay as details_overlay};
pub use files::{draws_card as file_draws_card, group as file_group, is_file_tool, shut_files};
pub(crate) use execute::{enter_viewable_pass, flat_output_prefix, has_error as execute_has_error, has_script_output, is_output_open as is_execute_output_open, shown_calls};
pub use execute::script_output_text;
pub(crate) use log::INLINE as LOG_INLINE;

/// Approximate UI-thread heap bytes retained in tool-view TLS caches
/// (`FLAT_CALLS_CACHE` + `OPEN_DIFFS` + `DIFF_PREP_CACHE` + `EDIT_COUNTS`/`CHAINED_COUNTS` +
/// `VIEWABLE` + `LOG_CACHE` + `HIGHLIGHT_CACHE` + `turns::codemode::cache::CACHE`).
pub fn tls_cache_bytes() -> usize {
    execute::flat_calls_cache_bytes()
        .saturating_add(files::open_diffs_cache_bytes())
        .saturating_add(diff_cache::cache_bytes())
        .saturating_add(files::counts_cache_bytes())
        .saturating_add(execute::viewable_cache_bytes())
        .saturating_add(log::cache_bytes())
        .saturating_add(console::highlight_cache_bytes())
        .saturating_add(crate::turns::codemode::cache_bytes())
}

pub(crate) fn rest_trim(keep_sessions: Option<&[&str]>, full_rest: bool) {
    execute::viewable_rest_trim(keep_sessions);
    execute::rest_trim(full_rest);
    files::rest_trim(full_rest);
    diff_cache::rest_trim(full_rest);
    log::rest_trim(full_rest);
    console::rest_trim(full_rest);
    crate::turns::codemode::rest_trim(full_rest);
}

pub(crate) fn trim_diff_caches() {
    files::rest_trim(false);
    diff_cache::rest_trim(false);
}

pub(crate) fn forget_sessions(session_ids: &[String]) {
    plain::forget_viewable_sessions(session_ids);
    files::forget_sessions(session_ids);
    diff_cache::rest_trim(false);
}
pub(crate) use lists::{column_below, column_min};
pub use lists::{read_group, skill_group, skill_name};
pub use plain::strip_ansi;

pub(crate) fn preview_words<S: TimelineHost>(p:&Pal, head:&str)->El {log::visible::<S>(p,head,TOOL_CODE,p.muted,true,20.0)}

pub(crate) fn raw_output<S: TimelineHost>(s: &S, session: &str, id: &str) -> Option<String> {
    console::with_call(s, session, id, |c| console::current_output(s, &c).into_owned())
}

/// Unchanged lines around each change in a diff of two texts: jsdiff's default, which Desktop's
/// text diffs keep (`createTwoFilesPatch`, Pierre's `parseDiffFromFile`), where `git diff` keeps
/// three.
pub const TEXT_CONTEXT: u32 = 4;

/// A tool call, as its part has it.
#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub status: &'a ToolStatus,
    pub payload: &'a ToolPayload,
}

impl<'a> Call<'a> {
    #[inline]
    pub fn from_payload(id: &'a str, name: &'a str, status: &'a ToolStatus, payload: &'a ToolPayload) -> Self {
        Self { id, name, status, payload }
    }

    #[inline]
    pub fn summary(&self) -> &'a ToolSummary {
        self.payload.summary()
    }

    #[inline]
    pub fn is_stopped(&self) -> bool {
        crate::activity::rules::stopped_summary(self.status, self.summary())
    }

    #[inline]
    pub fn is_script_error(&self) -> bool {
        self.name == "execute" && self.summary().script_error
    }
}

/// What the rows of one group share.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    /// The session the calls are in: their paths are relative to its directory.
    pub session: &'a str,
    /// The turn is still running. A call a finished or stopped turn left pending or running is
    /// [`Phase::Stopped`]: it never shimmers, so an idle window draws nothing.
    pub live: bool,
    /// How far below the timeline's top a header in these calls sticks, as Desktop's
    /// `--sticky-accordion-top` says: under an open group's header, else at the top.
    pub sticky: f32,
}

/// Where a call is in its run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The model is still writing the call.
    Pending,
    Running,
    /// Pending or running when its turn ended: it never finished.
    Stopped,
    Completed,
    Errored,
}

/// Whether a call shows what it did under its trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fold {
    Collapsed,
    Expanded,
}

/// How a call's row draws: its phase, and whether it is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Display {
    pub phase: Phase,
    pub fold: Fold,
    /// A body the reader is closing still folds shut: it stays mounted under its row's clip
    /// until the fold lands, then it drops.
    pub shutting: bool,
}

impl Display {
    /// Call `c`'s display: open when it was opened, or by default (a shell, where Timeline
    /// detail expands shells), and `opens` says it may be.
    pub fn of<S: TimelineHost>(s: &S, cx: Ctx, c: &Call, opens: bool) -> Self {
        let phase = match c.status {
            ToolStatus::Pending if cx.live => Phase::Pending,
            ToolStatus::Running if cx.live => Phase::Running,
            ToolStatus::Pending | ToolStatus::Running => Phase::Stopped,
            ToolStatus::Completed => Phase::Completed,
            ToolStatus::Error => Phase::Errored,
        };
        let disclosure = key(c.id);
        let open = opens && crate::disclosure::is_open(s, &disclosure, default_open(s, c));
        // A body springing shut stays mounted under its row's clip until the fold lands, so it
        // slides away with the height rather than vanishing from the frame the press lands in.
        let shutting = opens && !open && crate::disclosure::is_shutting(s, &disclosure);
        let fold = if open { Fold::Expanded } else { Fold::Collapsed };
        Display { phase, fold, shutting }
    }

    /// Still being written or running: its title shimmers.
    pub fn busy(self) -> bool {
        matches!(self.phase, Phase::Pending | Phase::Running)
    }

    pub fn open(self) -> bool {
        self.fold == Fold::Expanded
    }

    /// Whether what it opened draws now: open, or folding shut under its row's clip.
    pub fn mounted(self) -> bool {
        self.open() || self.shutting
    }
}

/// Whether call `c` shows open until pressed (`contentDefaultOpen`): a shell where Timeline
/// detail expands shells, and a call failed where its category is hidden.
pub fn default_open<S: TimelineHost>(s: &S, c: &Call) -> bool {
    let d = s.timeline_detail();
    let category = crate::detail::tool_category(c.name);
    let is_failed = crate::activity::rules::failed_summary(c.name, c.status, c.summary());
    if d.placement(category) == crate::detail::Placement::Hidden && is_failed {
        return true;
    }
    category == crate::detail::Category::Shell && c.name != "execute" && d.expanded(category)
}

/// Whether `status` is still under way in a turn that is `live`.
pub fn busy(status: &ToolStatus, live: bool) -> bool {
    live && matches!(status, ToolStatus::Pending | ToolStatus::Running)
}

/// The key that holds call `id` open in [`TimelineHost::expanded`].
pub fn key(id: &str) -> String {
    format!("tool:{id}")
}

/// The key that holds part `part` of call `id` open: one file of a patch, a nested call of an
/// execute, its output.
pub fn sub_key(id: &str, part: impl std::fmt::Display) -> String {
    format!("tool:{id}/{part}")
}

/// Whether call `c` shows a body below its 28 pt trigger line (so its visual foot sits at its
/// box's bottom rather than 6 pt inside the trigger), with `after_changes` indicating whether a
/// flat `execute` call's Output row moved after its script file changes (`opencode#66509`).
pub fn shows_body_with<S: TimelineHost>(s: &S, cx: Ctx, c: &Call, after_changes: bool) -> bool {
    let is_shell_msg = c.summary().shell_message;
    let cx = if is_shell_msg { Ctx { live: true, ..cx } } else { cx };
    let script_error = c.is_script_error();
    if *c.status == ToolStatus::Error && (script_error || c.name != "execute") && !c.is_stopped() {
        return crate::disclosure::is_open(s, &key(c.id), default_open(s, c));
    }
    match c.name {
        "shell" if is_shell_msg => {
            let (st, exit) = (c.summary().meta_status(), c.summary().exit());
            let has_err = matches!(st, Some("timeout" | "killed"))
                || (st == Some("exited") && exit.is_some_and(|e| e != 0));
            has_err || console::current_output_len(s, c) > log::INLINE || Display::of(s, cx, c, true).open()
        }
        "shell" | "bash" => console::current_output_len(s, c) > log::INLINE || Display::of(s, cx, c, true).open(),
        "execute" if s.full_codemode(cx.session) && !s.flatten_code_mode() => {
            execute::shows_flat_body(&as_flat_execute(c), after_changes)
        }
        "execute" => false,
        "edit" | "multiedit" | "write" | "patch" | "apply_patch" => files::draws_card(c),
        "websearch" => {
            let opens = !busy(c.status, cx.live)
                && (output_len(c) > 8192 || websearch_has_urls(c));
            Display::of(s, cx, c, opens).open()
        }
        name if media::media_tool(name).is_some() => media::shows_body(s, cx, c),
        name if crate::turns::codemode::split_tool_namespace(name).is_some() => {
            let sum = c.summary();
            let opens = codemode::mcp_expandable(s, cx.session, sum, name, sum.repeat_count());
            Display::of(s, cx, c, opens).open()
        }
        _ => false,
    }
}

/// The row of call `c` inside its group, with what it shows open under it, built again only
/// when what it shows changes. Shimmering titles stay cached because `working::shimmer` uses
/// clock-free `LoopSpec::slide`, preserving smooth `LoopTrack` animation on memo hits.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    view_with(s, p, cx, c, false)
}

/// Like [`view`]; `after_changes` moves a flat `execute` script's Output row after its file
/// changes (`opencode#66509`).
pub fn view_with<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, after_changes: bool) -> El {
    // A shell command run from the composer runs whether or not its session does: its title
    // shimmers while the command runs (`SessionShellMessage` passes its own status).
    let is_shell_msg = c.summary().shell_message;
    let cx = if is_shell_msg { Ctx { live: true, ..cx } } else { cx };
    let build = || {
        // A call stopped by the user or interrupted by a sibling error renders as its own tool row
        // rather than a failure card (`ToolDisplay`'s `stopped`, `opencode#68000`).
        let script_error = c.is_script_error();
        if *c.status == ToolStatus::Error && (script_error || c.name != "execute") && !c.is_stopped() {
            return error::card(s, p, cx.session, c);
        }
        match c.name {
            "shell" if is_shell_msg => shell_message(s, p, cx, c),
            "shell" | "bash" => console::shell(s, p, cx, c),
            // Under `full_codemode`, keep scripts as one flat Execute block (`tool-display.tsx:84,102`,
            // `opencode#67434`); a stopped flat script draws as completed rather than failed.
            "execute" if s.full_codemode(cx.session) && !s.flatten_code_mode() => {
                execute::execute(s, p, cx, &as_flat_execute(c), after_changes)
            }
            "execute" => codemode::script_tool(s, p, cx, c),
            crate::turns::codemode::CODEMODE_SEARCH_TOOL => codemode::codemode_search_tool(s, p, cx, c),
            crate::turns::codemode::CODEMODE_LLM_TOOL => codemode::codemode_llm_tool(s, p, cx, c),
            "edit" | "multiedit" | "write" | "patch" | "apply_patch" => files::group(s, p, cx, &[*c]),
            "read" if c.summary().repeat_count().is_some() => codemode::repeated_read_tool(s, p, cx, c),
            "read" => lists::read(s, p, cx, c),
            "list" | "glob" | "grep" => lists::search(s, p, cx, c),
            "webfetch" => lists::webfetch(s, p, cx, c),
            "websearch" => lists::websearch(s, p, cx, c),
            "skill" => lists::skill_group(s, p, cx, &[*c]),
            name if media::media_tool(name).is_some() => media::tool(s, p, cx, c),
            name if crate::turns::codemode::split_tool_namespace(name).is_some() => codemode::mcp_tool(s, p, cx, c),
            _ => lists::generic(s, p, cx, c),
        }
    };
    cached_with(s, p, cx, &[*c], after_changes, (0, 0), build)
}

/// A shell command run from the composer (`SessionShellMessage`): its shell call, and under it
/// the error card of a command that timed out, was cancelled or exited with another code than 0.
fn shell_message<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let call = col().key("shell-message");
    let call = if Display::of(s, cx, c, true).open() { call.self_start() } else { call.w_full() };
    let call = call.child(console::shell(s, p, cx, c));
    let sum = c.summary();
    let error = match sum.meta_status() {
        Some("timeout") => opencode_i18n::t!("ui.tool.shell.timeout").to_string(),
        Some("killed") => opencode_i18n::t!("ui.tool.shell.cancelled").to_string(),
        Some("exited") => match sum.exit().filter(|&e| e != 0) {
            Some(code) => opencode_i18n::t!("ui.tool.shell.exit", code = code.to_string()).to_string(),
            None => return call,
        },
        _ => return call,
    };
    let id = format!("{}-error", c.id);
    let cmd = sum.command().unwrap_or("");
    let err_payload = ToolPayload::new(c.name, serde_json::json!({ "command": cmd }), opencode_kit::model::tool_error_metadata(&error));
    let failed = Call::from_payload(&id, c.name, &ToolStatus::Error, &err_payload);
    // Desktop's card stays shut until pressed (`ToolErrorCard` without `defaultOpen`); the
    // command and its card are as wide as the wider of them.
    let wide = lists::column_min(s, cx.session, error::shut_width(s, cx.session, &failed));
    call.min_w(wide).child(error::card_with(s, p, cx.session, &failed, false, 24.0))
}

/// `build` for `calls`, kept until one of them, the parts of them held open, their copy
/// buttons, the host's buttons beside them or the look changes.
pub fn cached<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call], build: impl FnOnce() -> El) -> El {
    cached_with(s, p, cx, calls, false, (0, 0), build)
}

pub(super) fn cached_tag<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call], tag: (u8, u64), build: impl FnOnce() -> El) -> El {
    cached_with(s, p, cx, calls, false, tag, build)
}

fn cached_with<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call], after_changes: bool, tag: (u8, u64), build: impl FnOnce() -> El) -> El {
    let Some(first) = calls.first() else { return col() };
    // Media tool rows reflect live image decode, video/audio playback, job progress, and prose dedup state.
    if calls.iter().any(|c| media::media_tool(c.name).is_some()) {
        return build();
    }
    let _viewable_pass = execute::enter_viewable_pass();
    let mut h = std::hash::DefaultHasher::new();
    let shimmer_knobs = cx.live.then(|| crate::knobs::working_shimmer_knobs(s.knobs()));
    let fold_knobs = (crate::disclosure::springing(s), s.knobs().get(&crate::disclosure::FOLD_SPEED).to_bits());
    (cx.session, cx.live, cx.sticky.to_bits(), crate::scroller::device_scale().to_bits(), p.theme, p.generation, p.dark, (opencode_i18n::locale().id(), opencode_i18n::direction() as u8), [crate::style::hover_none(), s.reduced_motion(), s.software_decorative_reduced()], s.session_directory(cx.session), s.timeline_detail(), fold_knobs).hash(&mut h);
    shimmer_knobs.hash(&mut h);
    let flatten = s.flatten_code_mode();
    let flat = s.full_codemode(cx.session) && !flatten;
    (s.full_codemode(cx.session), flatten, after_changes, tag).hash(&mut h);
    let expanded = s.expanded();
    let any_touched = !expanded.none_touched();
    for c in calls {
        (c.id, c.name, std::mem::discriminant(c.status), s.tool_row_action_version(c.id)).hash(&mut h);
        (c.summary().input.input_hash, c.summary().metadata_hash).hash(&mut h);
        if flat && c.name == "execute" {
            execute::shown_calls(s, c.id).hash(&mut h);
        } else if flatten && let Some(sid) = c.summary().source_call_id() {
            execute::can_view_code(s, cx.session, sid).hash(&mut h);
        }
        // The output the host read from the call's shell (`console::follow`). Include
        // `shell_output_version` so rolling tails capped at 64 KiB still invalidate inner memos.
        if let Some((id, _)) = console::follow(c, |_| false) {
            (true, s.shell_output_version(), s.shell_output(id).map(str::len)).hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        // Each part of it the reader touched, and how it stands: open, shut or folding shut
        // read apart from one another, and from one never touched (a shut that opens by default
        // must rebuild as shut the moment its fold lands, or its console never unmounts).
        if any_touched {
            expanded.stamp_parts("tool:", c.id, "").hash(&mut h);
            expanded.stamp_matching(|k| {
                k.strip_prefix(crate::disclosure::DIFF_GAP_PREFIX)
                    .and_then(|r| r.strip_prefix(cx.session))
                    .and_then(|r| r.strip_prefix(":tool:"))
                    .and_then(|r| r.strip_prefix(c.id))
                    .is_some_and(|t| t.is_empty() || t.starts_with('/') || t.starts_with('-'))
            }).hash(&mut h);
        }
        crate::copied::stamp_containing(s, c.id).hash(&mut h);
    }
    // The memo keys its root with its own id, so the row keeps its keys one level down.
    rune::memo(format!("tm-{}", first.id), h.finish(), || col().w_full().child(build()))
}

/// A trigger's words: Desktop's `TriggerTitle`.
#[derive(Default)]
pub struct Trigger {
    /// Shimmers while the call runs.
    pub title: Cow<'static, str>,
    /// Desktop's compact tools (shell, execute): a medium title, 6 pt gaps and a 16 pt arrow
    /// box. The rest set their title in the regular weight inside a group, 8 pt from the words
    /// after it.
    pub compact: bool,
    pub subtitle: Option<String>,
    pub console_command: bool,
    pub args: Vec<String>,
    /// "(3 matches)" after a dot, from a search's count.
    pub matches: Option<String>,
    /// The subtitle in the code font (a shell's command).
    pub code: bool,
    /// A link in the subtitle's place (a fetch's URL).
    pub link: Option<El>,
    /// A tag at the end of the line, and whether it reads as a failure: how a command ended when
    /// it did not succeed (`timeline-next/tools/shell.tsx`'s `shellOutcome`).
    pub tag: Option<(String, bool)>,
}

/// What a trigger does when pressed.
pub enum Press {
    /// Nothing: the call has nothing more to show.
    None,
    /// Opens and closes the call (or part of it) kept open under this key.
    Toggle(String),
}

/// A call's trigger line: the trigger itself, keyed `tool-{id}` (its words, and the arrow when it
/// opens: on hover, or while open), and beside it, as siblings rather than inside the trigger's
/// button, the call's own `action` and the host's side-panel button, shown while the tool is
/// hovered (Desktop's `basic-tool-action`). Wrap it with [`disclosure`] or [`still`], which
/// make the tool the hover group those buttons follow.
// Public tool trigger builder kept stable for callers across apps and features.
#[allow(clippy::too_many_arguments)]
pub fn trigger<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, d: Display, t: Trigger, press: Press, action: Option<El>) -> El {
    trigger_line(s, p, cx, c, d, t, press, action).0
}

/// Also report whether a tag, repeat count or action takes space beside the command.
#[allow(clippy::too_many_arguments)]
fn trigger_line<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, d: Display, t: Trigger, press: Press, action: Option<El>) -> (El, bool) {
    let id = format!("tool-{}", c.id);
    let gap = if t.compact { 6.0 } else { 8.0 };
    // A row reads like a group's label (`timeline-next.css`, rows in an opened group): the tool
    // muted, what it worked on bright, counts muted, all at one weight.
    let mut words = row().key("words").gap(gap).center_y().shrink().min_w(0.0).child_exit(rune::Transition::none()).child(title(s, p, &t.title, UI, d));
    if t.console_command {
        words = words.child(el().key("command-slot").grow(1.0).min_w(0.0).h(TOOL_CODE.line_px()));
    }
    // Match official `basic-tool.css:107-110, 152-155` (`white-space: nowrap; overflow: hidden`)
    // by collapsing line breaks before `truncate_fade`, so multi-line inputs (such as MCP/plugin
    // tool args) cannot expand vertically out of this fixed 28 pt row and paint over neighbours.
    if let Some(sub) = t.subtitle.map(plain::one_line_owned).filter(|x| !x.is_empty()) {
        // `basic-tool.css:111` sets `font-variant-numeric: tabular-nums` (inherited under
        // `message-part.css:1438`), which in Inter widens digits and operators (`=`, `/`, `*`).
        let font = if t.code { TOOL_CODE } else { UI.features("\"tnum\"") };
        // A command reads left to right in any window; a path, a pattern or a task's words read
        // their own way, and fade at their own end.
        let dir = if t.code { rune::Direction::Ltr } else { rune::Direction::Auto };
        let sub_el = readable(p, text(sub).key("subtitle").dir(dir).font(font).color(p.text).truncate_fade()).shrink().min_w(0.0);
        // Intentionally align the monospace command onto the sans label's baseline (`basic-tool.css:79`,
        // `shell-submessage.css:5`) rather than copying `timeline-next.css:713-717`'s `vertical-align: top`
        // CSS line-box workaround, which leaves OpenMono sitting 1-2 px above Inter.
        words = words.child(if t.code { crate::style::align_baseline(sub_el, UI, font) } else { sub_el });
    }
    for (k, a) in t.args.into_iter().enumerate() {
        let a = plain::one_line_owned(a);
        if a.is_empty() {
            continue;
        }
        // `basic-tool.css:157`: `font-variant-numeric: tabular-nums` on tool arguments.
        words = words.child(readable(p, text(a).key(format!("arg-{k}")).dir(rune::Direction::Auto).font(UI.features("\"tnum\"")).color(p.text).truncate_fade()).shrink().min_w(0.0));
    }
    if let Some(l) = t.link {
        words = words.child(l);
    }
    if let Some(m) = t.matches {
        let dot = el().key("dot").size(6.0, 6.0).center().child(el().size(2.25, 2.25).radius(1.125).fill(p.icon_muted));
        words = words.child(dot).child(text(m).key("matches").font(UI).color(p.muted));
    }
    let badge = codemode::repeat_badge(p, c.summary().repeat_count());
    let decorated = t.tag.is_some() || badge.is_some();
    if let Some((label, danger)) = t.tag {
        words = words.child(crate::activity::tag(p, &label, danger));
    }
    if let Some(badge) = badge { words = words.child(badge); }
    let mut button = row().key(id.clone()).h(28.0).gap(if t.compact { 6.0 } else { 0.0 }).center_y().shrink().min_w(0.0).frame_motion(INSTANT);
    // packages/session-ui/src/timeline-next/tools/shell.tsx moves the command into
    // the open console. Unlike basic-tool.css's content-sized trigger, keep its
    // arrow at the trailing edge: the command returning under a fading chevron
    // would otherwise move the chevron a command's width in one frame.
    if t.console_command {
        button = button.grow(1.0);
        // A growth row carries its first child's top shift to its siblings. Reserve the
        // command's line height even with only the shorter title left in the trigger.
        words = words.grow(1.0).h(TOOL_CODE.line_px());
    }
    button = button.child(words);
    if let Press::Toggle(k) = press {
        let glyph = if t.console_command && crate::disclosure::springing(s) {
            let angle = if d.open() { 0.0 } else { -std::f32::consts::FRAC_PI_2 };
            crate::style::turn_icon_spring(arrow(p, true), angle, crate::disclosure::fold(s.knobs()))
        } else {
            arrow(p, d.open())
        };
        let a = el().key("arrow").w(if t.compact { 16.0 } else { 24.0 }).h(24.0).center().frame_motion(INSTANT).child(glyph);
        // The closed command is painted through an inert viewport. Give the
        // disclosure its visible context without mounting another text node.
        let mut label = t.title.into_owned();
        if t.console_command && !d.open() && let Some(command) = c.summary().command() {
            let (preview, more) = plain::one_line_prefix(command, 256);
            label.push_str(": ");
            label.push_str(&preview);
            if more { label.push('…'); }
        }
        button = button
            .child(a.group_opacity(if d.open() || crate::style::hover_none() { 1.0 } else { 0.0 }, 1.0))
            .role("button")
            .label(label)
            .expanded(d.open())
            .radius(4.0)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(HOVER_FADE, HOVER_FADE)
            .on_press(crate::disclosure::set::<S>(k, default_open(s, c), id));
    }
    let code_act = source_execute_code_action(s, p, cx.session, c);
    let host = s.tool_row_action(p, cx.session, c);
    let actions: Vec<El> = action.into_iter().chain(code_act).chain(host).collect();
    let line = row().key("line").w_full().h(28.0).gap(2.0).center_y();
    let decorated = decorated || !actions.is_empty();
    (action_line(line, button, actions), decorated)
}

pub(crate) fn as_flat_execute<'a>(c: &'a Call<'a>) -> Call<'a> {
    if c.is_stopped() { Call { status: &ToolStatus::Completed, ..*c } } else { *c }
}

pub(super) fn action_line(line: El, button: El, actions: Vec<El>) -> El {
    if actions.is_empty() {
        line.child(button.grow(1.0))
    } else {
        line.justify_between().child(button).child(row().key("actions").gap(2.0).center_y().children(actions))
    }
}

fn title<S: TimelineHost>(s: &S, p: &Pal, t: &str, font: rune::TextStyle, d: Display) -> El {
    if d.busy() {
        return crate::working::shimmer(s, p, t, font).key("title");
    }
    text(t.to_owned()).key("title").font(font).color(p.muted)
}

/// Hover-only `</>` button that opens `ExecuteDetails` for the parent `execute` script of a
/// flattened row when `flatten_code_mode` is enabled (`ExecuteCodeAction`,
/// `packages/session-ui/src/timeline-next/tools/script.tsx:52-97`, `opencode#67515`).
pub(super) fn source_execute_code_action<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call) -> Option<El> {
    if !s.flatten_code_mode() {
        return None;
    }
    if c.name == "execute" && !c.is_script_error() {
        return None;
    }
    let source_id = c.summary().source_call_id()?;
    let viewable = execute::can_view_code(s, session, source_id);
    viewable.then(|| execute::view_code_button::<S>(p, session, source_id).ml(4.0))
}

/// A tool with nothing to open: its trigger line, the hover group its buttons follow.
pub fn still(line: El) -> El {
    col().w_full().hover_group_focus().hover_motion(INSTANT, INSTANT).child(line)
}

/// What an open call shows, under its trigger: `rail` insets it 12, as Desktop insets a tool's
/// content; a shell's console and a file's diff run full width.
pub fn body(content: El, rail: bool, gap: f32) -> El {
    let b = col().key("body").w_full().pt(gap).child(content);
    if rail { b.pl(12.0) } else { b }
}

/// A trigger line, and `content` under it while open, folding open and shut; the whole tool is
/// the hover group its buttons follow.
pub fn disclosure<S: TimelineHost>(s: &S, line: El, d: Display, content: impl FnOnce() -> El) -> El {
    let c = col().w_full().hover_group_focus().hover_motion(INSTANT, INSTANT).child(line);
    if !d.mounted() {
        return c;
    }
    let body = crate::disclosure::reveal(s.knobs(), content());
    // Shutting, the body's height drops on the press frame so the row springs at once, while
    // what it showed stays painted under the row's clip until the fold lands. The wrapper is
    // there open and shut alike, so the body never remounts on its way out.
    c.child(crate::disclosure::body_slot(body, d.shutting))
}

/// The call's text result: what it streams while running, else what it returned.
pub fn output<'a>(c: &Call<'a>) -> std::borrow::Cow<'a, str> {
    c.payload.output(c.status).unwrap_or(std::borrow::Cow::Borrowed(""))
}

/// Bounded UTF-8 prefix of [`output`] (at most `max_bytes` bytes), streaming only the leading
/// bytes when compressed instead of inflating multi-MB payloads.
pub fn output_prefix<'a>(c: &Call<'a>, max_bytes: usize) -> std::borrow::Cow<'a, str> {
    c.payload.output_prefix(c.status, max_bytes).unwrap_or(std::borrow::Cow::Borrowed(""))
}

/// Uncompressed byte length of [`output`] in O(1) without decompressing.
#[inline]
pub fn output_len(c: &Call<'_>) -> usize {
    c.payload.output_len(c.status)
}

/// Whether a `websearch` call's `<= 8192 B` output contains any URL, using the precomputed
/// summary bit for settled payloads so collapsed/offscreen rows decompress 0 bytes.
pub(super) fn websearch_has_urls(c: &Call) -> bool {
    if *c.status == ToolStatus::Running {
        !plain::urls(&output(c)).is_empty()
    } else {
        c.summary().output_has_urls()
    }
}

/// The last part of a path.
pub fn file_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `path` inside the session's `directory`, relative to it, as Desktop's `relativizeProjectPath`.
/// On Windows paths, compares drive letters case-insensitively and treats `/` and `\` as equal
/// separators so e.g. `c:\repo` matches `C:\repo`.
pub fn relative<'a>(path: &'a str, directory: Option<&str>) -> &'a str {
    let Some(dir) = directory.filter(|d| !d.is_empty() && *d != "/" && *d != "\\") else { return path };
    let win = is_windows_path(dir);
    let dir = dir.trim_end_matches(['/', '\\']);
    let rest = if win { strip_windows_prefix(path, dir) } else { path.strip_prefix(dir) };
    match rest {
        Some("") => "",
        Some(r) => r.strip_prefix('/').or_else(|| win.then(|| r.strip_prefix('\\')).flatten()).unwrap_or(path),
        None => path,
    }
}

fn is_windows_path(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || s.contains('\\')
}

fn strip_windows_prefix<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let (pb, db) = (path.as_bytes(), dir.as_bytes());
    if pb.len() < db.len() || !path.is_char_boundary(db.len()) {
        return None;
    }
    let drive = db.len() >= 2 && db[0].is_ascii_alphabetic() && db[1] == b':';
    for (i, (&p, &d)) in pb.iter().zip(db.iter()).enumerate() {
        let eq = if i == 0 && drive {
            p.eq_ignore_ascii_case(&d)
        } else if d == b'\\' || d == b'/' {
            p == b'\\' || p == b'/'
        } else {
            p == d
        };
        if !eq {
            return None;
        }
    }
    Some(&path[db.len()..])
}

/// `path` relative to session `session`'s directory.
pub fn session_relative<'a, S: TimelineHost>(s: &S, session: &str, path: &'a str) -> &'a str {
    relative(path, s.session_directory(session))
}

/// The directory a search ran in, relative to the session's, as its subtitle shows it; `"/"` for
/// the session's own root directory (`displayFolder`, `tool-renderer.tsx`, `#65460`).
pub fn directory<S: TimelineHost>(s: &S, session: &str, path: &str) -> Option<String> {
    let rel = session_relative(s, session, path);
    Some(if rel.is_empty() { "/".to_owned() } else { rel.to_owned() })
}

/// Bounded thread-local FIFO lookup helper shared across small on-demand diff and `toolCalls` caches.
pub(crate) fn fifo_cache<K, V: Clone>(
    slot: &'static std::thread::LocalKey<std::cell::RefCell<VecDeque<(K, V)>>>,
    cap: usize,
    matches: impl Fn(&K) -> bool,
    make: impl FnOnce() -> (K, V),
) -> V {
    slot.with_borrow_mut(|cache| {
        if let Some((_, v)) = cache.iter().find(|(k, _)| matches(k)) {
            return v.clone();
        }
        let (k, v) = make();
        if cache.len() >= cap {
            cache.pop_front();
        }
        cache.push_back((k, v.clone()));
        v
    })
}

pub(crate) type ByteLruSlot<K, V> = std::thread::LocalKey<std::cell::RefCell<VecDeque<(K, usize, V)>>>;

/// Bounded thread-local LRU lookup helper with both entry-count and byte budgets.
/// Single entries whose own `bytes > max_bytes` are returned directly without caching or evicting
/// smaller entries.
pub(crate) fn byte_lru_cache<K, V: Clone>(
    slot: &'static ByteLruSlot<K, V>,
    registered: &'static std::thread::LocalKey<std::cell::Cell<bool>>,
    on_rest: fn(),
    cap: usize,
    max_bytes: usize,
    matches: impl Fn(&K) -> bool,
    make: impl FnOnce() -> (K, usize, V),
) -> V {
    registered.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(on_rest);
        }
    });
    slot.with_borrow_mut(|cache| {
        if let Some(pos) = cache.iter().position(|(k, _, _)| matches(k))
            && let Some(entry) = cache.remove(pos)
        {
            let out = entry.2.clone();
            cache.push_back(entry);
            return out;
        }
        let (k, bytes, v) = make();
        if cap == 0 || bytes > max_bytes {
            return v;
        }
        let mut total: usize = cache.iter().map(|(_, b, _)| *b).fold(0, usize::saturating_add);
        while (cache.len() >= cap || total.saturating_add(bytes) > max_bytes)
            && let Some((_, old_b, _)) = cache.pop_front()
        {
            total = total.saturating_sub(old_b);
        }
        cache.push_back((k, bytes, v.clone()));
        v
    })
}

pub(super) fn byte_lru_rest_trim<K, V>(
    slot: &'static ByteLruSlot<K, V>,
    full_rest: bool,
    maint_cap: usize,
    maint_bytes: usize,
) {
    slot.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if full_rest {
            cache.clear();
            cache.shrink_to_fit();
            return;
        }
        cache.retain(|(_, b, _)| *b <= maint_bytes);
        let mut total: usize = cache.iter().map(|(_, b, _)| *b).fold(0, usize::saturating_add);
        while (cache.len() > maint_cap || total > maint_bytes)
            && let Some((_, old_b, _)) = cache.pop_front()
        {
            total = total.saturating_sub(old_b);
        }
        if cache.is_empty() {
            cache.shrink_to_fit();
        } else if cache.capacity() > cache.len().max(2).saturating_mul(2) {
            let len = cache.len();
            cache.shrink_to(len);
        }
    });
}

pub(super) fn byte_lru_cache_bytes<K, V>(slot: &'static ByteLruSlot<K, V>) -> usize {
    slot.with(|cell| {
        cell.try_borrow().map_or(0, |v| {
            v.capacity()
                .saturating_mul(std::mem::size_of::<(K, usize, V)>())
                .saturating_add(v.iter().fold(0usize, |a, (_, b, _)| a.saturating_add(*b)))
        })
    })
}

/// "1 file", "3 files" (`ui.common.file`).
pub fn files_count(n: usize) -> String {
    format!("{n} {}", opencode_i18n::plural_text(opencode_i18n::plural_key!("ui.common.file"), n as u64))
}

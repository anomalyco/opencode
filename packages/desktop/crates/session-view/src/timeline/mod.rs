//! Shared virtualized session timeline: message rows, assistant turn folding, streamed line
//! reveal, disclosure glides, scroll follower, and edge fades (`p255`).

use std::rc::Rc;

use opencode_kit::model::{self, Message, Part, Transcript};
use rune::{El, Tx};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::turns::Entry;

pub mod attachments;
mod chrome;
mod delivery;
mod dividers;
pub mod fork_origin;
pub(crate) mod group_hash;
pub(crate) mod lru;
mod notice_hash;
pub mod parts;
pub mod pose;
mod projection;
pub mod rhythm;
mod row_build;
mod row_height;
mod shell_shape;
mod span;
mod spec;
mod stamp_cache;
pub(crate) mod stream_prefix;
pub mod tail;
mod tls;
mod turn_cache;
mod turn_of;
mod user_large;
pub mod user_markdown;
mod wrap;

pub use dividers::divider_runs;
pub use fork_origin::ForkSource;
pub use parts::*;
pub use pose::NEAR_TOP_PT;
pub use projection::{
    Projection, ProjectionIter, TurnMeta, is_climbing as projection_climbing,
    poll as projection_poll, rows, wanted_for as projection_wanted_for,
};
pub(crate) use row_height::{
    held_width, hold_layout_rects, keep_layout_rect, math_version_tracked, note_math_changed,
};
pub(crate) use shell_shape::{ShellEventRowShape, shell_event_row_shape, steps_render_solo};
pub use spec::*;
pub use tail::*;
pub use tls::tls_cache_bytes;
pub(crate) use tls::{forget_sessions, rest_trim, retain_sessions};
pub use turn_cache::turn_rows;
pub use turn_of::turn_of;
pub(crate) use turn_of::{forget_turn_of, rest_turn_of, turn_of_cache_bytes};

thread_local! {
    pub static ROW_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static EAGER_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Updates visible-row recall state and requests a commit on sticky-clamp flips or when a
/// *running* subagent row enters the viewport (even if a completed subagent row was already in
/// view), refreshing cached drawn state and re-arming any disarmed timer for overscan rows.
#[inline(never)]
fn handle_visible_rows(
    s: &dyn timeline_ops::TimelineOps,
    session: &str,
    marks: &crate::recall::Marks,
    specs: &Rc<Projection>,
    shown: std::ops::Range<usize>,
) -> bool {
    let check_subagent = s.timeline_tiles() && s.has_running_subagent(session);
    let had_running = check_subagent
        && s.drawn_running_subagent(session, false).unwrap_or_else(|| marks.has_drawn_subagent_row());
    chrome::update_visible_rows(marks, specs, shown);
    let sticky = marks.sync_clamped_sticky_for_commit();
    let now_running = check_subagent
        && s.drawn_running_subagent(session, !had_running).unwrap_or_else(|| marks.has_drawn_subagent_row());
    sticky || (!had_running && now_running)
}

/// Whether `session`'s transcript is already fully projected (no unprojected tail slicing pending).
/// Used to gate `at_end` in `timeline_fx_stamp` so scrolling 1 px off/onto bottom on a settled,
/// already-projected transcript invalidates zero `fade_inputs` bits.
pub fn is_fully_projected<S: TimelineHost>(s: &S, session: &str) -> bool {
    projection::cached_fully_projected(s.transcript_source_id(), session)
        .unwrap_or_else(|| s.with_transcript(session, |t| t.messages.len() <= projection::FIRST) == Some(true))
}

/// Logical input ranges visited by reply discovery, not Markdown parser bytes.
/// `full` is the work of visiting every eligible source from byte zero.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReplyScans {
    pub full: u64,
    pub visited: u64,
    pub resumed: u64,
    pub cold: u64,
}

thread_local! {
    static REPLY_SCANS: std::cell::Cell<ReplyScans> = const {
        std::cell::Cell::new(ReplyScans { full: 0, visited: 0, resumed: 0, cold: 0 })
    };
}

pub fn take_reply_scans() -> ReplyScans {
    REPLY_SCANS.take()
}

fn record_reply_scan(start: usize, len: usize) {
    let mut scans = REPLY_SCANS.get();
    scans.full += len as u64;
    scans.visited += (len - start) as u64;
    scans.resumed += u64::from(start != 0);
    scans.cold += u64::from(start == 0);
    REPLY_SCANS.set(scans);
}

pub fn timeline_reset_row_builds() {
    ROW_BUILDS.set(0);
}

pub fn timeline_row_builds() -> usize {
    ROW_BUILDS.get()
}

/// The shell ID of a composer (`!`) shell command message (`Message::Note`).
fn user_shell_id(m: &Message) -> Option<&str> {
    let Message::Note { step, .. } = m else {
        return None;
    };
    step.parts.iter().find_map(|p| match p {
        Part::Tool(t) => t.payload.summary().shell_id().filter(|id| !id.is_empty()),
        _ => None,
    })
}

/// The shell ID carried by a non-subagent finished shell notice.
fn finished_shell_id(n: &model::Notice) -> Option<&str> {
    match &n.kind {
        model::NoticeKind::Finished(f) if !f.subagent => {
            f.shell.as_deref().filter(|id| !id.is_empty())
        }
        _ => None,
    }
}

/// Lazily indexed composer (`!`) shell IDs in a transcript slice, so shell completion notices
/// echoing a user shell message (`echoesUserShell`, `timeline-next/rules.ts`) are skipped in
/// O(1) without scanning transcripts that have no shell notices.
pub(crate) struct UserShells<'a> {
    messages: &'a [Message],
    ids: Option<std::collections::HashSet<&'a str>>,
}

impl<'a> UserShells<'a> {
    pub(crate) fn new(messages: &'a [Message]) -> Self {
        Self {
            messages,
            ids: None,
        }
    }

    pub(crate) fn echoes(&mut self, n: &model::Notice) -> bool {
        let Some(shell_id) = finished_shell_id(n) else {
            return false;
        };
        let ids = self
            .ids
            .get_or_insert_with(|| self.messages.iter().filter_map(user_shell_id).collect());
        ids.contains(shell_id)
    }
}

/// Whether `n` is a shell completion notice echoing a composer (`!`) shell command (`Message::Note`)
/// already present in `messages` (`echoesUserShell`, `timeline-next/rules.ts`).
pub(crate) fn echoes_user_shell(n: &model::Notice, messages: &[Message]) -> bool {
    let Some(shell_id) = finished_shell_id(n) else {
        return false;
    };
    messages.iter().any(|m| user_shell_id(m) == Some(shell_id))
}

/// A turn's messages as its entries, one for each: its steps, the notices that fold with its
/// work, and what it passes over.
pub fn entries<'a>(messages: &'a [Message], detail: &crate::detail::Detail) -> Vec<Entry<'a>> {
    entries_in(messages, messages, detail)
}

/// `O(1)` check whether `n` echoes a composer (`!`) shell command in `t.messages[..shown]`.
#[inline]
pub(crate) fn echoes_user_shell_in(t: &Transcript, shown: usize, n: &model::Notice) -> bool {
    finished_shell_id(n).is_some_and(|shell_id| t.has_user_shell_before(shell_id, shown))
}

/// Like [`entries`], checking echoed composer-shell notices against the full visible transcript
/// `all` so a delivered notice in a later turn or span still sees its originating `Message::Note`.
pub(crate) fn entries_in<'a>(
    all: &[Message],
    messages: &'a [Message],
    detail: &crate::detail::Detail,
) -> Vec<Entry<'a>> {
    let mut user_shells = UserShells::new(all);
    messages
        .iter()
        .map(|m| match m {
            Message::Assistant(a) => Entry::Step(a),
            Message::Note { step, .. } => Entry::Step(step),
            Message::Notice(n) if matches!(n.kind, model::NoticeKind::Idle(_)) => Entry::Idle,
            Message::Notice(n) if user_shells.echoes(n) => Entry::Skip,
            Message::Notice(n) if crate::detail::notice_folds(n, detail) => Entry::Notice(n),
            _ => Entry::Skip,
        })
        .collect()
}

/// Like [`entries_in`], using `t`'s `O(1)` user-shell index over `t.messages[..shown]`.
pub(crate) fn entries_for<'a>(
    t: &Transcript,
    shown: usize,
    messages: &'a [Message],
    detail: &crate::detail::Detail,
) -> Vec<Entry<'a>> {
    messages
        .iter()
        .map(|m| match m {
            Message::Assistant(a) => Entry::Step(a),
            Message::Note { step, .. } => Entry::Step(step),
            Message::Notice(n) if matches!(n.kind, model::NoticeKind::Idle(_)) => Entry::Idle,
            Message::Notice(n) if echoes_user_shell_in(t, shown, n) => Entry::Skip,
            Message::Notice(n) if crate::detail::notice_folds(n, detail) => Entry::Notice(n),
            _ => Entry::Skip,
        })
        .collect()
}

/// A turn heading's words take at most this many characters of the prompt.
const TURN_WORDS: usize = 80;

/// What a reader hears of a turn: "Prompt 3 of 12: " and the prompt's first line, cut to
/// [`TURN_WORDS`] characters. Its heading's name, and what Previous and Next message say. While
/// older messages aren't loaded (`more`), the total from the start isn't known, so the place is
/// counted forward across the currently loaded prompts ("Prompt 3 of 12 loaded: ").
pub fn turn_words((turn, turns): (usize, usize), more: bool, text: &str) -> String {
    let first: String = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(TURN_WORDS)
        .collect();
    if more {
        return opencode_i18n::t!(
            "rune.a11y.turnFromEnd",
            turn = turn,
            turns = turns,
            text = first
        );
    }
    opencode_i18n::t!("rune.a11y.turn", turn = turn, turns = turns, text = first)
}

/// Position-only heading for a user prompt (`"Prompt 3 of 12"` / `"Prompt 3 of 12 loaded"`),
/// avoiding repeating the prompt body that follows in browse mode. Previous/Next message
/// announcements keep calling [`turn_words`] with the prompt snippet.
pub(crate) fn turn_heading_words((turn, turns): (usize, usize), more: bool) -> String {
    let raw = if more {
        opencode_i18n::t!("rune.a11y.turnFromEnd", turn = turn, turns = turns, text = "")
    } else {
        opencode_i18n::t!("rune.a11y.turn", turn = turn, turns = turns, text = "")
    };
    raw.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\u{2066}'..='\u{2069}' | ':' | '\u{ff1a}' | '\u{1366}' | '\u{055d}' | '\u{17d6}' | '-')
    })
    .to_owned()
}

/// Desktop's `tailSize`, the room under the timeline's last row (`virtualizer.tsx:156-160`, its
/// `paddingEnd`): 36 pt Working lane, 14 pt gap, 32 pt activity pill (44 on touch) and 10 pt
/// composer gap. The run's turn's tail (`tail::turn_tail`) holds the Working lane, and
/// activity pills float inside the rest so they never push rows above or double-count the lane.
const TAIL: f32 = 92.0;
/// Viewport multiplier kept mounted either side of the timeline's virtual window.
/// Paired with a `0.25` vp refill edge, `0.75` vp per side doubles uninterrupted `PoseOnly`
/// scroll travel (`0.25` -> `0.50` vp) while keeping per-refill Markdown shaping tightly bounded.
pub(crate) const BOTTOM_OVERSCAN: f32 = 0.75;
/// Row-count ceiling for keeping all virtualized timeline rows mounted for native assistive clients.
const NATIVE_AT_MOUNT_CAP: usize = 200;
/// Overscan multiplier (matches Rune's `MAX_OVERSCAN`) for larger native assistive timelines.
const NATIVE_AT_OVERSCAN: f32 = 8.0;

/// Shared environment captured once behind `Rc` by `timeline()`'s virtual-list closures
/// (`on_visible_rows`, row keys, row builder, known heights, and unmeasured estimates) so every
/// `line_reveal` / streaming frame allocates one shared capture instead of 4-5 redundant
/// `Rc<Projection>` / `Rc<Marks>` / `String` clones.
struct TimelineVirtualEnv {
    id: std::rc::Rc<str>,
    focus_key: std::rc::Rc<str>,
    specs: std::rc::Rc<Projection>,
    marks: std::rc::Rc<crate::recall::Marks>,
    row_ctx: stamp_cache::TimelineRowCtx,
    pal: Pal,
    sticky: f32,
    layout: row_height::LayoutInfo,
    est: Option<(f32, Option<Box<str>>)>,
}

mod timeline_ops {
    use std::rc::Rc;

    use opencode_kit::model::Transcript;
    use rune::{El, SelectionChange, Tx};
    use rune_knobs::Knobs;

    use super::row_build::RowShell;
    use super::row_height::{self, LayoutInfo};
    use super::stamp_cache::{self, CacheHit, CacheWrite, TimelineRowCtx};
    use super::{
        Pal, Projection, RowSpec, TimelineHost, TimelineVirtualEnv, build_virtual_slot_ops,
        estimate_virtual_height_ops, handle_visible_rows, measure_virtual_height_ops, parts, pose,
        release_selection_stick_bottom, rows,
    };
    use crate::compaction::Beside;
    use crate::jump::Ends;
    use crate::recall::Marks;

    pub(super) trait TimelineOps: 'static {
        fn knobs(&self) -> &Knobs;
        fn software_decorative_reduced(&self) -> bool;
        fn rows(&self, t: &Transcript) -> Rc<Projection>;
        fn assistive(&self) -> bool;
        fn screen_reader(&self) -> bool;
        fn inside_root_document(&self) -> bool;
        fn ends(&self) -> &Ends;
        fn more_above(&self, id: &str) -> bool;
        fn partial_output(&self, id: &str) -> Option<&str>;
        fn loading_error(&self, id: &str) -> Option<&str>;
        fn fade_floor(&self, min_lane: f32) -> f32;
        fn session_title(&self, id: &str) -> Option<String>;
        fn is_running(&self, id: &str) -> bool;
        fn latest_copy(&self, t: &Transcript) -> Option<usize>;
        fn timeline_tiles(&self) -> bool;
        fn has_running_subagent(&self, session: &str) -> bool;
        fn drawn_running_subagent(&self, session: &str, wake: bool) -> Option<bool>;
        fn is_primary_session(&self, id: &str) -> bool;
        fn layout(&self, p: &Pal, sk: &str, primary: bool) -> LayoutInfo;
        fn row_ctx(&self, p: &Pal, id: &str, t: Option<&Transcript>, a: (f32, u64, f32, Option<usize>)) -> TimelineRowCtx;
        fn settling_row(&self, id: &str) -> Option<Box<str>>;
        fn has_transcript_version(&self, id: &str) -> bool;
        fn heights_version(&self, id: &str, specs: &Projection, marks: &Marks, layout: u64) -> u64;
        fn estimates_version(&self, id: &str, specs: &Projection, layout: u64, sr: Option<&str>) -> u64;
        fn build_eager_row(&self, r: &RowSpec, p: &Pal, t: &Transcript, specs: &Projection, info: (f32, Option<usize>)) -> El;
        fn preview_words(&self, p: &Pal, head: &str) -> El;
        fn visit_transcript(&self, id: &str, f: &mut dyn FnMut(&Transcript));
        fn host_version(&self, r: &RowSpec, session: &str) -> u64;
        fn stamp_lookup(&self, t: &Transcript, r: &RowSpec, env: &TimelineVirtualEnv, find_ver: u64) -> Option<CacheHit>;
        fn hold_math(&self);
        fn build_unmemoized(&self, r: &RowSpec, env: &TimelineVirtualEnv, t: &Transcript) -> El;
        fn shape(&self, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64>;
        fn prefix_shape(&self, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64>;
        fn build_with(&self, r: &RowSpec, env: &TimelineVirtualEnv, t: &Transcript, shell: Option<RowShell<'_>>, write: Option<CacheWrite>) -> El;
        fn gap_height(&self, h: f32, d: Option<Beside>) -> f32;
        fn estimate(&self, t: &Transcript, r: &RowSpec, env: &TimelineVirtualEnv, col_w: f32, sr: Option<&str>) -> Option<f32>;
        fn attach_selection(&self, el: El, scroll_key: Rc<str>) -> El;
        fn attach_visible_rows(&self, el: El, id: Rc<str>, marks: Rc<Marks>, specs: Rc<Projection>) -> El;
        fn attach_virtual_rows(&self, el: El, n: usize, env: Rc<TimelineVirtualEnv>) -> El;
        fn attach_virtual_heights(&self, el: El, env: Rc<TimelineVirtualEnv>) -> El;
        fn attach_virtual_estimates(&self, el: El, env: Rc<TimelineVirtualEnv>) -> El;
        fn attach_copy(&self, btn: El, session: Rc<str>) -> El;
        fn attach_retry(&self, btn: El, session: Rc<str>) -> El;
        fn attach_viewport_events(&self, el: El, near_id: Rc<str>) -> El;
    }

    const _: Option<&dyn TimelineOps> = None;

    impl<S: TimelineHost> TimelineOps for S {
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn software_decorative_reduced(&self) -> bool { <S as TimelineHost>::software_decorative_reduced(self) }
        fn rows(&self, t: &Transcript) -> Rc<Projection> { rows(self, t) }
        fn assistive(&self) -> bool { <S as TimelineHost>::assistive(self) }
        fn screen_reader(&self) -> bool { <S as TimelineHost>::screen_reader(self) }
        fn inside_root_document(&self) -> bool { <S as TimelineHost>::inside_root_document(self) }
        fn ends(&self) -> &Ends { <S as TimelineHost>::ends(self) }
        fn more_above(&self, id: &str) -> bool { <S as TimelineHost>::more_above(self, id) }
        fn partial_output(&self, id: &str) -> Option<&str> { <S as TimelineHost>::partial_output(self, id) }
        fn loading_error(&self, id: &str) -> Option<&str> { <S as TimelineHost>::loading_error(self, id) }
        fn fade_floor(&self, min_lane: f32) -> f32 { crate::jump::fade(self, min_lane) }
        fn session_title(&self, id: &str) -> Option<String> { <S as TimelineHost>::session_title(self, id) }
        fn is_running(&self, id: &str) -> bool { <S as TimelineHost>::run_state(self, id).is_running() }
        fn latest_copy(&self, t: &Transcript) -> Option<usize> { parts::latest_copy_message(self, t) }
        fn timeline_tiles(&self) -> bool { <S as TimelineHost>::timeline_tiles(self) }
        fn has_running_subagent(&self, session: &str) -> bool { <S as TimelineHost>::has_running_subagent(self, session) }
        fn drawn_running_subagent(&self, session: &str, wake: bool) -> Option<bool> { <S as TimelineHost>::drawn_running_subagent(self, session, wake) }
        fn is_primary_session(&self, id: &str) -> bool { crate::genui::is_primary_session(self, Some(id)) }
        fn layout(&self, p: &Pal, sk: &str, primary: bool) -> LayoutInfo { row_height::layout(self, p, sk, primary) }
        fn row_ctx(&self, p: &Pal, id: &str, t: Option<&Transcript>, (sticky, layout, fade, latest): (f32, u64, f32, Option<usize>)) -> TimelineRowCtx {
            TimelineRowCtx::new(self, p, id, t, sticky, layout, fade, latest)
        }
        fn settling_row(&self, id: &str) -> Option<Box<str>> { row_height::settling_row(self, id) }
        fn has_transcript_version(&self, id: &str) -> bool { <S as TimelineHost>::transcript_version(self, id).is_some() }
        fn heights_version(&self, id: &str, specs: &Projection, marks: &Marks, layout: u64) -> u64 { row_height::heights_version(self, id, specs, marks, layout) }
        fn estimates_version(&self, id: &str, specs: &Projection, layout: u64, sr: Option<&str>) -> u64 { row_height::estimates_version(self, id, specs, layout, sr) }
        fn build_eager_row(&self, r: &RowSpec, p: &Pal, t: &Transcript, specs: &Projection, (fade, latest): (f32, Option<usize>)) -> El { r.build(self, p, t, specs, fade, latest) }
        fn preview_words(&self, p: &Pal, head: &str) -> El { crate::tools::preview_words::<S>(p, head) }
        fn visit_transcript(&self, id: &str, f: &mut dyn FnMut(&Transcript)) { let _ = <S as TimelineHost>::with_transcript(self, id, f); }
        fn host_version(&self, r: &RowSpec, session: &str) -> u64 { r.host_version(self, session) }
        fn stamp_lookup(&self, t: &Transcript, r: &RowSpec, env: &TimelineVirtualEnv, find_ver: u64) -> Option<CacheHit> { stamp_cache::lookup(self, t, r, &env.specs, &env.row_ctx, find_ver) }
        fn hold_math(&self) { if let Some(m) = <S as TimelineHost>::math_client(self) { m.hold(); } }
        fn build_unmemoized(&self, r: &RowSpec, env: &TimelineVirtualEnv, t: &Transcript) -> El { r.build_unmemoized(self, &env.pal, t, &env.specs, env.row_ctx.fade, env.row_ctx.latest_copy) }
        fn shape(&self, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> { row_height::shape(self, t, r, layout) }
        fn prefix_shape(&self, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> { row_height::prefix_shape(self, t, r, layout) }
        fn build_with(&self, r: &RowSpec, env: &TimelineVirtualEnv, t: &Transcript, shell: Option<RowShell<'_>>, write: Option<CacheWrite>) -> El {
            r.build_with(self, &env.pal, t, &env.specs, &env.row_ctx, shell, write)
        }
        fn gap_height(&self, h: f32, d: Option<Beside>) -> f32 { RowSpec::gap_height(self, h, d) }
        fn estimate(&self, t: &Transcript, r: &RowSpec, env: &TimelineVirtualEnv, col_w: f32, sr: Option<&str>) -> Option<f32> {
            row_height::estimate(self, t, r, col_w, env.row_ctx.fold_user, env.row_ctx.wrap_code, sr)
        }
        fn attach_selection(&self, el: El, scroll_key: Rc<str>) -> El {
            el.on_selection_change(move |s: &mut S, change: &SelectionChange, tx: &mut Tx| {
                release_selection_stick_bottom(&scroll_key, change, tx);
                <S as TimelineHost>::on_timeline_selection_change(s, change, tx);
            })
        }
        fn attach_visible_rows(&self, el: El, id: Rc<str>, marks: Rc<Marks>, specs: Rc<Projection>) -> El {
            el.on_visible_rows(move |s: &mut S, shown| handle_visible_rows(s, &id, &marks, &specs, shown))
        }
        fn attach_virtual_rows(&self, el: El, n: usize, env: Rc<TimelineVirtualEnv>) -> El {
            let env_key = Rc::clone(&env);
            el.virtual_rows_key_with(
                n,
                80.0,
                move |_: &S, i, emit| emit(env_key.specs.get(i).map_or("", |r| r.key.as_str())),
                move |s: &S, i| build_virtual_slot_ops(s, &env, i),
            )
        }
        fn attach_virtual_heights(&self, el: El, env: Rc<TimelineVirtualEnv>) -> El {
            el.virtual_row_heights(move |s: &S, i| measure_virtual_height_ops(s, &env, i))
        }
        fn attach_virtual_estimates(&self, el: El, env: Rc<TimelineVirtualEnv>) -> El {
            el.virtual_row_estimates(move |s: &S, i| estimate_virtual_height_ops(s, &env, i))
        }
        fn attach_copy(&self, btn: El, session: Rc<str>) -> El {
            btn.on_press(move |s: &mut S, tx: &mut Tx| {
                if let Some(part) = <S as TimelineHost>::partial_output(s, &session) { tx.copy(part.to_owned()); }
            })
        }
        fn attach_retry(&self, btn: El, session: Rc<str>) -> El {
            btn.on_press(move |s: &mut S, tx: &mut Tx| <S as TimelineHost>::retry_loading(s, &session, tx))
        }
        fn attach_viewport_events(&self, el: El, near_id: Rc<str>) -> El {
            el.on_key(<S as TimelineHost>::on_timeline_key)
                .on_near_top_if(pose::NEAR_TOP_PT, move |s: &mut S, near| <S as TimelineHost>::on_timeline_near_top(s, &near_id, near))
        }
    }
}

#[inline]
fn with_transcript_ops<R>(s: &dyn timeline_ops::TimelineOps, id: &str, f: impl FnOnce(&Transcript) -> R) -> Option<R> {
    let (mut out, mut f) = (None, Some(f));
    s.visit_transcript(id, &mut |t| if let Some(f) = f.take() { out = Some(f(t)); });
    out
}

#[inline(never)]
fn build_transcript_row(s: &dyn timeline_ops::TimelineOps, t: &Transcript, i: usize, r: &RowSpec, env: &TimelineVirtualEnv) -> El {
    let highlighted = env.row_ctx.highlighted_row.as_deref() == Some(r.key.as_str());
    chrome::build_virtual_row_in_transcript(
        r, i, &env.specs, &env.marks, &env.pal, &env.focus_key, highlighted,
        &chrome::VirtualRowHooks {
            find_row_version: &|_| s.host_version(r, &t.session),
            stamp_lookup: &|find_ver| s.stamp_lookup(t, r, env, find_ver),
            hold_math: &|| s.hold_math(),
            build_unmemoized: &|| s.build_unmemoized(r, env, t),
            shape: &|| s.shape(t, r, env.layout),
            build_with: &|shell, write| s.build_with(r, env, t, shell, write),
        },
    )
}

#[inline(never)]
fn build_virtual_slot_ops(s: &dyn timeline_ops::TimelineOps, env: &TimelineVirtualEnv, i: usize) -> El {
    chrome::build_virtual_slot(
        env, i,
        &|r| with_transcript_ops(s, &env.id, |t| s.build_with(r, env, t, None, None)),
        &|r| with_transcript_ops(s, &env.id, |t| build_transcript_row(s, t, i, r, env)),
    )
}

#[inline(never)]
fn measure_virtual_height_ops(s: &dyn timeline_ops::TimelineOps, env: &TimelineVirtualEnv, i: usize) -> Option<f32> {
    chrome::measure_virtual_height(
        env, i,
        &|h, d| s.gap_height(h, d),
        &|r, full| with_transcript_ops(s, &env.id, |t| env.marks.height_for(&r.key, || {
            if full { s.shape(t, r, env.layout) } else { s.prefix_shape(t, r, env.layout) }
        })).flatten(),
    )
}

#[inline(never)]
fn estimate_virtual_height_ops(s: &dyn timeline_ops::TimelineOps, env: &TimelineVirtualEnv, i: usize) -> Option<f32> {
    chrome::estimate_virtual_height(env, i, &|r, col_w, sr| {
        with_transcript_ops(s, &env.id, |t| s.estimate(t, r, env, col_w, sr)).flatten()
    })
}

/// The timeline, running down to the composer under the pills' `lane` (`jump::over`): at its end
/// its last row stands over the lane, clear of the fade into the composer. When `header` is
/// `Some(hdr)`, mounts `hdr` directly inside `scroll-{id}` to preserve the legacy caller contract
/// (prefer [`timeline_with_top`] with a stationary sibling overlay for `PoseOnly`).
#[inline]
pub fn timeline<S: TimelineHost>(s: &S, p: &Pal, id: &str, t: Option<&Transcript>, lane: f32, header: Option<El>) -> El {
    let top = if header.is_some() { crate::style::HEADER_H } else { 0.0 };
    timeline_inner_ops(s, p, id, t, (lane, top, View::Interactive(header)))
}

/// The timeline with an explicit top header clearance `top` (`HEADER_H` when a stationary
/// identity header sits above the viewport, else `0.0`).
#[inline]
pub fn timeline_with_top<S: TimelineHost>(s: &S, p: &Pal, id: &str, t: Option<&Transcript>, lane: f32, top: f32) -> El {
    timeline_inner_ops(s, p, id, t, (lane, top, View::Interactive(None)))
}

/// The host handles activation; the preview keeps its own virtual rows and scrollport.
pub fn preview<S: TimelineHost>(s: &S, p: &Pal, id: &str, t: Option<&Transcript>, lane: f32, top: f32) -> El {
    timeline_inner_ops(s, p, id, t, (lane, top, View::Preview))
}

enum View {
    Interactive(Option<El>),
    Preview,
}

#[inline(never)]
fn timeline_inner_ops(
    s: &dyn timeline_ops::TimelineOps, p: &Pal, id: &str, t: Option<&Transcript>, (lane, top, view): (f32, f32, View),
) -> El {
    let (header, interactive) = match view {
        View::Interactive(header) => (header, true),
        View::Preview => (None, false),
    };
    let t = t.filter(|_| !s.ends().due(id));
    let primary = s.is_primary_session(id);
    let (prep, stack_base) = chrome::prepare_timeline(
        p, id, (t.is_some(), lane, top, header.is_some(), primary),
        &chrome::TimelinePrepHooks {
            knobs: &|| s.knobs(),
            software_decorative_reduced: &|| s.software_decorative_reduced(),
            build_specs: &|| t.map(|t| s.rows(t)).unwrap_or_default(),
            assistive: &|| s.assistive(),
            screen_reader: &|| s.screen_reader(),
            inside_root_document: &|| s.inside_root_document(),
            ends: &|| s.ends(),
            more_above: &|| s.more_above(id),
            has_partial_output: &|| s.partial_output(id).is_some(),
            fade_floor: &|| s.fade_floor(crate::jump::lane(true).max(lane)),
            session_title: &|| s.session_title(id),
            is_running: &|| s.is_running(id),
        },
    );
    let mut stack = prep.marks.stack(
        s.attach_selection(stack_base, Rc::clone(&prep.scroll_key))
            .whole_rows()
            .growth(prep.growth_spec),
    );
    let latest_copy = t.and_then(|t| s.latest_copy(t));
    if prep.eager && let Some(t) = t {
        stack = s.attach_visible_rows(stack, Rc::clone(&prep.session_id), Rc::clone(&prep.marks), Rc::clone(&prep.specs));
        stack = chrome::append_eager_rows(stack, &prep.marks, &prep.specs, &|r| {
            s.build_eager_row(r, p, t, &prep.specs, (prep.word_fade, latest_copy))
        });
    } else if t.is_some() {
        let vp = chrome::prepare_virtual_env(
            p, &prep,
            &chrome::VirtualEnvHooks {
                layout: &|sk| s.layout(p, sk, primary),
                row_ctx: &|layout| s.row_ctx(p, id, t, (prep.sticky, layout, prep.word_fade, latest_copy)),
                settling_row: &|| s.settling_row(id),
                has_transcript_version: &|| s.has_transcript_version(id),
                heights_version: &|specs, marks, layout| s.heights_version(id, specs, marks, layout),
                estimates_version: &|specs, layout, sr| s.estimates_version(id, specs, layout, sr),
            },
        );
        let vis = s.attach_visible_rows(stack, Rc::clone(&vp.env.id), Rc::clone(&vp.env.marks), Rc::clone(&vp.env.specs));
        stack = chrome::configure_virtual_stack(
            s.attach_virtual_rows(vis, vp.n, Rc::clone(&vp.env)),
            vp.version,
            prep.native_assistive,
        );
        if vp.has_stable {
            stack = s.attach_virtual_heights(stack, Rc::clone(&vp.env));
            if let Some(hv) = vp.heights_ver { stack = stack.virtual_row_heights_version(hv); }
            if vp.has_est {
                stack = s.attach_virtual_estimates(stack, vp.env);
                if let Some(ev) = vp.estimates_ver { stack = stack.virtual_row_estimates_version(ev); }
            }
        }
    }
    if t.is_none() {
        stack = chrome::append_loading_state(p, stack, &chrome::LoadingHooks {
            partial_output: &|| s.partial_output(id),
            loading_error: &|| s.loading_error(id),
            attach_copy: &|btn| s.attach_copy(btn, Rc::clone(&prep.session_id)),
            preview_words: &|head| s.preview_words(p, head),
            attach_retry: &|btn| s.attach_retry(btn, Rc::clone(&prep.session_id)),
        });
    }
    let stack = if interactive { stack } else { stack.inert() };
    let viewport = chrome::timeline_viewport_shell(&prep.marks, prep.scroll_key, top, header, prep.more_above, prep.assistive, stack);
    if interactive { s.attach_viewport_events(viewport, prep.session_id) } else { viewport }
}

/// Transcript `t`'s rows, top to bottom, projected afresh ([`rows`] keeps them while what they
/// read holds).
#[allow(dead_code)]
pub(crate) fn project<S: TimelineHost>(s: &S, t: &Transcript) -> Vec<RowSpec> {
    let inputs = span::Inputs::read(s, t);
    span::project(s, t, &inputs, 0..inputs.shown(), true).flatten()
}

/// A selection made in the timeline stops it following its end, as new rows would scroll the
/// selection, and the Quote toolbar or comment editor standing by it, away (Desktop's timeline
/// `onClick`: "Following would scroll a selection away", `virtualizer.tsx:1231-1234`). Arriving
/// back at the end follows again (`crate::follow`).
#[inline(never)]
fn release_selection_stick_bottom(scroll_key: &str, change: &rune::SelectionChange, tx: &mut Tx) {
    if !change.dragging() && change.selection().is_some_and(|sel| !sel.text().is_empty()) {
        tx.release_stick_bottom(scroll_key);
    }
}

/// The first message of transcript `t`'s row keyed `key`, if it has one.
pub fn row_message<S: TimelineHost>(s: &S, t: &Transcript, key: &str) -> Option<usize> {
    let rows = rows(s, t);
    chrome::row_message_in(&rows, t, key)
}

/// Projects only the single prompt-bounded span around hot message `mi` (`O(1 turn)`) instead of
/// forcing a full-transcript `projection::rows(s, t)` during `session_pages.poll` / `land_place`.
fn has_row_in_span<S: TimelineHost>(s: &S, t: &Transcript, mi: usize, key: &str) -> bool {
    let inp = span::Inputs::read(s, t);
    if mi >= inp.shown() {
        return false;
    }
    let bounds = chrome::span_bounds_for(t, inp.shown(), mi);
    let last = bounds.end == inp.shown();
    span::project(s, t, &inp, bounds, last)
        .chunks
        .iter()
        .any(|c| c.iter().any(|r| r.key == key))
}

/// Whether transcript `t` has a row keyed `key`: answers unambiguous message-keyed rows (`u-`,
/// `ui-`, `d-`, `cmp-`, `t-`, `e-`, `td-`, `th-`, `tail-`, non-switch `n-`) via `TranscriptIndex`
/// in O(1) or a single local turn span, falling back to authoritative `rows(s, t)` for switch
/// notices (which can collapse across blank prompts) and ambiguous tool-call / `c-*` keys.
pub fn has_row<S: TimelineHost>(s: &S, t: &Transcript, key: &str) -> bool {
    let revert = s.session_revert(&t.session);
    let inbox = revert.is_none().then(|| s.inbox_for(&t.session)).flatten();
    let detail = s.timeline_detail();
    match chrome::has_row_fast(t, revert, inbox, &detail, key) {
        chrome::HasRowFast::Exact(v) => v,
        chrome::HasRowFast::CheckSpan(mi) => has_row_in_span(s, t, mi, key),
        chrome::HasRowFast::Fallback => rows(s, t).iter().any(|r| r.key == key),
    }
}

/// The keys of a transcript's rows, top to bottom.
pub fn row_keys<S: TimelineHost>(s: &S, t: &Transcript) -> Vec<String> {
    rows(s, t).iter().map(|r| r.key.clone()).collect()
}

/// A prompt's attachments (`attachments`), in a row 8 above its bubble. Returns the room over
/// its bubble: 4 in a run (`above`), 8 under its pictures or where it starts the session, else
/// 16 (`rhythm` knows what it stands under). With `older` messages still to land above it
/// doesn't start the session.
pub fn prompt_images(out: &mut Vec<RowSpec>, id: &str, older: bool, above: bool) -> f32 {
    prompt_images_in(out, id, older, above)
}

pub(super) fn prompt_images_in(out: &mut Vec<RowSpec>, id: &str, older: bool, above: bool) -> f32 {
    let start = out.is_empty() && !older;
    let gallery = attachments::any(id);
    if gallery {
        let pt = if start { 8.0 } else { 16.0 };
        out.push(RowSpec {
            key: format!("ui-{id}"),
            content: RowContent::UserImages {
                id: id.to_owned(),
                pt,
            },
            streaming: false,
        });
    }
    if above {
        4.0
    } else if start || gallery {
        8.0
    } else {
        16.0
    }
}

/// Space above a turn's row (`rhythm` respaces it under a row it knows), as Desktop spaces assistant parts (`session-timeline-row.tsx:696-700`):
/// none under the prompt but a text part's own 24 (`message-part.css:569-571`), 8 between two
/// tools, 16 before anything else.
pub fn part_gap(prev: Option<bool>, tool: bool) -> f32 {
    match prev {
        None if !tool => 24.0,
        None => 0.0,
        Some(true) if tool => 8.0,
        Some(_) => 16.0,
    }
}

/// An abort or interruption, which Desktop doesn't report as an error: the turn's tail says
/// Interrupted instead (`tail::turn_tail`).
pub fn interrupted(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    bytes.windows(5).any(|w| w.eq_ignore_ascii_case(b"abort"))
        || bytes
            .windows(9)
            .any(|w| w.eq_ignore_ascii_case(b"interrupt"))
}

/// The direction of the prompt message `mi` answers (the last prompt at or before it), which its
/// reply reads in until its own words arrive (`O(log U)` via `Transcript`'s user index).
fn prompt_dir(t: &Transcript, mi: usize) -> Option<rune::Direction> {
    let idx = t.prev_user_at_or_before(mi)?;
    let Message::User { text, .. } = t.messages.get(idx)? else {
        return None;
    };
    text.with_prefix_str(user_large::FOLDED_PREFIX_BYTES, rune_kit::markdown::prose_dir)
}

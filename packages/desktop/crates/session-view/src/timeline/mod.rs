//! Shared virtualized session timeline: message rows, assistant turn folding, streamed line
//! reveal, disclosure glides, scroll follower, and edge fades (`p255`).

use opencode_kit::model::{self, Message, Part, Transcript};
use rune::{El, Tx, col, el};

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
mod span;
mod spec;
mod stamp_cache;
pub(crate) mod stream_prefix;
pub mod tail;
mod tls;
mod turn_cache;
mod turn_of;
pub mod user_markdown;
mod wrap;

pub use dividers::divider_runs;
pub use fork_origin::ForkSource;
pub use parts::*;
pub use pose::{NEAR_TOP_PT, pose_layer_id};
pub use projection::{
    Projection, TurnMeta, is_climbing as projection_climbing, poll as projection_poll, rows,
    wanted as projection_wanted,
};
pub(crate) use row_height::{
    held_width, hold_layout_rects, keep_layout_rect, math_version_tracked, note_math_changed,
};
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
    static FULLY_PROJECTED: std::cell::RefCell<lru::SessionLru<lru::OwnedSessionKey, (), 32>> = std::cell::RefCell::new(lru::SessionLru::new());
}

/// Updates visible-row recall state and requests a commit on sticky-clamp flips or when a
/// *running* subagent row enters the viewport (even if a completed subagent row was already in
/// view), refreshing cached drawn state and re-arming any disarmed timer for overscan rows.
fn handle_visible_rows<S: TimelineHost>(
    s: &S,
    session: &str,
    marks: &crate::recall::Marks,
    specs: &std::rc::Rc<Projection>,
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
    if projection::is_climbing() {
        return false;
    }
    if s.with_transcript(session, |t| t.messages.len() <= 300) == Some(true) {
        return true;
    }
    chrome::is_fully_projected_cached(s.transcript_source_id(), session)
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
/// older messages aren't loaded (`more`), the count from the start isn't known, so the place is
/// counted from the latest prompt instead ("Prompt 3 from the end: "), which stays true.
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
            back = turns + 1 - turn,
            text = first
        );
    }
    opencode_i18n::t!("rune.a11y.turn", turn = turn, turns = turns, text = first)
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

#[allow(clippy::too_many_arguments)]
fn build_transcript_row<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    i: usize,
    r: &RowSpec,
    specs: &Projection,
    marks: &crate::recall::Marks,
    pal: &Pal,
    focus_key: &str,
    layout: row_height::LayoutInfo,
    row_ctx: &stamp_cache::TimelineRowCtx,
) -> El {
    let highlighted = row_ctx.highlighted_row.as_deref() == Some(r.key.as_str());
    chrome::build_virtual_row_in_transcript(
        r,
        i,
        specs,
        marks,
        pal,
        focus_key,
        highlighted,
        &chrome::VirtualRowHooks {
            find_row_version: &|_| r.host_version(s, &t.session),
            stamp_lookup: &|find_ver| stamp_cache::lookup(s, t, r, specs, row_ctx, find_ver),
            hold_math: &|| {
                if let Some(m) = s.math_client() {
                    m.hold();
                }
            },
            build_unmemoized: &|| {
                r.build_unmemoized(s, pal, t, specs, row_ctx.fade, row_ctx.latest_copy)
            },
            shape: &|| row_height::shape(s, t, r, layout),
            build_with: &|shell, write| r.build_with(s, pal, t, specs, row_ctx, shell, write),
        },
    )
}

/// The timeline, running down to the composer under the pills' `lane` (`jump::over`): at its end
/// its last row stands over the lane, clear of the fade into the composer. When `header` is
/// `Some(hdr)`, mounts `hdr` directly inside `scroll-{id}` to preserve the legacy caller contract
/// (prefer [`timeline_with_top`] with a stationary sibling overlay for `PoseOnly`).
pub fn timeline<S: TimelineHost>(
    s: &S,
    p: &Pal,
    id: &str,
    t: Option<&Transcript>,
    lane: f32,
    header: Option<El>,
) -> El {
    let top = if header.is_some() {
        crate::style::HEADER_H
    } else {
        0.0
    };
    timeline_inner(s, p, id, t, lane, top, header)
}

/// The timeline with an explicit top header clearance `top` (`HEADER_H` when a stationary
/// identity header sits above the viewport, else `0.0`).
pub fn timeline_with_top<S: TimelineHost>(
    s: &S,
    p: &Pal,
    id: &str,
    t: Option<&Transcript>,
    lane: f32,
    top: f32,
) -> El {
    timeline_inner(s, p, id, t, lane, top, None)
}

fn timeline_inner<S: TimelineHost>(
    s: &S,
    p: &Pal,
    id: &str,
    t: Option<&Transcript>,
    lane: f32,
    top: f32,
    header: Option<El>,
) -> El {
    // A place coming back (`crate::returning`) lands in the commit whose transcript has its row,
    // the one that first draws the rows: until then the timeline keeps its loading look rather
    // than draw its end and then move to the place.
    let t = t.filter(|_| !s.ends().due(id));
    let sticky = if top > 0.0 || header.is_some() {
        crate::style::HEADER_H
    } else {
        0.0
    };
    crate::style::set_sticky_top(sticky);
    crate::knobs::sync_tables(s.knobs());
    let (word_fade, growth_spec) =
        chrome::stream_growth_spec(s.knobs(), s.software_decorative_reduced());
    let specs = t.map(|t| rows(s, t)).unwrap_or_default();
    if let Some(t) = t {
        chrome::record_fully_projected(s.transcript_source_id(), t.session.as_str());
    }
    let eager = EAGER_ROWS.get();
    let assistive = s.assistive();
    // Keep keep-mounted disabled on `wasm32`, where `assistive_technology()` is always true.
    let native_assistive = assistive && cfg!(not(target_arch = "wasm32"));
    // Where it's drawn, for its place when it shows again (`recall`).
    let marks = s.ends().recall.marks(id);
    marks.refresh_projection(&specs);
    let more_above = s.more_above(id);
    let nested = t.is_none() && s.partial_output(id).is_some();
    let _ = marks.take_clamped_dirty();
    let sticky_fade = top > 0.0 && header.is_none() && marks.has_clamped_sticky();
    chrome::record_scroll_facts(
        &marks,
        chrome::ScrollFactsInput {
            sticky,
            top,
            has_inline_header: header.is_some(),
            sticky_fade,
            t_eager: t.map(|_| eager),
            nested,
            more_above,
            lane,
        },
    );
    // At the end Jump to latest is hidden. The usual fade and activity
    // lane clear the last line however the expanded prompt's controls fit.
    let fade_floor = crate::jump::fade(s, crate::jump::lane(true).max(lane));
    let (session_id, scroll_key) = marks.session_and_scroll_keys(id);
    let select_key = std::rc::Rc::clone(&scroll_key);
    let session_title = assistive.then(|| s.session_title(id)).flatten();
    let busy = assistive && s.run_state(id).is_running();
    let mut stack = marks.stack(
        chrome::timeline_stack_base(p, fade_floor, assistive, session_title.as_deref(), busy)
            .on_selection_change(
                move |s: &mut S, change: &rune::SelectionChange, tx: &mut Tx| {
                    on_selection_change(s, &select_key, change, tx)
                },
            )
            // Rows stack on whole points, as Desktop's virtualizer rounds each row's measured
            // height and places it at the running total (`virtualizer.tsx:362,370,1081`).
            .whole_rows()
            .growth(growth_spec),
    );
    let latest_copy = t.and_then(|t| parts::latest_copy_message(s, t));
    // Eager construction is the benchmark/test reference.
    if eager && let Some(t) = t {
        let _marks = crate::recall::enter(std::rc::Rc::clone(&marks));
        let (vis_marks, vis_keys, vis_id) = (
            std::rc::Rc::clone(&marks),
            std::rc::Rc::clone(&specs),
            std::rc::Rc::clone(&session_id),
        );
        stack = stack
            .on_visible_rows(move |s: &mut S, shown| {
                handle_visible_rows(s, &vis_id, &vis_marks, &vis_keys, shown)
            })
            .virtualize(80.0)
            .children((0..specs.len()).filter_map(|i| specs.get(i)).map(|r| {
                let el = r
                    .build(s, p, t, &specs, word_fade, latest_copy)
                    .key(r.key.clone());
                if matches!(r.content, RowContent::Gap { .. }) {
                    el
                } else {
                    marks.row(&r.key, el)
                }
            }));
    } else if t.is_some() {
        let layout_info = row_height::layout(s, p, &scroll_key);
        let layout = layout_info.hash;
        let row_ctx =
            stamp_cache::TimelineRowCtx::new(s, p, id, t, sticky, layout, word_fade, latest_copy);
        let n = specs.len();
        let has_stable = n > 0 && specs.stable_rows > 0;
        let est = has_stable
            .then(|| layout_info.col_w.map(|col_w| (col_w, row_height::settling_row(s, id))))
            .flatten();
        let settling_est = est.as_ref().and_then(|(_, sr)| sr.as_deref());
        let version = specs.generation;
        let has_version = has_stable && s.transcript_version(id).is_some();
        let heights_ver =
            has_version.then(|| row_height::heights_version(s, id, &specs, &marks, layout));
        let has_est = est.is_some();
        let estimates_ver = (has_version && has_est)
            .then(|| row_height::estimates_version(s, id, &specs, layout, settling_est));
        let env = std::rc::Rc::new(TimelineVirtualEnv {
            id: std::rc::Rc::clone(&session_id),
            focus_key: std::rc::Rc::clone(&scroll_key),
            specs,
            marks: std::rc::Rc::clone(&marks),
            row_ctx,
            pal: *p,
            sticky,
            layout: layout_info,
            est,
        });
        let (env_vis, env_key, env_row) = (
            std::rc::Rc::clone(&env),
            std::rc::Rc::clone(&env),
            std::rc::Rc::clone(&env),
        );
        stack = stack
            .on_visible_rows(move |s: &mut S, shown| {
                handle_visible_rows(s, &env_vis.id, &env_vis.marks, &env_vis.specs, shown)
            })
            .virtual_rows_key_with(
                n,
                80.0,
                move |_: &S, i, emit| emit(env_key.specs.get(i).map_or("", |r| r.key.as_str())),
                move |s: &S, i| {
                    // Rows build after this returns, maybe beside another timeline's.
                    crate::style::set_sticky_top(env_row.sticky);
                    let _marks = crate::recall::enter(std::rc::Rc::clone(&env_row.marks));
                    let _viewable_pass = crate::tools::enter_viewable_pass();
                    let _render_tier = env_row.row_ctx.table_knobs.apply();
                    let Some(r) = env_row.specs.get(i) else {
                        return col();
                    };
                    if matches!(r.content, RowContent::Gap { .. }) {
                        return s
                            .with_transcript(&env_row.id, |t| {
                                r.build_with(
                                    s,
                                    &env_row.pal,
                                    t,
                                    &env_row.specs,
                                    &env_row.row_ctx,
                                    None,
                                    None,
                                )
                            })
                            .unwrap_or_else(el);
                    }
                    let highlighted =
                        env_row.row_ctx.highlighted_row.as_deref() == Some(r.key.as_str());
                    s.with_transcript(&env_row.id, |t| {
                        build_transcript_row(
                            s,
                            t,
                            i,
                            r,
                            &env_row.specs,
                            &env_row.marks,
                            &env_row.pal,
                            &env_row.focus_key,
                            env_row.layout,
                            &env_row.row_ctx,
                        )
                    })
                    .unwrap_or_else(|| {
                        chrome::empty_fallback_row(
                            &env_row.marks,
                            &env_row.pal,
                            &r.key,
                            &env_row.focus_key,
                            highlighted,
                        )
                    })
                },
            )
            .virtual_rows_version(version)
            .virtual_rows_append_only()
            .virtual_overscan(
                if native_assistive { NATIVE_AT_OVERSCAN } else { BOTTOM_OVERSCAN },
                0.25,
            )
            // Keep overscan explicit so `pinned_rows()` stays 0, and stop after the visible
            // viewport + guard so tab switches schedule zero unsolicited `VIRTUAL_FILL` frames.
            .virtual_fill(if native_assistive {
                rune::VirtualFill::Budgeted
            } else {
                rune::VirtualFill::Lazy
            })
            .virtual_keep_mounted_up_to(if native_assistive { NATIVE_AT_MOUNT_CAP } else { 0 });
        if has_stable {
            let env_h = std::rc::Rc::clone(&env);
            stack = stack.virtual_row_heights(move |s: &S, i| {
                if i >= env_h.specs.stable_rows {
                    return None;
                }
                let r = env_h.specs.get(i)?;
                if let RowContent::Gap { height, divider } = &r.content {
                    return Some(RowSpec::gap_height(s, *height, *divider));
                }
                s.with_transcript(&env_h.id, |t| {
                    env_h.marks.height_for(&r.key, || {
                        if env_h.specs.stable_rows >= env_h.specs.len() {
                            row_height::shape(s, t, r, env_h.layout)
                        } else {
                            row_height::prefix_shape(s, t, r, env_h.layout)
                        }
                    })
                })
                .flatten()
            });
            if let Some(hv) = heights_ver {
                stack = stack.virtual_row_heights_version(hv);
            }
            if has_est {
                stack = stack.virtual_row_estimates(move |s: &S, i| {
                    let (col_w, settling_row) = env.est.as_ref()?;
                    if i >= env.specs.stable_rows {
                        return None;
                    }
                    let r = env.specs.get(i)?;
                    let _paused = rune::tracked::Paused::new();
                    s.with_transcript(&env.id, |t| {
                        row_height::estimate(
                            s,
                            t,
                            r,
                            *col_w,
                            env.row_ctx.fold_user,
                            env.row_ctx.wrap_code,
                            settling_row.as_deref(),
                        )
                    })
                    .flatten()
                });
                if let Some(ev) = estimates_ver {
                    stack = stack.virtual_row_estimates_version(ev);
                }
            }
        }
    }
    if t.is_none() {
        if let Some(head) = s.partial_output(id) {
            let copy_label = format!(
                "{} · {}",
                opencode_i18n::t!("ui.message.copy"),
                opencode_i18n::t!("plugin.file.view.preview")
            );
            let session = std::rc::Rc::clone(&session_id);
            let copy_btn = chrome::copy_preview_button_face(p, &copy_label).on_press(
                move |s: &mut S, tx: &mut Tx| {
                    if let Some(part) = s.partial_output(&session) {
                        tx.copy(part.to_owned());
                    }
                },
            );
            stack = stack.child(chrome::partial_output_card(
                p,
                crate::tools::preview_words::<S>(p, head),
                copy_btn,
            ));
        }
        if let Some(why) = s.loading_error(id) {
            let session = std::rc::Rc::clone(&session_id);
            let retry_btn = chrome::loading_retry_face(p)
                .on_press(move |s: &mut S, tx: &mut rune::Tx| s.retry_loading(&session, tx));
            stack = stack.child(chrome::loading_error_row(p, why, retry_btn));
        }
    }
    let near_id = session_id;
    chrome::timeline_viewport_shell(&marks, scroll_key, top, header, sticky_fade, more_above, stack)
        .on_key(S::on_timeline_key)
        .on_near_top_if(pose::NEAR_TOP_PT, move |s: &mut S, near| {
            s.on_timeline_near_top(&near_id, near)
        })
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
fn on_selection_change<S: TimelineHost>(
    s: &mut S,
    scroll_key: &str,
    change: &rune::SelectionChange,
    tx: &mut Tx,
) {
    if !change.dragging() && change.selection().is_some_and(|sel| !sel.text().is_empty()) {
        tx.release_stick_bottom(scroll_key);
    }
    S::on_timeline_selection_change(s, change, tx);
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
    text.with_str(rune::Direction::of)
}

//! Shared OpenCode session timeline (`p255`).
//!
//! Renders an [`opencode_kit::model::Transcript`] in a virtualized, bottom-following timeline with
//! user bubbles (long-prompt folding, `@` mention badges, quote cards, images, hover copy),
//! assistant turns (Markdown, `genui`, Mermaid diagrams, reasoning, folded tool groups, subagent
//! cards, question rows, inline images, turn errors/retries, compactions, notices, streamed line
//! reveal, Working/Copy/Interrupted tail), linear bottom fade, two-layer live overlay scroll bar,
//! and "Jump to latest", with no OpenCode (Rune)-only shell or side-panel assumptions inside.

#![forbid(unsafe_code)]

pub use opencode_runtime::detail;
pub use opencode_ui::keymap::base as keymap;
pub use opencode_ui::{dialog, focus, inline, keycap, odometer, palette, portal, roll, scroller, sheet, themes, virtual_key};

pub mod activity;
pub mod arrivals;
pub mod compaction;
pub mod composer;
pub mod copied;
pub mod diagram;
pub mod disclosure;
pub mod experiments;
pub mod dock;
pub mod fold;
pub mod follow;
pub mod genui;
pub mod images;
pub mod media;
mod video;
pub mod jump;
pub mod knobs;
pub mod line_reveal;
pub mod popover;
pub mod question_row;
pub mod recall;
pub mod returning;
pub mod run_state;
pub mod session_chips;
pub mod sources_chip;
pub mod style;
pub mod subagent_card;
mod table_fmt;
pub mod timeline;
pub mod title;
pub mod tools;
pub mod turn_diff;
pub mod turn_errors;
pub mod turns;
pub mod usage;
pub use timeline::group_hash::{code_wrap_entry_hash, for_each_code_wrap_row};
pub use timeline::user_markdown;
pub use tools::fallback::ScriptFileFallback;

/// Trims UI-thread timeline and tool TLS caches to active session(s) (`keep_sessions`), shrinking
/// map/buffer capacities while keeping active sessions warm for 0 ms resume.
/// Pass `full_rest = true` on `App::on_rest` idle passes and `false` on periodic maintenance.
pub fn trim_caches_at_rest(keep_sessions: Option<&[&str]>, full_rest: bool) {
    timeline::rest_trim(keep_sessions, full_rest);
    tools::rest_trim(keep_sessions, full_rest);
}

/// Active 30-second UI-thread TLS trim: retains per-session timeline caches and execute-code
/// `VIEWABLE` sets against all open/kept sessions (preserving 0 ms tab switches and keeping
/// visible active tool diffs warm; tool byte LRUs trim on 5-minute maintenance and full rest).
pub fn trim_caches_active(keep_sessions: &[&str]) {
    timeline::retain_sessions(keep_sessions);
    tools::plain::retain_viewable_sessions(keep_sessions);
}

/// Trims inline tool diff TLS caches (`OPEN_DIFFS`, `CHAINED_DIFFS`, `DIFF_PREP_CACHE`) on tab switch.
pub fn trim_diff_caches() { tools::trim_diff_caches(); }

/// Immediately drops closed/hibernated `session_ids` from timeline and tool TLS caches.
pub fn forget_sessions(session_ids: &[String]) {
    if session_ids.is_empty() {
        return;
    }
    timeline::forget_sessions(session_ids);
    tools::forget_sessions(session_ids);
}
pub mod user_parts;
pub mod user_quotes;
pub mod working;

use opencode_kit::model::Transcript;
use rune::{Cx, El, Tx, col};

mod host;
mod view_state;
pub use host::TimelineHost;
pub use view_state::ViewState;

/// The path base used by each kind of timeline file row.
pub enum ChangedFile {
    /// An inline tool result and the call whose snapshot can disambiguate it.
    Edit { path: String, call: String },
    /// A Git snapshot path, relative to the worktree.
    Turn(String),
}

/// Full timeline region: virtualized message stack, stationary top/bottom edge overlays, live
/// overlay scroll bar, and floating `pills` + "Jump to latest" button. A session `header` is
/// hoisted as a stationary top-pinned overlay above `jump::over` so `scroll-{id}` stays sticky-free.
pub fn timeline_area<S: TimelineHost>(s: &S, p: &palette::Pal, id: &str, t: Option<&Transcript>, pills: Vec<El>, header: Option<El>) -> El {
    style::set_content_w(s.content_width());
    let lane = jump::lane(!pills.is_empty());
    let top = if header.is_some() { style::HEADER_H } else { 0.0 };
    let body = jump::over(s, p, id, timeline::timeline_with_top(s, p, id, t, lane, top), pills, top);
    let Some(hdr) = header else { return body };
    col().key("timeline-stack").grow(1.0).shrink().min_h(0.0).w_full()
        .child(col().key("session-header-overlay").pin(Some(0.0), Some(0.0), Some(0.0), None).paint_order(1).corners([10.0, 10.0, 0.0, 0.0]).fill(p.bg_base).child(hdr))
        .child(body)
}

/// Read-only session timeline region (`timeline_area` with no composer activity pills).
pub fn read_only<S: TimelineHost>(s: &S, p: &palette::Pal, id: &str, t: Option<&Transcript>) -> El {
    diagram::prepare(s);
    timeline_area(s, p, id, t, Vec::new(), None)
}

/// Modal overlays opened from timeline rows (full-size image viewer, Mermaid diagram lightbox and
/// Execute's View code dialog).
pub fn overlays<S: TimelineHost>(s: &S, p: &palette::Pal, cx: &mut Cx<S>) -> Vec<El> {
    let mut out = Vec::new();
    out.extend(images::viewer(s, p, cx));
    out.extend(diagram::view(s, p, cx));
    out.extend(tools::details_overlay(s, p, cx));
    out.extend(session_chips::preview::view(s, p, cx));
    out
}

/// A press with no modifier key held. A link to another session in the timeline opens only on
/// one: Desktop's `navigate` returns on `altKey || ctrlKey || metaKey || shiftKey`
/// (`tool-renderer.tsx`, `session-timeline-row.tsx`), and its window-open handler refuses the
/// app's own address a modified click would open.
pub(crate) fn plain_click(tx: &Tx) -> bool {
    let m = tx.mods();
    !(m.shift || m.alt || m.ctrl || m.cmd || m.logo)
}

/// Advances all shared timeline animations and timers for one frame.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    changed |= turn_errors::poll(s, tx);
    changed |= working::poll_shell_wait(s, tx);
    changed |= disclosure::poll(s, now, tx);
    changed |= timeline::projection_poll(s, tx);
    changed |= line_reveal::poll(s, now, tx);
    changed |= working::sync(s, tx);
    changed |= copied::poll(s, now, tx);
    changed |= diagram::poll(s, now, tx);
    changed |= session_chips::preview::poll(s, now, tx);
    changed |= images::poll(s, now, tx);
    changed |= poll_math(s);
    changed
}

/// True on this window's frame after background LaTeX renders finish, so the rows that drew them
/// (only those: `rune_kit::math::version`) swap from the code fallback to the rendered equation
/// without waiting for user input.
pub fn poll_math<S: TimelineHost>(s: &S) -> bool {
    let changed = s.math_client().is_some_and(rune_kit::math::Client::changed);
    if changed {
        timeline::note_math_changed();
    }
    changed
}

/// All ⌥⇧⌘K knob groups owned by `session-view`.
pub const KNOB_GROUPS: &[rune_knobs::Group] = &[
    knobs::TIMELINE_GROUP,
    jump::GROUP,
    knobs::TILES,
    knobs::TABLES,
    disclosure::GROUP,
    knobs::WORKING,
];

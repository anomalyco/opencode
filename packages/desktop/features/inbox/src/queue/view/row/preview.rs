//! Queue-row preview text, locked quote layout, and truncation tooltips.

use std::cell::Cell;

use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_MED, bubble_font};
use rune::{Color, El, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::parts::FULL_PL;
use super::super::{Preview, QueueRow, format_counts};

type SteerWordCache = ((u64, u64), &'static str, f32);

thread_local! {
    static STEER_WORD_W: Cell<Option<SteerWordCache>> = const { Cell::new(None) };
}

/// The localized `Steer` button word width, cached in a fixed-size inline `Cell` keyed by
/// `(metrics_stamp, locale)`. Bypasses caching when `metrics_stamp` is `None`, shifts mid-call, or
/// yields `NaN`.
fn steer_reserve_w() -> f32 {
    let locale = opencode_i18n::locale().id();
    let word = opencode_i18n::t!("session.queue.steer");
    let Some(stamp) = rune::text::metrics_stamp() else {
        return rune::text::measure(word, &[], UI_MED, None).0;
    };
    if let Some(width) = STEER_WORD_W
        .try_with(Cell::get)
        .ok()
        .flatten()
        .and_then(|(s, l, w)| (s == stamp && l == locale).then_some(w))
    {
        return width;
    }
    let width = rune::text::measure(word, &[], UI_MED, None).0;
    if !width.is_nan() && rune::text::metrics_stamp() == Some(stamp) && opencode_i18n::locale().id() == locale {
        STEER_WORD_W.try_with(|cell| cell.set(Some((stamp, locale, width)))).ok();
    }
    width
}

/// Widths available to a row's words at rest, on hover, and when both a primary preview and its
/// comment are shown together.
pub(super) struct RowLayout {
    pub full_slot_w: f32,
    pub hover_slot_w: f32,
    pub lock_budget_w: f32,
}

const TOOLTIP_MAX: usize = 600;

fn full_action_reserve() -> f32 {
    8.0 + (4.0 + 16.0 + 2.0 + steer_reserve_w().ceil() + 9.0) + 4.0 + 24.0 + 4.0 + 24.0 + 1.0
}

pub(super) fn counts_should_shrink(counts: &str, panel_w: f32) -> bool {
    if counts.is_empty() {
        return false;
    }
    let lock_base = (panel_w - 12.0).max(200.0) - FULL_PL - 4.0 - full_action_reserve();
    let counts_w = rune::text::measure(counts, &[], UI, None).0.ceil() + 8.0;
    counts_w > lock_base - 180.0
}

pub(super) fn row_layout(r: &QueueRow, counts: &str, panel_w: f32, editing: bool) -> RowLayout {
    let full_reserve = full_action_reserve();
    let tray_inner = (panel_w - 12.0).max(200.0);
    let counts_w = if counts.is_empty() {
        0.0
    } else {
        rune::text::measure(counts, &[], UI, None).0.ceil() + 8.0
    };
    let full_slot_w = (tray_inner - FULL_PL - if r.pending { 22.0 } else { 4.0 } - counts_w).max(80.0);
    let actions_w = if editing {
        32.0
    } else if r.pending {
        24.0
    } else {
        full_reserve
    };
    let hover_slot_w = (full_slot_w - actions_w).max(72.0);
    // Always reserve the full `Steer`/`Undo`/`Remove` actions so rest, hover, and editing share
    // one locked preview width (`Δx = 0`).
    let lock_budget_w = ((tray_inner - FULL_PL - 4.0) - counts_w - full_reserve).max(72.0);
    RowLayout { full_slot_w, hover_slot_w, lock_budget_w }
}

pub(super) fn counts_label(r: &QueueRow) -> String {
    let counts = format_counts(r.preview.as_ref(), r.quotes, r.file_comments, r.files);
    match &r.source {
        Some(source) if counts.is_empty() => source.clone(),
        Some(source) => format!("{source} · {counts}"),
        None => counts,
    }
}

pub(super) fn row_a11y_label(r: &QueueRow, counts: &str) -> String {
    let base = if !r.text.is_empty() {
        r.text.clone()
    } else {
        match &r.preview {
            Some(Preview::Quote { text, comment }) => join_comment(text, comment),
            Some(Preview::Note { label, comment, .. }) => join_comment(label, comment),
            Some(Preview::File { label, comment, .. }) => join_comment(label, comment),
            None => String::new(),
        }
    };
    if base.is_empty() {
        return counts.to_owned();
    }
    if counts.is_empty() {
        return base;
    }
    format!("{base}, {counts}")
}

fn join_comment(base: &str, comment: &Option<String>) -> String {
    match comment {
        Some(c) => format!("{base} {c}"),
        None => base.to_owned(),
    }
}

pub(super) fn single_words_text(p: &Pal, r: &QueueRow, dim: bool, counts: &str) -> Option<El> {
    let color = if dim { p.faint } else { p.text };
    if !r.text.is_empty() {
        Some(
            text(r.text.clone())
                .font(bubble_font(p.dark))
                .color(color)
                .truncate_fade(),
        )
    } else if r.preview.is_none() {
        Some(
            text(counts.to_owned())
                .font(UI)
                .color(color)
                .truncate_fade(),
        )
    } else {
        None
    }
}

#[inline(never)]
pub(super) fn words_ink(
    p: &Pal,
    r: &QueueRow,
    dim: bool,
    counts: &str,
    opacity: rune::live::Binding<f32>,
    panel_w: f32,
    editing: bool,
) -> El {
    if let Some(label) = single_words_text(p, r, dim, counts) {
        return label
            .key("ink")
            .transition(rune::Transition::none())
            .inert()
            .a11y_hidden()
            .live_opacity(opacity);
    }
    let layout = row_layout(r, counts, panel_w, editing);
    words_body(
        p,
        r,
        dim,
        counts,
        row()
            .key("ink")
            .transition(rune::Transition::none())
            .shrink()
            .min_w(0.0)
            .a11y_hidden()
            .live_opacity(opacity),
        layout.hover_slot_w,
        layout.lock_budget_w,
        true,
    )
}

#[derive(Clone, Copy)]
struct CommentFit {
    floor: f32,
    quote_w: f32,
    comment_ceil: f32,
}

fn comment_fit(primary_intrinsic: f32, comment: &str, lock_budget_w: f32) -> CommentFit {
    let comment_ceil = rune::text::measure(comment, &[], UI, None).0.ceil();
    let cap_by_slot = (lock_budget_w * 0.42).floor().max(40.0);
    let floor = primary_intrinsic.ceil().min(160.0).min(cap_by_slot);
    let max_comment = (lock_budget_w - floor - 8.0).max(0.0);
    let quote_w = if comment_ceil + 2.0 <= max_comment {
        primary_intrinsic
            .ceil()
            .min((lock_budget_w - 8.0 - comment_ceil - 1.0).floor().max(floor))
    } else {
        floor
    };
    CommentFit { floor, quote_w, comment_ceil }
}

fn lock_primary(el: El, fit: Option<CommentFit>) -> El {
    match fit {
        Some(fit) => el.shrink().min_w(fit.floor).max_w(fit.quote_w),
        None => el.shrink().min_w(0.0),
    }
}

fn comment_el(c: &str, color: Color, fit: &CommentFit, slot_w: f32, tooltips: bool) -> El {
    let untouched = fit.comment_ceil + 2.0 <= (slot_w - fit.quote_w - 8.0).max(0.0);
    let body = text(c.to_owned())
        .key("comment")
        .font(UI)
        .color(color)
        .truncate();
    let body = if untouched { body.shrink_by(0.0) } else { body.shrink().min_w(0.0) };
    tip(body, c, tooltips)
}

fn tip(el: El, label: &str, tooltips: bool) -> El {
    if !tooltips {
        return el;
    }
    let capped = if label.chars().count() > TOOLTIP_MAX {
        format!("{}…", label.chars().take(TOOLTIP_MAX).collect::<String>())
    } else {
        label.to_owned()
    };
    el.help_when_truncated(capped).help_above()
}

fn file_tip(path: &str, label: &str) -> String {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let suffix = label
        .strip_prefix(base)
        .map(str::to_owned)
        .or_else(|| label.rsplit_once(':').map(|(_, lines)| format!(":{lines}")))
        .unwrap_or_default();
    format!("{path}{suffix}")
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn words_body(
    p: &Pal,
    r: &QueueRow,
    dim: bool,
    counts: &str,
    mut container: El,
    slot_w: f32,
    lock_budget_w: f32,
    tooltips: bool,
) -> El {
    let color = if dim { p.faint } else { p.text };
    container = container.gap(8.0).center_y();
    if let Some(label) = single_words_text(p, r, dim, counts) {
        return container.child(label.key("label"));
    }
    match &r.preview {
        Some(Preview::Quote { text: quoted, comment }) => {
            let fit = comment.as_deref().map(|c| {
                comment_fit(2.0 + 8.0 + rune::text::measure(quoted, &[], UI, None).0, c, lock_budget_w)
            });
            let bar =
                el().w(2.0)
                    .self_stretch()
                    .fill(if dim { p.border } else { p.q.border_strong });
            let quoted_el = tip(
                text(quoted.clone())
                    .font(UI)
                    .color(if dim { p.faint } else { p.muted })
                    .truncate()
                    .shrink()
                    .min_w(0.0),
                quoted,
                tooltips,
            );
            let q = lock_primary(row().key("quote-preview"), fit)
                .gap(8.0)
                .center_y()
                .child(bar)
                .child(quoted_el);
            container = container.child(q);
            if let (Some(c), Some(fit)) = (comment, fit) {
                container = container.child(comment_el(c, color, &fit, slot_w, tooltips));
            }
            container
        }
        Some(Preview::Note { label, icon: icon_name, comment }) => {
            let fit = comment.as_deref().map(|c| {
                comment_fit(16.0 + 6.0 + rune::text::measure(label, &[], UI, None).0, c, lock_budget_w)
            });
            let glyph = match icon_name.as_deref() {
                Some("select-element") => &ic::SELECT_ELEMENT,
                Some("cube") => &ic::CUBE,
                _ => &ic::GLOBE,
            };
            let label_el = tip(
                text(label.clone())
                    .font(UI)
                    .color(if dim { p.faint } else { p.muted })
                    .truncate()
                    .shrink()
                    .min_w(0.0),
                label,
                tooltips,
            );
            let n = lock_primary(row().key("note-preview"), fit)
                .gap(6.0)
                .center_y()
                .child(icon(glyph, 16.0).color(p.icon_muted))
                .child(label_el);
            container = container.child(n);
            if let (Some(c), Some(fit)) = (comment, fit) {
                container = container.child(comment_el(c, color, &fit, slot_w, tooltips));
            }
            container
        }
        Some(Preview::File { path, label, comment }) => {
            let fit = comment.as_deref().map(|c| {
                comment_fit(16.0 + 6.0 + rune::text::measure(label, &[], UI, None).0, c, lock_budget_w)
            });
            let full = file_tip(path, label);
            let label_el = tip(
                text(label.clone())
                    .dir(rune::Direction::Ltr)
                    .font(UI)
                    .color(if dim { p.faint } else { p.muted })
                    .truncate()
                    .shrink()
                    .min_w(0.0),
                &full,
                tooltips,
            );
            let f = lock_primary(row().key("file-preview"), fit)
                .gap(6.0)
                .center_y()
                .child(icon(&ic::FILE_DOCUMENT, 16.0).color(p.icon_muted))
                .child(label_el);
            container = container.child(f);
            if let (Some(c), Some(fit)) = (comment, fit) {
                container = container.child(comment_el(c, color, &fit, slot_w, tooltips));
            }
            container
        }
        None => container,
    }
}

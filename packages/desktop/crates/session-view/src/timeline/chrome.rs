//! Non-generic timeline viewport chrome, projection bookkeeping, and fast-path row lookup
//! outlined from [`super`].

use std::ops::Range;

use opencode_kit::model::{self, Inbox, Message, Part, Transcript};
use rune::{El, KeyboardDismissMode, ScrollSpec, col, el, row, text};

use super::{
    Projection, RowContent, TAIL, attachments, echoes_user_shell_in, interrupted, span,
};
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::UI;
use crate::turns;

pub(super) struct ScrollFactsInput {
    pub(super) sticky: f32,
    pub(super) top: f32,
    pub(super) has_inline_header: bool,
    pub(super) t_eager: Option<bool>,
    pub(super) nested: bool,
    pub(super) more_above: bool,
    pub(super) lane: f32,
}

#[inline(never)]
pub(super) fn record_scroll_facts(marks: &crate::recall::Marks, input: ScrollFactsInput) {
    marks.set_header(input.sticky);
    let mut facts = crate::recall::ScrollFacts::timeline(
        input.top > 0.0 || input.has_inline_header,
        input.has_inline_header,
        input.t_eager,
        input.nested,
        input.more_above,
    );
    if input.lane > 0.0 {
        facts.0 |= crate::recall::ScrollFacts::ACTIVITY_LANE;
    }
    marks.set_scroll_facts(facts);
}

#[inline(never)]
pub(super) fn timeline_stack_base(
    p: &Pal,
    (id, primary): (&str, bool),
    fade_floor: f32,
    (assistive, inside_root_document, busy): (bool, bool, bool),
    title: Option<&str>,
) -> El {
    // Follow the live split. The start-edge hold in packages/app/src/session/timeline/virtualizer.tsx
    // makes end-aligned bubbles jump and would offset rows a second time on close.
    let base = if primary {
        col().key("timeline")
    } else {
        opencode_ui::virtual_key::with_prefixed_key("timeline-", id, |k| col().key(k))
    };
    let base = base
        .w_full()
        .center()
        .px(crate::style::sides() / 2.0)
        .pt(crate::style::timeline_top())
        // Constant: Working's clearance over the activity pill lives in the run's turn's tail
        // (`RowContent::TurnTail`), which glides, so the room under the timeline never snaps.
        .pb(((if crate::style::hover_none() {
            104.0
        } else {
            TAIL
        }) - crate::working::LANE)
            .max(fade_floor))
        // One selection across the whole timeline, as a page's: a drag runs from a prompt
        // through tools and replies, Cmd+A takes every message, and Shift+Arrow / Home / End
        // extend it (Rune's `selection_extend_key`, as a browser's page). Caret browsing hides its
        // caret on pointer focus by default (`rune#9379`), so enabling it when assistive is active
        // keeps mouse clicks visually unchanged while exposing a document for browse mode.
        .selection_group(true);
    if assistive {
        // `caret_browsing(true)` marks this `selection_group` focusable during commit flatten;
        // expose `role("feed")` when enclosed in a root `root_web_area` document so off-screen
        // mounted rows stay exposed without nesting a second document (otherwise `role("document")`
        // enables UIA `TextPattern` / `TextPattern2` over descendant text runs).
        // `landmark_entry()` lets F6 / Shift+F6 land here from the enclosing `main` landmark
        // when `scope_memory` has no prior remembered focus in the region.
        // On `wasm32` keep `tab_index(-1)` so Tab skips it for pointer users while F6 and browse
        // mode still reach it; `focus_inset` paints only under keyboard focus modality.
        let fallback = opencode_i18n::t!("settings.timeline.title");
        let untitled = opencode_i18n::t!("rune.session.untitled");
        let base = if inside_root_document {
            base.label_static(fallback)
        } else {
            match title.map(str::trim).filter(|t| !t.is_empty() && *t != untitled) {
                Some(title) => base.label(format!("{title} \u{2014} {fallback}")),
                None => base.label_static(fallback),
            }
        };
        let base = base.caret_browsing(true)
            .role(if inside_root_document { "feed" } else { "document" })
            .busy(busy)
            .focus_inset(p)
            .tab_index(if cfg!(not(target_arch = "wasm32")) && !inside_root_document { 0 } else { -1 });
        if inside_root_document { base } else { base.landmark_entry() }
    } else {
        base.no_focus_ring().tab_index(-1)
    }
}

#[inline(never)]
pub(super) fn update_visible_rows(
    marks: &crate::recall::Marks,
    specs: &std::rc::Rc<Projection>,
    shown: Range<usize>,
) {
    marks.set_at_top(shown.start == 0);
    let shown = shown.start.min(specs.len())..shown.end.min(specs.len());
    marks.remember_rows(specs, shown.clone());
    marks.shown(
        shown.filter_map(|i| {
            specs
                .get(i)
                .filter(|r| !matches!(r.content, RowContent::Gap { .. }))
                .map(|r| r.key.as_str())
        }),
    );
}

#[inline(never)]
pub(super) fn empty_fallback_row(
    marks: &crate::recall::Marks,
    pal: &Pal,
    key: &str,
    focus_key: &str,
    highlighted: bool,
) -> El {
    let row_el = if highlighted {
        col().fill(pal.accent.alpha(0.12)).radius(8.0)
    } else {
        col()
    };
    marks.row_shaped(key, row_el, None).focus_return(focus_key)
}

#[inline(never)]
pub(super) fn copy_preview_button_face(p: &Pal, copy_label: String) -> El {
    let caption = text(copy_label.as_str()).font(UI).color(p.text);
    row()
        .key("copy-preview")
        .self_start()
        .role("button")
        .focusable(true)
        .label(copy_label)
        .px(8.0)
        .min_h(28.0)
        .center()
        .radius(6.0)
        .hover(p.hover)
        .fill(p.layer2)
        .child(caption)
}

#[inline(never)]
pub(super) fn partial_output_card(p: &Pal, preview: El, copy_btn: El) -> El {
    col()
        .key("output-preview")
        .w_full()
        .max_w(crate::style::content_w())
        .padding(12.0)
        .gap(4.0)
        .fill(p.bg_base)
        .child(
            text(opencode_i18n::t!("plugin.file.view.preview"))
                .font(crate::style::UI_MED)
                .color(p.text),
        )
        .child(
            crate::scroller::scroller("output-head")
                .dismiss_keyboard_on_drag()
                .hidden(col().w_full().max_h(240.0), preview),
        )
        .child(copy_btn)
}

#[inline(never)]
pub(super) fn loading_retry_face(p: &Pal) -> El {
    row()
        .key("loading-retry")
        .role("button")
        .focusable(true)
        .label_static(opencode_i18n::t!("common.retry"))
        .px(8.0)
        .min_h(28.0)
        .center()
        .radius(6.0)
        .hover(p.hover)
        .fill(p.layer2)
        .child(
            text(opencode_i18n::t!("common.retry"))
                .font(UI)
                .color(p.text),
        )
}

#[inline(never)]
pub(super) fn loading_error_row(p: &Pal, why: &str, retry_btn: El) -> El {
    row()
        .key("loading")
        .w_full()
        .max_w(crate::style::content_w())
        .h(40.0)
        .gap(8.0)
        .center()
        .child(text(why).font(UI).color(p.faint))
        .child(retry_btn)
}

#[inline(never)]
pub(super) fn timeline_viewport_shell(
    marks: &crate::recall::Marks,
    scroll_key: std::rc::Rc<str>,
    top: f32,
    header: Option<El>,
    more_above: bool,
    assistive: bool,
    stack: El,
) -> El {
    let top_slot = header.or_else(|| {
        (top > 0.0).then(|| {
            el().key("header-spacer")
                .w_full()
                .h(crate::style::HEADER_H)
                .shrink_by(0.0)
                .inert()
                .a11y_hidden()
        })
    });
    let view = marks
        .view(col())
        .key(scroll_key)
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec { stick_bottom: true })
        // On touch devices, dragging the conversation dismisses the software keyboard (iOS Messages UX).
        .keyboard_dismiss_mode(if crate::style::touch_controls() {
            KeyboardDismissMode::OnDrag
        } else {
            KeyboardDismissMode::None
        })
        // It scrolls with the keys once a click focuses it but is no Tab stop, as Desktop's
        // `ScrollView` (`tabIndex={-1}` and its own `onKeyDown`, `scroll-view.tsx`,
        // opencode#65758), with no ring: the rows inside show focus (opencode#65690). Under
        // assistive tech, keep the viewport out of keyboard focus so UIA does not expose a
        // focusable pane directly above the focusable `Document:timeline` child (rune#11121);
        // wheel, programmatic scrolling, and bubbled `on_key` stay active.
        .focusable(!assistive)
        .tab_index(-1)
        .no_focus_ring();
    let view = if assistive { view } else { view.label_static(opencode_i18n::t!("settings.timeline.title")) };
    view
        // Either a legacy inline header or the non-sticky `HEADER_H` spacer preserving scroll
        // coordinates while the stationary overlay header sits outside `scroll-{id}` (`rune#6503`).
        .children(top_slot)
        // With older messages still to land above, the rows stand at the viewport's end even while
        // they are shorter than it (a restored session's saved last turns in a tall window, a
        // newest page of short messages): where they stay once the rest is above them. Without
        // this they started at the top and moved down by what the viewport had left (70 pt in a
        // 1200 px window) when the server's page landed. A whole short session starts at the top.
        .children(more_above.then(|| el().key("above").grow(1.0).inert().a11y_hidden()))
        .child(stack)
}

#[inline(never)]
pub(super) fn row_message_in(rows: &Projection, t: &Transcript, key: &str) -> Option<usize> {
    let r = rows.iter().find(|r| r.key == key)?;
    match &r.content {
        RowContent::User { message, .. }
        | RowContent::Error { message, .. }
        | RowContent::TurnText { message, .. } => Some(*message),
        RowContent::Compaction { message: i, .. }
        | RowContent::Notice { message: i, .. }
        | RowContent::TurnTail { anchor: i, .. }
        | RowContent::TurnFooter { anchor: i, .. }
        | RowContent::ToolImages { start: i, .. } => Some(*i as usize),
        RowContent::Turn { start, .. } => Some(*start),
        RowContent::TurnDiff { detail, .. } => Some(detail.idle as usize),
        RowContent::UserImages { id, .. } => t.hot_index_of(id),
        RowContent::Gap { .. }
        | RowContent::Pending { .. }
        | RowContent::PendingFooter
        | RowContent::PendingNotice(..)
        | RowContent::CompactionQueued(_)
        | RowContent::TurnDivider(_)
        | RowContent::ForkOrigin(_) => None,
    }
}

#[inline(never)]
pub(super) fn span_bounds_for(t: &Transcript, shown: usize, mi: usize) -> Range<usize> {
    let msgs = &t.messages[..shown];
    let mut start = t.prev_user_at_or_before(mi).unwrap_or(0);
    while start > 0 && !span::boundary(msgs, start) {
        start = t.prev_user_at_or_before(start - 1).unwrap_or(0);
    }
    let mut end = t.first_user_in(mi + 1..shown).unwrap_or(shown);
    while end < shown && !span::boundary(msgs, end) {
        end = t.first_user_in(end + 1..shown).unwrap_or(shown);
    }
    start..end
}

pub(super) enum HasRowFast {
    Exact(bool),
    CheckSpan(usize),
    Fallback,
}

#[inline(never)]
pub(super) fn has_row_fast(
    t: &Transcript,
    revert: Option<&str>,
    inbox: Option<&Inbox>,
    detail: &crate::detail::Detail,
    key: &str,
) -> HasRowFast {
    let shown = t.visible_len(revert);
    let is_digits = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    if let Some(id) = key.strip_prefix("u-") {
        if let Some(i) = t.hot_index_of(id) {
            return HasRowFast::Exact(
                i < shown
                    && matches!(t.messages.get(i), Some(Message::User { id, text }) if !text.is_blank() || !model::user_comments(id).is_empty()),
            );
        }
        return HasRowFast::Exact(
            revert.is_none()
                && inbox.is_some_and(|inbox| {
                    inbox.steering().any(|it| {
                        it.id == id
                            && (!it.text.trim().is_empty()
                                || !model::user_comments(&it.id).is_empty()
                                || !attachments::any(&it.id))
                    })
                }),
        );
    }
    if let Some(id) = key.strip_prefix("ui-") {
        if t.hot_index_of(id)
            .is_some_and(|i| i < shown && matches!(t.messages.get(i), Some(Message::User { .. })))
        {
            return HasRowFast::Exact(attachments::any(id));
        }
        return HasRowFast::Exact(
            revert.is_none()
                && inbox.is_some_and(|i| i.steering().any(|it| it.id == id))
                && attachments::any(id),
        );
    }
    if let Some(id) = key.strip_prefix("d-") {
        return HasRowFast::Exact(t.hot_index_of(id).is_some_and(|i| {
            i + 1 < shown
                && matches!(t.messages.get(i), Some(Message::Assistant(a)) if a.failure().is_some_and(|f| interrupted(&f.kind)))
                && matches!(t.messages.get(i + 1), Some(Message::Assistant(_)))
        }));
    }
    if let Some(rest) = key.strip_prefix("cmp-") {
        let Some((id, _)) = rest.rsplit_once('-') else {
            return HasRowFast::Exact(false);
        };
        return HasRowFast::Exact(t.hot_index_of(id).is_some_and(|i| {
            i < shown
                && matches!(t.messages.get(i), Some(Message::Compaction(c)) if crate::compaction::pieces(c).iter().any(|p| p.key(id) == key))
        }));
    }
    if let Some(rest) = key.strip_prefix("t-")
        && let Some((id, n_str)) = rest.rsplit_once('-')
        && let Ok(n) = n_str.parse::<usize>()
    {
        if let Some(mi) = t.hot_index_of(id) {
            if mi >= shown {
                return HasRowFast::Exact(false);
            }
            let step = match t.messages.get(mi) {
                Some(Message::Assistant(a)) => a,
                Some(Message::Note { step, .. }) => &**step,
                _ => return HasRowFast::Exact(false),
            };
            let Some((pi, text)) = step
                .parts
                .iter()
                .enumerate()
                .filter_map(|(pi, p)| match p {
                    Part::Text { text } => Some((pi, text)),
                    _ => None,
                })
                .nth(n)
            else {
                return HasRowFast::Exact(false);
            };
            if text.is_blank() {
                return HasRowFast::Exact(false);
            }
            if detail.placement(crate::detail::Category::Commentary)
                == crate::detail::Placement::Separate
                || step.text_phase(pi) == Some(model::TextPhase::FinalAnswer)
            {
                return HasRowFast::Exact(true);
            }
            return HasRowFast::CheckSpan(mi);
        }
        if t.hot_index_of("").is_none() {
            return HasRowFast::Exact(false);
        }
    }
    if let Some(id) = key.strip_prefix("e-").or_else(|| key.strip_prefix("td-")) {
        return match t.hot_index_of(id) {
            Some(mi) if mi < shown => HasRowFast::CheckSpan(mi),
            _ => HasRowFast::Exact(false),
        };
    }
    if let Some(id) = key.strip_prefix("tail-")
        && !id.is_empty()
    {
        return match t.hot_index_of(id) {
            Some(mi) if mi < shown => HasRowFast::CheckSpan(mi),
            _ => HasRowFast::Exact(false),
        };
    }
    if let Some(rest) = key.strip_prefix("th-")
        && let Some((id, n)) = rest.rsplit_once('-')
        && is_digits(n)
    {
        if let Some(mi) = t.hot_index_of(id) {
            return if mi < shown {
                HasRowFast::CheckSpan(mi)
            } else {
                HasRowFast::Exact(false)
            };
        }
        if t.hot_index_of("").is_none() {
            return HasRowFast::Exact(false);
        }
    }
    if let Some(id) = key.strip_prefix("n-") {
        if let Some(mi) = t.hot_index_of(id) {
            if mi >= shown {
                return HasRowFast::Exact(false);
            }
            let is_switch = matches!(
                t.messages.get(mi),
                Some(Message::Notice(n)) if matches!(n.kind, model::NoticeKind::Agent { .. } | model::NoticeKind::Model { .. } | model::NoticeKind::Moved { .. })
            );
            if !is_switch {
                return HasRowFast::CheckSpan(mi);
            }
        } else {
            return HasRowFast::Exact(
                revert.is_none()
                    && inbox.is_some_and(|i| {
                        i.waiting_notices().any(|n| {
                            n.id == id
                                && !echoes_user_shell_in(t, shown, n)
                                && crate::detail::notice_placement(n, detail)
                                    != crate::detail::Placement::Hidden
                                && turns::notice_row_key(n, detail) == key
                        })
                    }),
            );
        }
    }
    HasRowFast::Fallback
}

#[inline(never)]
pub(super) fn stream_growth_spec(
    knobs: &rune_knobs::Knobs,
    suppress_decorative: bool,
) -> (f32, rune::GrowthSpec) {
    let edge = crate::experiments::stream_edge_for(knobs, suppress_decorative);
    let spring = if suppress_decorative {
        rune::Spring::NONE
    } else {
        crate::knobs::growth(knobs)
    };
    (edge.word_fade, rune::GrowthSpec { spring, edge })
}

pub(super) struct VirtualRowHooks<'a> {
    pub(super) find_row_version: &'a dyn Fn(&str) -> u64,
    pub(super) stamp_lookup: &'a dyn Fn(u64) -> Option<super::stamp_cache::CacheHit>,
    pub(super) hold_math: &'a dyn Fn(),
    pub(super) build_unmemoized: &'a dyn Fn() -> El,
    pub(super) shape: &'a dyn Fn() -> Option<u64>,
    pub(super) build_with: &'a dyn Fn(
        Option<super::row_build::RowShell<'_>>,
        Option<super::stamp_cache::CacheWrite>,
    ) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn build_virtual_row_in_transcript(
    r: &super::RowSpec,
    i: usize,
    specs: &Projection,
    marks: &crate::recall::Marks,
    pal: &Pal,
    focus_key: &str,
    highlighted: bool,
    hooks: &VirtualRowHooks<'_>,
) -> El {
    let make_shell = |shape: Option<u64>| super::row_build::RowShell {
        highlighted,
        marks,
        shaped: shape.is_some(),
        mark_id: marks.prepare_row(&r.key, shape),
        focus_key,
    };
    let settle_eligible = i < specs.stamp_settled_rows
        && !r.streaming
        && !r.is_live_turn_row(specs)
        && !super::EAGER_ROWS.get();
    if settle_eligible {
        let find_ver = (hooks.find_row_version)(&r.key);
        if let Some(hit) = (hooks.stamp_lookup)(find_ver) {
            if hit.hold_math {
                (hooks.hold_math)();
            }
            let shell = make_shell(hit.shape);
            let combined = super::stamp_cache::combine_shell_ver(hit.ver_hash, Some(shell));
            return rune::memo(r.key.as_str(), combined, || {
                let el = if hit.collect_math {
                    rune_kit::math::collect(&r.key, || (hooks.build_unmemoized)())
                } else {
                    (hooks.build_unmemoized)()
                };
                r.apply_shell(pal, Some(shell), el)
            });
        }
        let shape = (hooks.shape)();
        let write = super::stamp_cache::CacheWrite { shape, find_ver };
        return (hooks.build_with)(Some(make_shell(shape)), Some(write));
    }
    let shape = (hooks.shape)();
    (hooks.build_with)(Some(make_shell(shape)), None)
}

pub(super) struct TimelinePrepHooks<'a> {
    pub(super) knobs: &'a dyn Fn() -> &'a rune_knobs::Knobs,
    pub(super) software_decorative_reduced: &'a dyn Fn() -> bool,
    pub(super) build_specs: &'a dyn Fn() -> std::rc::Rc<Projection>,
    pub(super) assistive: &'a dyn Fn() -> bool,
    pub(super) screen_reader: &'a dyn Fn() -> bool,
    pub(super) inside_root_document: &'a dyn Fn() -> bool,
    pub(super) ends: &'a dyn Fn() -> &'a crate::jump::Ends,
    pub(super) more_above: &'a dyn Fn() -> bool,
    pub(super) has_partial_output: &'a dyn Fn() -> bool,
    pub(super) fade_floor: &'a dyn Fn() -> f32,
    pub(super) session_title: &'a dyn Fn() -> Option<String>,
    pub(super) is_running: &'a dyn Fn() -> bool,
}

pub(super) struct TimelinePrep {
    pub(super) sticky: f32,
    pub(super) word_fade: f32,
    pub(super) growth_spec: rune::GrowthSpec,
    pub(super) specs: std::rc::Rc<Projection>,
    pub(super) eager: bool,
    pub(super) assistive: bool,
    pub(super) native_assistive: bool,
    pub(super) primary: bool,
    pub(super) marks: std::rc::Rc<crate::recall::Marks>,
    pub(super) more_above: bool,
    pub(super) session_id: std::rc::Rc<str>,
    pub(super) scroll_key: std::rc::Rc<str>,
}

#[inline(never)]
pub(super) fn prepare_timeline(
    p: &Pal,
    id: &str,
    (has_t, lane, top, has_inline_header, primary): (bool, f32, f32, bool, bool),
    h: &TimelinePrepHooks<'_>,
) -> (TimelinePrep, El) {
    let sticky = if top > 0.0 || has_inline_header { crate::style::HEADER_H } else { 0.0 };
    crate::style::set_sticky_top(sticky);
    crate::knobs::sync_tables((h.knobs)());
    let (word_fade, growth_spec) = stream_growth_spec((h.knobs)(), (h.software_decorative_reduced)());
    let specs = (h.build_specs)();
    let eager = super::EAGER_ROWS.get();
    let assistive = (h.assistive)();
    // Gate native de-virtualization on an actual screen reader, not transient UIA/AX probes.
    let native_assistive = (h.screen_reader)() && cfg!(not(target_arch = "wasm32"));
    let marks = (h.ends)().recall.marks(id);
    marks.refresh_projection(&specs);
    let more_above = (h.more_above)();
    let nested = !has_t && (h.has_partial_output)();
    let _ = marks.take_clamped_dirty();
    record_scroll_facts(&marks, ScrollFactsInput {
        sticky, top, has_inline_header, t_eager: has_t.then_some(eager), nested, more_above, lane,
    });
    let fade_floor = (h.fade_floor)();
    let (session_id, scroll_key) = marks.session_and_scroll_keys(id);
    let session_title = assistive.then(h.session_title).flatten();
    let busy = assistive && (h.is_running)();
    let inside_root_document = assistive && (h.inside_root_document)();
    let stack_base = timeline_stack_base(p, (id, primary), fade_floor, (assistive, inside_root_document, busy), session_title.as_deref());
    (TimelinePrep { sticky, word_fade, growth_spec, specs, eager, assistive, native_assistive, primary, marks, more_above, session_id, scroll_key }, stack_base)
}

#[inline(never)]
pub(super) fn append_eager_rows(
    stack: El,
    marks: &std::rc::Rc<crate::recall::Marks>,
    specs: &Projection,
    build: &dyn Fn(&super::RowSpec) -> El,
) -> El {
    let _marks = crate::recall::enter(std::rc::Rc::clone(marks));
    stack.virtualize(80.0).children(
        specs.iter().map(|r| {
            let built = build(r).key(r.key.clone());
            if matches!(r.content, RowContent::Gap { .. }) { built } else { marks.row(&r.key, built) }
        }),
    )
}

pub(super) struct VirtualEnvHooks<'a> {
    pub(super) layout: &'a dyn Fn(&str) -> super::row_height::LayoutInfo,
    pub(super) row_ctx: &'a dyn Fn(u64) -> super::stamp_cache::TimelineRowCtx,
    pub(super) settling_row: &'a dyn Fn() -> Option<Box<str>>,
    pub(super) has_transcript_version: &'a dyn Fn() -> bool,
    pub(super) heights_version: &'a dyn Fn(&Projection, &crate::recall::Marks, u64) -> u64,
    pub(super) estimates_version: &'a dyn Fn(&Projection, u64, Option<&str>) -> u64,
}

pub(super) struct VirtualEnvPrep {
    pub(super) n: usize,
    pub(super) version: u64,
    pub(super) has_stable: bool,
    pub(super) has_est: bool,
    pub(super) heights_ver: Option<u64>,
    pub(super) estimates_ver: Option<u64>,
    pub(super) env: std::rc::Rc<super::TimelineVirtualEnv>,
}

#[inline(never)]
pub(super) fn prepare_virtual_env(p: &Pal, prep: &TimelinePrep, h: &VirtualEnvHooks<'_>) -> VirtualEnvPrep {
    let layout_info = (h.layout)(&prep.scroll_key);
    let layout = layout_info.hash;
    let row_ctx = (h.row_ctx)(layout);
    let n = prep.specs.len();
    let has_stable = n > 0 && prep.specs.stable_rows > 0;
    let est = has_stable.then(|| layout_info.col_w.map(|col_w| (col_w, (h.settling_row)()))).flatten();
    let settling_est = est.as_ref().and_then(|(_, sr)| sr.as_deref());
    let version = prep.specs.generation;
    let has_version = has_stable && (h.has_transcript_version)();
    let heights_ver = has_version.then(|| (h.heights_version)(&prep.specs, &prep.marks, layout));
    let has_est = est.is_some();
    let estimates_ver = (has_version && has_est).then(|| (h.estimates_version)(&prep.specs, layout, settling_est));
    let env = std::rc::Rc::new(super::TimelineVirtualEnv {
        id: std::rc::Rc::clone(&prep.session_id),
        focus_key: if prep.assistive {
            if prep.primary {
                std::rc::Rc::from("timeline")
            } else {
                std::rc::Rc::from(format!("timeline-{}", prep.session_id))
            }
        } else {
            std::rc::Rc::clone(&prep.scroll_key)
        },
        specs: std::rc::Rc::clone(&prep.specs),
        marks: std::rc::Rc::clone(&prep.marks),
        row_ctx,
        pal: *p,
        sticky: prep.sticky,
        layout: layout_info,
        est,
    });
    VirtualEnvPrep { n, version, has_stable, has_est, heights_ver, estimates_ver, env }
}

#[inline(never)]
pub(super) fn configure_virtual_stack(stack: El, version: u64, native_assistive: bool) -> El {
    stack
        .virtual_rows_version(version)
        .virtual_rows_append_only()
        .virtual_overscan(if native_assistive { super::NATIVE_AT_OVERSCAN } else { super::BOTTOM_OVERSCAN }, 0.25)
        .virtual_fill(if native_assistive { rune::VirtualFill::Budgeted } else { rune::VirtualFill::Lazy })
        .virtual_keep_mounted_up_to(if native_assistive { super::NATIVE_AT_MOUNT_CAP } else { 0 })
}

#[inline(never)]
pub(super) fn build_virtual_slot(
    env: &super::TimelineVirtualEnv,
    i: usize,
    build_gap: &dyn Fn(&super::RowSpec) -> Option<El>,
    build_row: &dyn Fn(&super::RowSpec) -> Option<El>,
) -> El {
    crate::style::set_sticky_top(env.sticky);
    let _marks = crate::recall::enter(std::rc::Rc::clone(&env.marks));
    let _viewable_pass = crate::tools::enter_viewable_pass();
    let _render_tier = env.row_ctx.table_knobs.apply();
    let Some(r) = env.specs.get(i) else { return col() };
    if matches!(r.content, RowContent::Gap { .. }) {
        return build_gap(r).unwrap_or_else(el);
    }
    let highlighted = env.row_ctx.highlighted_row.as_deref() == Some(r.key.as_str());
    build_row(r).unwrap_or_else(|| empty_fallback_row(&env.marks, &env.pal, &r.key, &env.focus_key, highlighted))
}

#[inline(never)]
pub(super) fn measure_virtual_height(
    env: &super::TimelineVirtualEnv,
    i: usize,
    gap_height: &dyn Fn(f32, Option<crate::compaction::Beside>) -> f32,
    row_height: &dyn Fn(&super::RowSpec, bool) -> Option<f32>,
) -> Option<f32> {
    if i >= env.specs.stable_rows { return None; }
    let r = env.specs.get(i)?;
    if let RowContent::Gap { height, divider } = &r.content {
        return Some(gap_height(*height, *divider));
    }
    row_height(r, env.specs.stable_rows >= env.specs.len())
}

#[inline(never)]
pub(super) fn estimate_virtual_height(
    env: &super::TimelineVirtualEnv,
    i: usize,
    estimate: &dyn Fn(&super::RowSpec, f32, Option<&str>) -> Option<f32>,
) -> Option<f32> {
    let (col_w, settling_row) = env.est.as_ref()?;
    if i >= env.specs.stable_rows { return None; }
    let r = env.specs.get(i)?;
    let _paused = rune::tracked::Paused::new();
    estimate(r, *col_w, settling_row.as_deref())
}

pub(super) struct LoadingHooks<'a> {
    pub(super) partial_output: &'a dyn Fn() -> Option<&'a str>,
    pub(super) loading_error: &'a dyn Fn() -> Option<&'a str>,
    pub(super) attach_copy: &'a dyn Fn(El) -> El,
    pub(super) preview_words: &'a dyn Fn(&str) -> El,
    pub(super) attach_retry: &'a dyn Fn(El) -> El,
}

#[inline(never)]
pub(super) fn append_loading_state(p: &Pal, mut stack: El, h: &LoadingHooks<'_>) -> El {
    if let Some(head) = (h.partial_output)() {
        let copy_label = [opencode_i18n::t!("ui.message.copy"), " · ", opencode_i18n::t!("plugin.file.view.preview")].concat();
        let copy_btn = (h.attach_copy)(copy_preview_button_face(p, copy_label));
        stack = stack.child(partial_output_card(p, (h.preview_words)(head), copy_btn));
    }
    if let Some(why) = (h.loading_error)() {
        let retry_btn = (h.attach_retry)(loading_retry_face(p));
        stack = stack.child(loading_error_row(p, why, retry_btn));
    }
    stack
}

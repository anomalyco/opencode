//! Shared question dock UI building blocks used by the composer-integrated dock, its option
//! list, and its header/fold controls.

use std::f32::consts::PI;

use opencode_kit::model::{Field, FieldKind};
use rune::{Anim, Color, Curve, Easing, El, KeyEvent, Shadow, Spring, TextEdit, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::*;
use crate::dock::face_transition;
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::style::readable;

pub(super) const QUESTION: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
pub(super) const LABEL: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// `option-description` (`packages/session-ui/src/components/question-prompt.css`) & `question-custom-input` (`question-prompt.css:397-420`).
pub(super) const DESC: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).tracking(0.05);
/// Compact question counter (`3 / 38`): muted tabular digits so width stays steady while stepping.
const COUNTER: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).features("\"tnum\"");
/// Maximum questions drawn as individual clickable dashes (`20 pt` + `2 pt` gap each) even on wide
/// docks before switching to the compact stepper/counter.
const MAX_PROGRESS_DASHES: usize = 8;
/// Horizontal padding on the Composer body card (`pl(16) + pr(12)`) and header gap (`12`).
pub(super) const COMPOSER_HEADER_CHROME: f32 = 28.0 + 12.0;
/// Minimum readable width reserved for the question prompt beside header actions before switching
/// to compact progress or stacking actions above the prompt.
pub(super) const MIN_PROMPT_W: f32 = 148.0;

pub(super) const PANE_GAP: f32 = 8.0;
pub(super) const MIN_H: f32 = 240.0;
pub(super) const FOLD: Spring = Spring::new(0.3, 0.0);

pub(super) fn dock_fade<S: DockHost>(s: &S) -> Transition {
    if s.reduced_motion() { Transition::none() } else { face_transition(s.knobs()) }
}

pub(super) fn max_dock_h<S: DockHost>(s: &S) -> Option<f32> {
    s.dock_pane_h().map(|h| (h - PANE_GAP).max(MIN_H))
}

/// Hidden-bar details scroller (`question-prompt.css:77-85`).
pub(super) fn details_scroll(tab: usize, max: Option<f32>, outer: El, inner: El) -> El {
    let d = crate::scroller::scroller(format!("q-details-{tab}")).hidden(outer, inner);
    match max {
        Some(m) => d.max_h(((m - 120.0) * 0.45).max(48.0)),
        None => d,
    }
}

pub(super) fn prompt_text(p: &Pal, prompt: &str, max_lines: Option<usize>) -> El {
    let q = text(prompt.to_owned()).key("q-text").font(QUESTION).color(p.text).wrap_anywhere();
    readable(p, match max_lines { Some(n) => q.max_lines(n), None => q })
}

pub(super) fn options_scroll<S: DockHost>(s: &S, form_id: &str, tab: usize, outer: El, answers: El) -> El {
    crate::scroller::scroller(format!("q-scroll-{form_id}-{tab}")).hidden(outer.transition(dock_fade(s)), answers)
}

#[inline(never)]
fn wrap_body_card_inner(p: &Pal, fade: Transition, header: El, options: Option<El>, extra: Option<El>, layout: ([f32; 4], f32, Option<f32>)) -> El {
    let (pad, gap, max_h) = layout;
    let base = col()
        .key("question").w_full().pt(pad[0]).pr(pad[1]).pb(pad[2]).pl(pad[3]).gap(gap)
        .radius(crate::composer::RADIUS).transition(fade)
        .child(header).children(options).children(extra);
    let body = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base, opencode_ui::glass::GlassTier::Popover)
    } else {
        base.fill(p.bg_base).elevate(p.raised)
    };
    match max_h { Some(m) => body.max_h(m), None => body }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wrap_body_card<S: DockHost>(
    s: &S, p: &Pal, header: El, options: Option<El>, extra: Option<El>, pad: [f32; 4], gap: f32, max_h: Option<f32>,
) -> El {
    wrap_body_card_inner(p, dock_fade(s), header, options, extra, (pad, gap, max_h))
}

pub(super) fn set_modality<S: DockHost>(s: &mut S, f: &Form, m: InputModality) {
    step(&mut dock(s, f).state, Event::Modality(m));
}

pub(super) fn hover_option<S: DockHost>(s: &mut S, bound: &BoundRequest, option: usize) {
    if !bound.matches_context(s) {
        return;
    }
    let pending = with_asking(s, |id, session, fields| {
        if id != bound.id || session != bound.session {
            return None;
        }
        let d = s.dock();
        let (tab, focus) = place_for(d, id, fields);
        if d.confirm.is_for(id) || editing_key(d, id, &fields[tab].key) {
            return None;
        }
        Some((d.state.for_form(id).is_none(), focus))
    })
    .flatten();
    let Some((needs_ensure, focus)) = pending else { return };
    let d = s.dock_mut();
    if needs_ensure {
        (d.tab, d.focus) = (0, focus);
        step(&mut d.state, Event::Ensure { form: &bound.id, focus });
    }
    step(&mut d.state, Event::Highlight { option, modality: InputModality::Pointer });
}

fn option_value_at(field: &Field, i: usize) -> Option<&str> {
    if field.kind == FieldKind::Boolean {
        match i {
            0 => Some("true"),
            1 => Some("false"),
            _ => None,
        }
    } else {
        field.options.get(i).map(|o| o.value.as_str())
    }
}

#[inline(never)]
pub(super) fn option_value(f: &Form, tab: usize, i: usize) -> Option<String> {
    option_value_at(&f.fields[tab], i).map(str::to_owned)
}

fn resting_option_for(d: &Dock, form_id: &str, field: &Field) -> usize {
    if d.picks.is_empty() {
        return 0;
    }
    let key = format!("{form_id}/{}", field.key);
    let Some(picks) = d.picks.get(&key) else {
        return 0;
    };
    if field.kind == FieldKind::Boolean {
        ["true", "false"].into_iter().position(|v| picks.iter().any(|p| p == v)).unwrap_or(0)
    } else {
        field.options.iter().position(|o| picks.iter().any(|p| p.as_str() == o.value.as_str())).unwrap_or(0)
    }
}

#[inline(never)]
pub(super) fn resting_option_in(d: &Dock, f: &Form, tab: usize) -> usize {
    resting_option_for(d, &f.id, &f.fields[tab])
}

fn pick_focus_for(d: &Dock, form_id: &str, field: &Field) -> usize {
    if has_custom(field) && !d.custom.is_empty() && d.custom_on(&format!("{form_id}/{}", field.key)) {
        row_count(field)
    } else {
        resting_option_for(d, form_id, field)
    }
}

#[inline(never)]
pub(super) fn pick_focus_in(d: &Dock, f: &Form, tab: usize) -> usize {
    pick_focus_for(d, &f.id, &f.fields[tab])
}

#[inline(never)]
pub(super) fn place_for(d: &Dock, form_id: &str, fields: &[Field]) -> (usize, usize) {
    match d.state.for_form(form_id) {
        Some(_) => (d.tab.min(fields.len() - 1), d.focus),
        None => (0, pick_focus_for(d, form_id, &fields[0])),
    }
}

#[inline(never)]
pub(super) fn place_in(d: &Dock, f: &Form) -> (usize, usize) {
    place_for(d, &f.id, &f.fields)
}

#[inline(never)]
pub(super) fn ensure_dock<'a>(d: &'a mut Dock, f: &Form) -> &'a mut Dock {
    if d.state.for_form(&f.id).is_none() {
        let focus = pick_focus_in(d, f, 0);
        (d.tab, d.focus) = (0, focus);
        step(&mut d.state, Event::Ensure { form: &f.id, focus });
    }
    d
}

pub(super) fn editing_key(d: &Dock, form_id: &str, field_key: &str) -> bool {
    !d.typed.is_empty()
        && d.typed.iter().any(|(k, t)| {
            t.focused && k.strip_prefix(form_id).and_then(|rest| rest.strip_prefix('/')) == Some(field_key)
        })
}

fn has_typed_text_for(d: &Dock, form_id: &str, field_key: &str, trimmed: bool) -> bool {
    !d.typed.is_empty()
        && d.typed.get(&format!("{form_id}/{field_key}")).is_some_and(|t| {
            if trimmed { !t.text.trim().is_empty() } else { !t.text.is_empty() }
        })
}

#[inline(never)]
pub(super) fn has_typed_text_in(d: &Dock, f: &Form, tab: usize, trimmed: bool) -> bool {
    has_typed_text_for(d, &f.id, &f.fields[tab].key, trimmed)
}

#[inline(never)]
pub(super) fn answered_in(d: &Dock, f: &Form, tab: usize) -> bool {
    let k = f.key(tab);
    d.picks.get(&k).is_some_and(|p| !p.is_empty()) || (d.custom_on(&k) && has_typed_text_in(d, f, tab, true))
}

#[inline(never)]
pub(super) fn problem_in(d: &Dock, f: &Form, tab: usize) -> Option<Problem> {
    let field = &f.fields[tab];
    let k = f.key(tab);
    let n = d.picks.get(&k).map_or(0, Vec::len) + usize::from(d.custom_on(&k) && has_typed_text_in(d, f, tab, true));
    if n == 0 {
        return field.required.then_some(match field.min_items {
            Some(min) if min > 1 => Problem::Min(min),
            _ => Problem::Required,
        });
    }
    if let Some(min) = field.min_items && n < min { return Some(Problem::Min(min)); }
    if let Some(max) = field.max_items && n > max { return Some(Problem::Max(max)); }
    None
}

#[inline(never)]
pub(super) fn initial_focus_for(d: &Dock, form_id: &str, fields: &[Field]) -> String {
    let (tab, _) = place_for(d, form_id, fields);
    let field = &fields[tab];
    let n = row_count(field);
    if n == 0 && !has_custom(field) {
        "q-dismiss".to_owned()
    } else if has_custom(field)
        && (n == 0 || (!d.custom.is_empty() && d.custom_on(&format!("{form_id}/{}", field.key)) && has_typed_text_for(d, form_id, &field.key, false)))
    {
        "q-input".to_owned()
    } else {
        format!("q-options-{tab}")
    }
}

pub(super) fn press_option<S: DockHost>(s: &mut S, bound: &std::rc::Rc<BoundRequest>, expected_tab: usize, i: usize, tx: &mut Tx) {
    let Some(f) = asking_for(s, bound) else { return };
    if busy(s, &f) || s.dock().confirm.is_for(&f.id) {
        return;
    }
    let (tab, _) = place(s, &f);
    if tab != expected_tab {
        return;
    }
    let Some(value) = option_value(&f, tab, i) else { return };
    s.dock().note_interacted(&f.id);
    select(s, &f, tab, i);
    let d = dock(s, &f);
    d.focus = i;
    let modality = InputModality::from_visible(tx.focus_visible());
    step(&mut d.state, Event::Highlight { option: i, modality });
    if !f.multi(tab) {
        ops::question_confirm_single(s, &f, std::rc::Rc::clone(bound), tab, value, tx);
    }
}

pub(super) struct OptionContent<'a> {
    pub role: &'static str,
    pub multi: bool,
    pub idx: usize,
    pub label: &'a str,
    pub desc: &'a str,
    pub picked: bool,
    pub instant: bool,
    pub unpicked: Option<Color>,
    pub gap: f32,
}

pub(super) fn attach_option_content(base: El, p: &Pal, opt: OptionContent<'_>) -> El {
    let main = col()
        .key("main").grow(1.0).shrink().gap(opt.gap)
        .child(text(opt.label.to_owned()).key("label").dir(rune::Direction::Auto).font(LABEL).color(p.text).wrap_anywhere())
        .children((!opt.desc.is_empty()).then(|| text(opt.desc.to_owned()).key("description").dir(rune::Direction::Auto).font(DESC).color(p.muted).wrap_anywhere()));
    let base = base.key(format!("q-opt-{}", opt.idx))
        .role(opt.role)
        .label(opt.label.to_owned())
        .checked(opt.picked);
    let base = if opt.desc.is_empty() { base } else { base.description(opt.desc.to_owned()) };
    base
        .no_focus_ring()
        .children(opt.multi.then(|| mark(p, opt.picked, opt.instant, opt.unpicked)))
        .child(main)
        .children((opt.idx < 9).then(|| shortcut(p, opt.idx + 1, opt.picked, opt.instant)))
}

pub(super) fn header_icon_btn(p: &Pal, key: &'static str, label: &'static str, glyph: El, live: bool) -> El {
    let b = el().key(key).role("button").label(label).size(28.0, 28.0).radius(6.0).center().child(glyph);
    if live { b.focus_default(p).help(label).help_above().hover(p.hover).press(p.pressed) } else { b.opacity(0.5).disabled(true).focusable(false) }
}

pub(super) struct CustomInputSpec<S> {
    pub font: TextStyle,
    pub label: &'static str,
    pub ink: Color,
    pub placeholder_ink: Color,
    pub on_focus: fn(&mut S, &Form, usize),
    pub on_change: fn(&mut S, &Form, usize),
    pub on_key: fn(&mut S, &std::rc::Rc<BoundRequest>, Form, &KeyEvent, &mut Tx) -> bool,
}

#[inline(never)]
fn custom_input_face(p: &Pal, edit: &TextEdit, spellcheck: bool, font: TextStyle, label: &'static str, inks: (Color, Color)) -> El {
    let subs = rune::spell::system_substitution_prefs();
    crate::style::field(edit, font)
        .key("q-input")
        .spellcheck(spellcheck)
        .smart_period(subs.smart_period)
        .text_replacement(subs.text_replacement)
        .label(label)
        .landmark_entry()
        .dir(rune::Direction::Auto)
        .dir_by_paragraph()
        .wrap_anywhere()
        .w_full()
        .animate_edit_layout()
        .color(inks.0)
        .placeholder(label, inks.1)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
}

/// Shared `dir="auto"` custom-answer `textarea` + scroller (`session-question-dock-classic.tsx:725`, `question-prompt.css:361-420`).
pub(super) fn build_custom_input<S: DockHost>(s: &S, p: &Pal, f: &Form, bound: &std::rc::Rc<BoundRequest>, tab: usize, live: bool, spec: CustomInputSpec<S>) -> El {
    let empty_edit = TextEdit::new("");
    let edit = s.dock().typed.get(&f.key(tab)).unwrap_or(&empty_edit);
    let (id, field_key) = (f.id.clone(), f.fields[tab].key.clone());
    let (on_focus, on_change, on_key) = (spec.on_focus, spec.on_change, spec.on_key);
    let mut input = custom_input_face(p, edit, s.composer_spellcheck(), spec.font, spec.label, (spec.ink, spec.placeholder_ink));
    if live {
        let (b_edit, b_focus, b_change, b_key) = (
            std::rc::Rc::clone(bound),
            std::rc::Rc::clone(bound),
            std::rc::Rc::clone(bound),
            std::rc::Rc::clone(bound),
        );
        input = input
            .on_edit_opt(move |s: &mut S| {
                if !asking_matches(s, &b_edit) {
                    return None;
                }
                Some(s.dock_mut().typed_mut(&id, &field_key))
            })
            .on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| {
                if focused && let Some(f) = asking_for(s, &b_focus) {
                    s.composer_edit_mut().focused = false;
                    ops::question_cancel_confirm(s, tx);
                    on_focus(s, &f, place(s, &f).0);
                }
            })
            .on_input_change(move |s: &mut S, tx: &mut Tx| {
                if let Some(f) = asking_for(s, &b_change) {
                    ops::question_cancel_confirm(s, tx);
                    on_change(s, &f, place(s, &f).0);
                }
            })
            .on_input_key(move |s: &mut S, ev, tx| {
                let Some(f) = asking_for(s, &b_key) else { return false };
                s.dock_dictation_key(ev, tx) || on_key(s, &b_key, f, ev, tx)
            });
    } else {
        input = input.disabled(true).focusable(false);
    }
    let line_h = spec.font.line_px();
    let max_h = FIELD_MAX_LINES * line_h;
    // Size to content up to 6 lines (`w_full()`, not `.grow(1.0)`): a vertical scrollport with
    // `.grow(1.0)` sets `flex-basis: 0` on its inner viewport inside `wrap_scroll_area`, which
    // collapses the field to its 1-line `min_h`.
    crate::scroller::scroller(format!("q-input-scroll-{tab}"))
        .build::<S>(p, col().w_full().min_w(0.0).min_h(line_h).max_h(max_h), input)
}

/// `--question-feedback-duration: 120ms` (`question-prompt.css`, `[data-keyboard="true"]` = 0s).
pub(super) fn feedback(keyboard: bool) -> Anim {
    if keyboard { Anim::INSTANT } else { Anim::new(Curve::tween(0.12, Easing::EASE)) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProgressMode {
    Dashes,
    Compact { show_counter: bool },
}

/// Evaluates whether the actual rendered question dock card is narrower than `min_w`.
/// Queries `question` (or `composer` on the first frame before `question` lays out) via a
/// threshold predicate so pane drags only invalidate memos on threshold crossings.
pub(super) fn dock_narrower_than(min_w: f32) -> bool {
    let pred = move |r: [f32; 4]| (r[2] > 0.0).then_some(r[2] < min_w);
    rune::memo::layout_with("question", pred)
        .flatten()
        .or_else(|| rune::memo::layout_with("composer", pred).flatten())
        .unwrap_or_else(|| {
            let est = if crate::style::narrow() { crate::style::dock_w().min(360.0) } else { crate::style::dock_w() };
            est < min_w
        })
}

/// Stable pixel width reserved for the compact counter slot (`"{total} / {total}"` + `8 pt` pad)
/// so stepping across digit boundaries (`9 -> 10`, `99 -> 100`) never shifts adjacent buttons.
fn compact_counter_w(total: usize) -> f32 {
    let max_label = format!("{total} / {total}");
    rune::text::measure(&max_label, &[], COUNTER, None).0.ceil() + 8.0
}

/// Width of the progress indicator in either dash or compact stepper mode.
pub(super) fn progress_w(total: usize, mode: ProgressMode) -> f32 {
    match mode {
        ProgressMode::Dashes => (total as f32 * 22.0 - 2.0).max(0.0),
        ProgressMode::Compact { show_counter: true } => 44.0 + compact_counter_w(total),
        ProgressMode::Compact { show_counter: false } => 42.0,
    }
}

/// Whether `total` questions should use the compact stepper instead of individual dashes, given
/// `other_w` (card padding + header gap + sibling buttons + minimum readable prompt/title width).
pub(super) fn use_compact_progress(total: usize, other_w: f32) -> bool {
    total > MAX_PROGRESS_DASHES || dock_narrower_than(other_w + progress_w(total, ProgressMode::Dashes))
}

#[inline(never)]
fn progress_step_btn_face(p: &Pal, key: &'static str, label: &'static str, keys: Option<Vec<String>>, glyph: El, enabled: bool) -> El {
    let b = el().key(key).role("button").label(label).size(20.0, 20.0).radius(4.0).focus_inset(p).center().child(glyph);
    if enabled {
        let b = b.hover(p.hover).press(p.pressed).help(label).help_above();
        match keys { Some(k) => b.help_keys(k), None => b }
    } else {
        b.opacity(0.35).disabled(true).focusable(false).hit()
    }
}

fn progress_step_btn<S: DockHost>(p: &Pal, bound: &std::rc::Rc<BoundRequest>, key: &'static str, label: &'static str, keys: Option<Vec<String>>, glyph: El, target: Option<usize>) -> El {
    let b = progress_step_btn_face(p, key, label, keys, glyph, target.is_some());
    match target {
        Some(target) => {
            let bound = std::rc::Rc::clone(bound);
            b.on_press(move |s: &mut S, tx: &mut Tx| if let Some(f) = asking_for(s, &bound) { s.dock().note_interacted(&f.id); jump(s, &f, target, tx); })
        }
        None => b,
    }
}

#[inline(never)]
fn compact_progress_glyphs(p: &Pal) -> (El, El) {
    let prev = icon(&ic::CHEVRON_RIGHT, 14.0).color(p.icon_muted).icon_rotation(PI).motion(Spring::NONE).mirror_in_rtl();
    let next = icon(&ic::CHEVRON_RIGHT, 14.0).color(p.icon_muted).mirror_in_rtl();
    (prev, next)
}

#[inline(never)]
fn compact_progress_row(p: &Pal, tab: usize, total: usize, show_counter: bool, prev: El, next: El) -> El {
    let counter = show_counter.then(|| {
        row().key("q-progress-count").min_w(compact_counter_w(total)).h(20.0).center()
            .help(opencode_i18n::t!("session.question.progress", current = tab + 1, total = total)).help_above()
            .child(rune::el::text_fmt(format_args!("{} / {}", tab + 1, total)).dir(rune::Direction::Ltr).font(COUNTER).color(p.muted))
    });
    row().key("q-progress").gap(2.0).center_y().hit().child(prev).children(counter).child(next)
}

#[inline(never)]
fn dash_segment_face(p: &Pal, i: usize, color: Color, live: bool, active: bool) -> El {
    let mut seg = el().key(format!("q-seg-{i}")).role("button").label(opencode_i18n::t!("ui.tool.questions.numbered", number = i + 1))
        .size(20.0, 20.0).radius(4.0).focus_inset(p).center().child(el().key("bar").size(14.0, 2.0).fill(color));
    if active {
        seg = seg.current(rune::Current::Step);
    }
    if live { seg.hover(p.hover) } else { seg.disabled(true).focusable(false).hit().cursor(rune::Cursor::NotAllowed) }
}

pub(super) fn progress<S: DockHost>(s: &S, p: &Pal, f: &Form, bound: &std::rc::Rc<BoundRequest>, tab: usize, live: bool, mode: ProgressMode) -> El {
    let total = f.fields.len();
    if let ProgressMode::Compact { show_counter } = mode {
        let (prev_glyph, next_glyph) = compact_progress_glyphs(p);
        let prev = progress_step_btn::<S>(p, bound, "q-progress-prev", opencode_i18n::t!("rune.question.previous"), Some(crate::keymap::Bind::QuestionBack.keycaps()), prev_glyph, (live && tab > 0).then(|| tab - 1));
        let next = progress_step_btn::<S>(p, bound, "q-progress-next", opencode_i18n::t!("rune.question.next"), None, next_glyph, (live && tab + 1 < total).then(|| tab + 1));
        return compact_progress_row(p, tab, total, show_counter, prev, next);
    }
    row().key("q-progress").gap(2.0).center_y().children((0..total).map(|i| {
        let active = i == tab;
        let color = if active { p.icon_muted } else if answered(s, f, i) { if opencode_ui::glass::is_active() && p.dark { p.accent } else { p.bg_accent } } else { p.q.layer4 };
        let seg = dash_segment_face(p, i, color, live, active);
        if live {
            let bound = std::rc::Rc::clone(bound);
            seg.on_press(move |s: &mut S, tx: &mut Tx| if let Some(f) = asking_for(s, &bound) { jump(s, &f, i, tx) })
        } else {
            seg
        }
    }))
}

/// Multi-select checkbox mark (`question-option-check`, `question-prompt.css:255-317`).
pub(super) fn mark(p: &Pal, picked: bool, keyboard: bool, unpicked: Option<Color>) -> El {
    let b = el().key("box").size(16.0, 16.0).center().radius(4.0).motion(Spring::NONE);
    let b = if picked {
        b.fill(p.bg_accent).gradient(Color::WHITE.alpha(0.2), Color::WHITE.alpha(0.0))
    } else if let Some(fill) = unpicked && !opencode_ui::glass::is_active() {
        b.fill(fill)
    } else {
        b.fill(if opencode_ui::glass::is_active() { p.hover } else { p.bg_base }).gradient(Color::WHITE.alpha(0.06), Color::WHITE.alpha(0.0))
    };
    let b = b.box_shadow(Shadow { spread: 0.5, color: p.q.border_strong, inset: true, ..Shadow::default() });
    let inner = icon(&ic::CHECK, 16.0).key("check").color(p.icon_contrast);
    el().key("mark").size(16.0, 20.0).center().child(b.child(inner.opacity(if picked { 1.0 } else { 0.0 }).opacity_motion(feedback(keyboard))))
}

/// `keybind-v2` (`keybind.css` `--keybind-transition-duration`).
pub(super) fn shortcut(p: &Pal, n: usize, picked: bool, keyboard: bool) -> El {
    use crate::keycap::{Size, Tone, fill as cap_fill, ink as cap_ink, optical_offset};
    let ease = feedback(keyboard);
    let (side, _, radius, _, font) = Size::Sm.metrics();
    let label = n.to_string();
    let (dx, dy) = optical_offset(&label, font);
    let layer = |key: &'static str, on: bool| el().key(key).absolute(0.0, 0.0).w_full().h_full().radius(radius).opacity(if on { 1.0 } else { 0.0 }).opacity_motion(ease);
    let fill = layer("fill", !picked).fill(cap_fill(p, Tone::Row));
    let ring = layer("ring", picked).fill(cap_fill(p, Tone::Selected)).box_shadow(Shadow { spread: 0.75, color: p.q.border_strong, inset: true, ..Shadow::default() });
    let glyph = text(label).font(font).color(cap_ink(p, if picked { Tone::Selected } else { Tone::Row })).offset(dx, dy);
    row().key("shortcut").h(20.0).self_center().center_y().child(row().key("cap").w(side).h(side).center().radius(radius).child(fill).child(ring).child(glyph))
}

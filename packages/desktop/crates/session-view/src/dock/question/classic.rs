//! Desktop's default question dock, Classic (`session-question-dock-classic.tsx`,
//! `question-prompt.css`), plus shared UI building blocks consumed by both Classic and Composer.

use std::f32::consts::PI;

use rune::{Anim, Color, Curve, Easing, El, Key, KeyEvent, Shadow, Spring, TextEdit, TextStyle, Transition, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::composer_fold::run_dock_event;
use super::*;
use crate::dock::{BUTTON, Variant, button, face_transition};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::style::readable;

const HEAD: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
pub(super) const QUESTION: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
const HINT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
pub(super) const LABEL: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// `option-description` (`packages/session-ui/src/components/question-prompt.css`) & `question-custom-input` (`question-prompt.css:397-420`).
pub(super) const DESC: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).tracking(0.05);
pub(super) const INPUT: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0);
/// Compact question counter (`3 / 38`): muted tabular digits so width stays steady while stepping.
const COUNTER: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).features("\"tnum\"");
/// Maximum questions drawn as individual clickable dashes (`20 pt` + `2 pt` gap each) even on wide
/// docks before switching to the compact stepper/counter.
const MAX_PROGRESS_DASHES: usize = 8;
/// Horizontal padding on the Composer body card (`pl(16) + pr(12)`) and header gap (`12`).
pub(super) const COMPOSER_HEADER_CHROME: f32 = 28.0 + 12.0;
/// Horizontal padding on the Classic body card (`pl(16) + pr(16)`), header gap (`12`), and fold chevron (`28 + 8`).
const CLASSIC_HEADER_CHROME: f32 = 32.0 + 12.0 + 36.0;
/// Minimum readable width reserved for the question prompt beside header actions before switching
/// to compact progress or stacking actions above the prompt.
pub(super) const MIN_PROMPT_W: f32 = 148.0;
/// Minimum readable width reserved for the Classic `q-title` (`"1 of 8 questions"`) beside dashes.
const MIN_CLASSIC_TITLE_W: f32 = 128.0;

const TRAY_H: f32 = 53.0;
const TUCK: f32 = 9.0;
pub(super) const PANE_GAP: f32 = 8.0;
pub(super) const MIN_H: f32 = 240.0;
pub(super) const FOLD: Spring = Spring::new(0.3, 0.0);

fn custom_label() -> &'static str {
    opencode_i18n::t!("ui.question.custom.answerPlaceholder")
}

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
    let body = col()
        .key("question").w_full().pt(pad[0]).pr(pad[1]).pb(pad[2]).pl(pad[3]).gap(gap)
        .radius(crate::composer::RADIUS).fill(p.bg_base).transition(fade)
        .child(header).children(options).children(extra).elevate(p.raised);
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

pub(super) fn press_option<S: DockHost>(s: &mut S, i: usize, composer_mode: bool, tx: &mut Tx) {
    let Some(f) = asking(s) else { return };
    s.dock().note_interacted(&f.id);
    let (tab, _) = place(s, &f);
    select(s, &f, tab, i);
    let d = dock(s, &f);
    d.focus = i;
    let modality = InputModality::from_visible(tx.focus_visible());
    let ev = if composer_mode { Event::Highlight { option: i, modality } } else { Event::Modality(modality) };
    step(&mut d.state, ev);
    if composer_mode && !f.multi(tab) {
        next(s, &f, tx);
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
    base.key(format!("q-opt-{}", opt.idx))
        .role(opt.role)
        .label(opt.label.to_owned())
        .checked(opt.picked)
        .no_focus_ring()
        .child(mark(p, opt.multi, opt.picked, opt.instant, opt.unpicked))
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
    pub on_key: fn(&mut S, &KeyEvent, &mut Tx) -> bool,
}

#[inline(never)]
fn custom_input_face(p: &Pal, edit: &TextEdit, spellcheck: bool, font: TextStyle, label: &'static str, inks: (Color, Color)) -> El {
    crate::style::field(edit, font)
        .key("q-input")
        .spellcheck(spellcheck)
        .label(label)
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
pub(super) fn build_custom_input<S: DockHost>(s: &S, p: &Pal, f: &Form, tab: usize, live: bool, spec: CustomInputSpec<S>) -> El {
    let empty_edit = TextEdit::new("");
    let edit = s.dock().typed.get(&f.key(tab)).unwrap_or(&empty_edit);
    let (id, field_key) = (f.id.clone(), f.fields[tab].key.clone());
    let (on_focus, on_change, on_key) = (spec.on_focus, spec.on_change, spec.on_key);
    let mut input = custom_input_face(p, edit, s.composer_spellcheck(), spec.font, spec.label, (spec.ink, spec.placeholder_ink));
    if live {
        input = input
            .on_edit(move |s: &mut S| s.dock_mut().typed_mut(&id, &field_key))
            .on_focus_change(move |s: &mut S, focused: bool, _tx: &mut Tx| {
                if focused {
                    s.composer_edit_mut().focused = false;
                    if let Some(f) = asking(s) {
                        on_focus(s, &f, place(s, &f).0);
                    }
                }
            })
            .on_input_change(move |s: &mut S, _| {
                if let Some(f) = asking(s) {
                    on_change(s, &f, place(s, &f).0);
                }
            })
            .on_input_key(move |s: &mut S, ev, tx| s.dock_dictation_key(ev, tx) || on_key(s, ev, tx));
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

fn footer_btn<S: DockHost>(p: &Pal, key: &'static str, label: &'static str, variant: Variant, keys: Vec<String>, live: bool, action: fn(&mut S, &Form, &mut Tx)) -> El {
    let b = button(p, key, label, variant, None, live).help(label).help_keys(keys).help_above();
    if live { b.on_press(move |s: &mut S, tx: &mut Tx| if let Some(f) = asking(s) { action(s, &f, tx) }) } else { b }
}

pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let f = asking(s)?;
    let (tab, focus) = place(s, &f);
    let (field, multi, k) = (&f.fields[tab], f.multi(tab), f.key(tab));
    let (list, live, minimized, editing) = (rows(field), !busy(s, &f), s.dock().is_minimized(&f.id), editing(s, &f, tab));
    let picks = s.dock().picks.get(&k).cloned().unwrap_or_default();
    let total = f.fields.len();
    let keyboard = s.dock().is_keyboard(&f.id);
    let (ring, instant, max) = (keyboard && !editing, keyboard || s.reduced_motion(), max_dock_h(s));

    let progress_el = (total > 1).then(|| {
        let mode = if use_compact_progress(total, CLASSIC_HEADER_CHROME + MIN_CLASSIC_TITLE_W) {
            ProgressMode::Compact { show_counter: false }
        } else {
            ProgressMode::Dashes
        };
        progress(s, p, &f, tab, live, mode)
    });
    let header = classic_header(p, field, (tab, total), [multi, minimized], max, (progress_el, chevron::<S>(p, minimized, live)));

    let options = (!minimized).then(|| {
        let role = if multi { "checkbox" } else { "radio" };
        let mut answers = col().key(format!("q-options-{tab}")).w_full().gap(6.0).role(if multi { "group" } else { "radiogroup" }).on_key(|s: &mut S, ev, tx| super::key(s, ev, tx));
        for (i, (value, label, desc)) in list.iter().enumerate() {
            let picked = picks.contains(value);
            let base = card(p, picked, ring && focus == i, instant).items_start().padding(10.0);
            let item = attach_option_content(base, p, OptionContent { role, multi, idx: i, label, desc, picked, instant, unpicked: None, gap: 4.0 });
            let item = if live {
                item.on_press(move |s: &mut S, tx: &mut Tx| press_option(s, i, false, tx))
            } else {
                item.disabled(true).focusable(false)
            };
            answers = answers.child(item);
        }
        if has_custom(field) {
            answers = answers.child(custom(s, p, &f, tab, multi, editing, ring && focus >= list.len()));
        }
        options_scroll(s, &f.id, tab, col().w_full().shrink().min_h(0.0).mx(-4.0).my(-4.0), answers.padding(4.0))
    });

    let body = wrap_body_card(
        s, p, header, options, minimized.then(|| el().key("q-folded").w_full().h(0.0)),
        [10.0, 16.0, 12.0, 16.0], 12.0, max.map(|m| (m - (TRAY_H - TUCK)).max(0.0)),
    );

    let last = f.last(tab);
    let dismiss_btn = footer_btn::<S>(p, "q-dismiss", opencode_i18n::t!("ui.common.dismiss"), Variant::GhostMuted, vec![opencode_i18n::t!("common.key.esc").to_owned()], live, dismiss::<S>);
    let back_btn = (tab > 0).then(|| {
        footer_btn::<S>(p, "q-back", opencode_i18n::t!("ui.common.back"), Variant::Neutral, crate::keymap::Bind::QuestionBack.keycaps(), live, |s: &mut S, f, tx| {
            jump(s, f, place(s, f).0.saturating_sub(1), tx)
        })
    });
    let next_lbl = if last { opencode_i18n::t!("ui.common.submit") } else { opencode_i18n::t!("ui.common.next") };
    let next_btn = footer_btn::<S>(p, "q-next", next_lbl, if last { Variant::Contrast } else { Variant::Neutral }, submit_keys(s.dock_question_submit()), live, next::<S>)
        .w(advance_button_w())
        .justify_center();
    let footer = classic_footer(p, dock_fade(s), dismiss_btn, back_btn, next_btn);
    Some(vec![body, footer])
}

#[inline(never)]
fn advance_button_w() -> f32 {
    [opencode_i18n::t!("ui.common.next"), opencode_i18n::t!("ui.common.submit")]
        .map(|l| rune::text::measure(l, &[], BUTTON, None).0)
        .into_iter()
        .fold(0.0, f32::max)
        + 24.0
}

#[inline(never)]
fn classic_header(p: &Pal, field: &opencode_kit::model::Field, pos: (usize, usize), flags: [bool; 2], max: Option<f32>, actions: (Option<El>, El)) -> El {
    let ((tab, total), [multi, minimized]) = (pos, flags);
    let title = if total == 1 { opencode_i18n::t!("session.question.title").to_owned() } else { opencode_i18n::t!("session.question.progress", current = tab + 1, total = total) };
    let top = row().key("q-top").w_full().min_h(28.0).gap(12.0).center_y()
        .child(text(title).key("q-title").font(HEAD).color(p.muted).wrap_anywhere().shrink().min_w(0.0))
        .child(spacer().min_w(0.0))
        .child(row().key("q-header-actions").gap(8.0).center_y().children(actions.0).child(actions.1));
    let hint = if multi { opencode_i18n::t!("ui.question.classic.multiHint") } else { opencode_i18n::t!("ui.question.singleHint") };
    let text_and_hint = col().w_full().gap(8.0)
        .child(prompt_text(p, field_prompt(field), minimized.then_some(3)))
        .children((!minimized).then(|| text(hint).key("q-hint").font(HINT).color(p.faint).wrap()));
    col().key("q-header").w_full().gap(4.0).child(top).child(details_scroll(tab, max, col().w_full().shrink().min_h(0.0), text_and_hint))
}

#[inline(never)]
fn classic_footer(p: &Pal, fade: Transition, dismiss_btn: El, back_btn: Option<El>, next_btn: El) -> El {
    row().key("question-footer").w_full().mt(-TUCK).pt(16.0).pb(8.0).px(8.0)
        .corners([0.0, 0.0, crate::composer::RADIUS, crate::composer::RADIUS])
        .fill(p.layer1).border_sides([0.5, 0.5, 0.5, 0.5], p.border).border_layout().paint_order(-1)
        .center_y().transition(fade)
        .child(dismiss_btn).child(spacer()).child(row().key("q-actions").gap(8.0).children(back_btn).child(next_btn))
}

/// `--question-feedback-duration: 120ms` (`question-prompt.css`, `[data-keyboard="true"]` = 0s).
pub(super) fn feedback(keyboard: bool) -> Anim {
    if keyboard { Anim::INSTANT } else { Anim::new(Curve::tween(0.12, Easing::EASE)) }
}

/// `question-option` (`question-prompt.css:2,186-194,488`, `anomalyco/opencode#66169`).
fn card(p: &Pal, picked: bool, ring: bool, keyboard: bool) -> El {
    let c = row().w_full().gap(8.0).radius(6.0).fill(p.bg_base).motion(Spring::NONE).hover_motion(crate::style::INSTANT, crate::style::INSTANT);
    let c = if picked {
        let [far, near, edge_ring, edge] = p.raised;
        c.box_shadow(edge).box_shadow(edge_ring).box_shadow(near).box_shadow(far)
    } else {
        c.hover(p.layer1).box_shadow(Shadow { spread: 0.5, color: p.border, inset: true, ..Shadow::default() })
    };
    let c = if ring { c.box_shadow(Shadow { spread: if p.forced { 3.0 } else { crate::focus::WIDTH }, color: p.q.focus, inset: true, ..Shadow::default() }) } else { c };
    c.child(el().key("wash").absolute(0.0, 0.0).w_full().h_full().radius(6.0).fill(p.layer2).opacity(if picked { 1.0 } else { 0.0 }).opacity_motion(feedback(keyboard)))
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

fn progress_step_btn<S: DockHost>(p: &Pal, key: &'static str, label: &'static str, keys: Option<Vec<String>>, glyph: El, target: Option<usize>) -> El {
    let b = progress_step_btn_face(p, key, label, keys, glyph, target.is_some());
    match target {
        Some(target) => b.on_press(move |s: &mut S, tx: &mut Tx| if let Some(f) = asking(s) { s.dock().note_interacted(&f.id); jump(s, &f, target, tx); }),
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
fn dash_segment_face(p: &Pal, i: usize, color: Color, live: bool) -> El {
    let seg = el().key(format!("q-seg-{i}")).role("button").label(opencode_i18n::t!("ui.tool.questions.numbered", number = i + 1))
        .size(20.0, 20.0).radius(4.0).focus_inset(p).center().child(el().key("bar").size(14.0, 2.0).fill(color));
    if live { seg.hover(p.hover) } else { seg.disabled(true).focusable(false).hit().cursor(rune::Cursor::NotAllowed) }
}

pub(super) fn progress<S: DockHost>(s: &S, p: &Pal, f: &Form, tab: usize, live: bool, mode: ProgressMode) -> El {
    let total = f.fields.len();
    if let ProgressMode::Compact { show_counter } = mode {
        let (prev_glyph, next_glyph) = compact_progress_glyphs(p);
        let prev = progress_step_btn::<S>(p, "q-progress-prev", opencode_i18n::t!("rune.question.previous"), Some(crate::keymap::Bind::QuestionBack.keycaps()), prev_glyph, (live && tab > 0).then(|| tab - 1));
        let next = progress_step_btn::<S>(p, "q-progress-next", opencode_i18n::t!("rune.question.next"), None, next_glyph, (live && tab + 1 < total).then(|| tab + 1));
        return compact_progress_row(p, tab, total, show_counter, prev, next);
    }
    row().key("q-progress").gap(2.0).center_y().children((0..total).map(|i| {
        let color = if i == tab { p.icon_muted } else if answered(s, f, i) { p.bg_accent } else { p.q.layer4 };
        let seg = dash_segment_face(p, i, color, live);
        if live { seg.on_press(move |s: &mut S, tx: &mut Tx| if let Some(f) = asking(s) { jump(s, &f, i, tx) }) } else { seg }
    }))
}

fn chevron<S: DockHost>(p: &Pal, minimized: bool, live: bool) -> El {
    let label = if minimized { opencode_i18n::t!("session.question.restore") } else { opencode_i18n::t!("session.question.minimize") };
    let glyph = crate::style::turn_icon_spring(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted), if minimized { PI } else { 0.0 }, FOLD);
    let b = header_icon_btn(p, "q-minimize", label, glyph, live).expanded(!minimized);
    if !live {
        return b;
    }
    b.on_press(|s: &mut S, tx: &mut Tx| {
        let Some(f) = asking(s) else { return };
        let (tab, _) = place(s, &f);
        stop_typing(s, &f, tab);
        let next_min = !s.dock().is_minimized(&f.id);
        dock(s, &f).focus = pick_focus(s, &f, tab);
        run_dock_event(s, &f, tab, Event::Fold { classic: true, minimized: next_min }, tx);
    })
}

/// `question-option-check` (`question-prompt.css:255-317`, `question-answer-composer.css:145-147`).
pub(super) fn mark(p: &Pal, multi: bool, picked: bool, keyboard: bool, unpicked: Option<Color>) -> El {
    let b = el().key("box").size(16.0, 16.0).center().radius(if multi { 4.0 } else { 8.0 }).motion(Spring::NONE);
    let b = if picked {
        b.fill(p.bg_accent).gradient(Color::WHITE.alpha(0.2), Color::WHITE.alpha(0.0))
    } else if let Some(fill) = unpicked {
        b.fill(fill)
    } else {
        b.fill(p.bg_base).gradient(Color::WHITE.alpha(0.06), Color::WHITE.alpha(0.0))
    };
    let b = if picked && !multi { b } else { b.box_shadow(Shadow { spread: 0.5, color: p.q.border_strong, inset: true, ..Shadow::default() }) };
    let inner = if multi {
        icon(&ic::CHECK, 16.0).key("check").color(p.icon_contrast)
    } else {
        el().key("dot").size(6.0, 6.0).radius(3.0).fill(p.q.dot).box_shadow(Shadow { y: 0.5, blur: 0.5, color: Color::BLACK.alpha(0.4), ..Shadow::default() })
    };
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

/// `question-option[data-custom]` (`question-prompt.css:361-420`, `anomalyco/opencode#66169`).
fn custom<S: DockHost>(s: &S, p: &Pal, f: &Form, tab: usize, multi: bool, editing: bool, ring: bool) -> El {
    let (live, i, on) = (!busy(s, f), rows(&f.fields[tab]).len(), s.dock().custom_on(&f.key(tab)));
    let input = build_custom_input::<S>(
        s,
        p,
        f,
        tab,
        live,
        CustomInputSpec {
            font: INPUT,
            label: custom_label(),
            ink: p.text,
            placeholder_ink: if editing { p.faint } else { p.text },
            on_focus: |s, f, tab| {
                let n = rows(&f.fields[tab]).len();
                let d = dock(s, f);
                d.focus = n;
                step(&mut d.state, Event::Modality(InputModality::Pointer));
            },
            on_change: |s, f, tab| {
                let (k, multi) = (f.key(tab), f.multi(tab));
                mark_custom_active(dock(s, f), &k, multi);
            },
            on_key: typed_key::<S>,
        },
    );
    let keyboard = s.dock().is_keyboard(&f.id) || s.reduced_motion();
    let mark_el = custom_mark_face(p, [multi, on, keyboard, live]);
    let mark_el = if live {
        mark_el.on_press(|s: &mut S, _: &mut Tx| if let Some(f) = asking(s) { toggle_custom(s, &f, place(s, &f).0); set_modality(s, &f, InputModality::Pointer); })
    } else {
        mark_el
    };
    let row_card = custom_row_frame(p, i, [multi, on, editing, ring, keyboard, live], mark_el, input);
    if live {
        row_card.on_press(|s: &mut S, _: &mut Tx| if let Some(f) = asking(s) { start_typing(s, &f, place(s, &f).0); set_modality(s, &f, InputModality::Pointer); })
    } else {
        row_card
    }
}

#[inline(never)]
fn custom_mark_face(p: &Pal, [multi, on, keyboard, live]: [bool; 4]) -> El {
    let role = if multi { "checkbox" } else { "radio" };
    let mark_el = mark(p, multi, on, keyboard, None).key("q-custom-mark").mt(4.0).role(role).label(custom_label());
    if live { mark_el.cursor(rune::Cursor::Pointer) } else { mark_el.disabled(true).focusable(false) }
}

#[inline(never)]
fn custom_row_frame(p: &Pal, i: usize, [multi, on, editing, ring, keyboard, live]: [bool; 6], mark_el: El, input: El) -> El {
    let field_box = col().key("q-field").grow(1.0).min_w(0.0).min_h(28.0).pt(5.0).pb(5.0);
    let input = if editing {
        field_box.px(8.0).radius(6.0).fill(p.bg_base).gradient(Color::WHITE.alpha(0.02), Color::WHITE.alpha(0.0))
            .box_shadow(Shadow { spread: 1.0, color: p.q.focus, inset: true, ..Shadow::default() }).child(input)
    } else {
        field_box.child(input)
    };
    let role = if multi { "checkbox" } else { "radio" };
    let row_card = card(p, on, ring, keyboard).key("q-custom").role(role).label(custom_label()).checked(on).no_focus_ring()
        .min_h(40.0).px(10.0).pt(6.0).pb(6.0).items_start()
        .child(mark_el).child(input).children((i < 9).then(|| shortcut(p, i + 1, on, keyboard)));
    if live { row_card } else { row_card.disabled(true).focusable(false) }
}

/// Classic dock keyboard navigation (`session-question-dock-classic.tsx:235-247,335-457`).
pub fn key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(f) = asking(s) else { return false };
    if !focus_in_dock(tx.focused()) {
        return false;
    }
    let (tab, focus) = place(s, &f);
    let field = &f.fields[tab];
    let n = rows(field).len();
    let focus = focused_option(tx.focused(), n, has_custom(field)).unwrap_or(focus);
    let (total_opts, minimized) = (count(field), s.dock().is_minimized(&f.id));
    if busy(s, &f) {
        return is_busy_key(ev);
    }
    if ev.key == Key::Escape {
        step(&mut dock(s, &f).state, Event::Modality(InputModality::Keyboard));
        dismiss(s, &f, tx);
        return true;
    }
    if step_back_or_advance(s, &f, tab, ev, false, |s, f, _, tx| next(s, f, tx), tx) {
        return true;
    }
    let m = ev.mods;
    if editing(s, &f, tab) || tx.focused() == Some("q-input") || m.alt || m.ctrl || m.cmd || matches!(ev.key, Key::Command(_)) {
        return false;
    }
    if let Some(i) = digit_option(ev) {
        if minimized || i >= total_opts {
            return false;
        }
        step(&mut dock(s, &f).state, Event::Modality(InputModality::Keyboard));
        if i == n {
            toggle_custom(s, &f, tab);
        } else {
            select(s, &f, tab, i);
            dock(s, &f).focus = i;
        }
        reveal(s, tx);
        return true;
    }
    if minimized || !focus_in_options(tx.focused()) {
        return false;
    }
    let to = direction_target(&ev.key, focus, total_opts);
    if let Some(to) = to {
        s.dock().note_interacted(&f.id);
        tx.instant();
        let d = dock(s, &f);
        d.focus = to;
        step(&mut d.state, Event::Modality(InputModality::Keyboard));
        if to >= n && ev.key != Key::Home {
            enter_field(s, &f, tab);
        }
        reveal(s, tx);
        return true;
    }
    let (space, enter_kind) = (matches!(&ev.key, Key::Text(t) if t == " "), enter(ev, s.dock_question_submit()));
    if !space && enter_kind.is_none() {
        return false;
    }
    if enter_kind == Some(Enter::Submit) && !s.dock().allow_submit_key(&f.id, s.clock()) {
        return true;
    }
    if tx.key_repeat() {
        return true;
    }
    s.dock().note_interacted(&f.id);
    step(&mut dock(s, &f).state, Event::Modality(InputModality::Keyboard));
    match enter_kind {
        Some(Enter::Submit) if focus < n => {
            if !f.multi(tab) {
                select(s, &f, tab, focus);
            }
            next(s, &f, tx);
        }
        Some(Enter::Submit) if f.multi(tab) => next(s, &f, tx),
        Some(Enter::Submit) if !has_typed_text(s, &f, tab, true) => toggle_custom(s, &f, tab),
        Some(Enter::Submit) => {
            let k = f.key(tab);
            mark_custom_active(dock(s, &f), &k, false);
            next(s, &f, tx);
        }
        _ if focus >= n => toggle_custom(s, &f, tab),
        _ => select(s, &f, tab, focus),
    }
    true
}

/// Keys inside Classic's open custom-answer field (`session-question-dock-classic.tsx:738-771`).
fn typed_key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(f) = asking(s) else { return false };
    let (tab, _) = place(s, &f);
    if busy(s, &f) {
        return is_busy_key(ev);
    }
    let (n, m) = (rows(&f.fields[tab]).len(), ev.mods);
    if ev.key == Key::Escape {
        blur_typing(s, &f, tab);
        let d = dock(s, &f);
        d.focus = n;
        step(&mut d.state, Event::Modality(InputModality::Keyboard));
        reveal(s, tx);
        return true;
    }
    if advance(ev) || back(ev) {
        stop_typing(s, &f, tab);
        return key(s, ev, tx);
    }
    let at_start = s.dock().typed.get(&f.key(tab)).is_none_or(|t| !t.is_composing() && t.focus == 0 && t.anchor == 0);
    if ev.key == Key::Up && n > 0 && at_start && !m.shift && !m.alt && !m.cmd && !m.ctrl {
        tx.instant();
        stop_typing(s, &f, tab);
        let d = dock(s, &f);
        d.focus = n - 1;
        step(&mut d.state, Event::Modality(InputModality::Keyboard));
        reveal(s, tx);
        return true;
    }
    if !m.cmd && !m.ctrl && handle_typed_enter(s, &f, tab, ev, s.dock_question_submit(), tx) {
        return true;
    }
    s.dock_shortcut(ev, tx)
}

pub(super) fn land<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    if rows(&f.fields[tab]).is_empty() && has_custom(&f.fields[tab]) {
        enter_field(s, f, tab);
        tx.focus_when_shown("q-input", false);
    } else {
        reveal(s, tx);
    }
}

#[inline(never)]
fn direction_target(key: &Key, focus: usize, total_opts: usize) -> Option<usize> {
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    match key {
        Key::Left if rtl => Some((focus + 1).min(total_opts - 1)),
        Key::Right if rtl => Some(focus.saturating_sub(1)),
        Key::Down | Key::Right => Some((focus + 1).min(total_opts - 1)),
        Key::Up | Key::Left => Some(focus.saturating_sub(1)),
        Key::Home => Some(0),
        Key::End => Some(total_opts - 1),
        _ => None,
    }
}

#[inline(never)]
fn reveal_in(d: &Dock, f: &Form, tx: &mut Tx) {
    let (tab, focus) = place_in(d, f);
    let field = &f.fields[tab];
    let key = if focus >= rows(field).len() && has_custom(field) { "q-custom".to_owned() } else { format!("q-opt-{focus}") };
    tx.focus(key.clone(), true);
    tx.scroll_into_view_in(format!("q-scroll-{}-{tab}", f.id), key);
}

fn reveal<S: DockHost>(s: &S, tx: &mut Tx) {
    if let Some(f) = asking(s) { reveal_in(s.dock(), &f, tx); }
}

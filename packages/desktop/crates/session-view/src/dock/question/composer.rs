//! Composer-integrated question dock (`session-question-dock-classic.tsx` with `composer=true`,
//! `question-answer-composer.css`, `opencode#66825`): preset answers in a raised card above,
//! and a composer-styled custom answer field with the single Next/Send icon button 8 pt below.

use rune::{Anim, Color, Curve, Easing, El, Key, KeyEvent, Spring, TextEdit, TextStyle, Transition, Tx, col, row, text};

use super::classic::{DESC, LABEL, MIN_H, PANE_GAP, QUESTION, advance, back, enter_field, mark, shortcut};
use super::composer_fold;
use super::*;
use crate::dock::{Variant, button, face_transition, flat};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::style::readable;

/// Composer custom-answer input: 13 px on `--line-height-base` (20 px, `question-answer-composer.css:164`).
const COMPOSER_INPUT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
/// Approximate composer footer card height (8 pt pad + 28 pt min row + 8 pt pad + 8 pt gap).
const FOOTER_H: f32 = 52.0;

fn answer_label() -> &'static str {
    opencode_i18n::t!("ui.question.custom.placeholder")
}

/// The active option index in composer mode: explicit `active_option` when browsing the list,
/// else the resting option when focus is outside the composer field.
fn active_option<S: DockHost>(s: &S, f: &Form, tab: usize, n: usize, editing_here: bool) -> Option<usize> {
    if n == 0 || editing_here {
        return None;
    }
    let d = s.dock();
    if d.form == f.id {
        d.active_option.filter(|&i| i < n)
    } else {
        Some(resting_option(s, f, tab).min(n - 1))
    }
}

/// The answer the list highlights when it takes focus: the first picked one, or the first
/// (`session-question-dock-classic.tsx:287-292`).
pub(super) fn resting_option<S: DockHost>(s: &S, f: &Form, tab: usize) -> usize {
    let k = f.key(tab);
    let picks = s.dock().picks.get(&k);
    rows(&f.fields[tab])
        .iter()
        .position(|(v, ..)| picks.is_some_and(|p| p.contains(v)))
        .unwrap_or(0)
}

pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let f = asking(s)?;
    let (tab, _) = place(s, &f);
    let field = &f.fields[tab];
    let multi = f.multi(tab);
    let k = f.key(tab);
    let editing_here = editing(s, &f, tab);
    let list = rows(field);
    let n = list.len();
    let picks = s.dock().picks.get(&k).cloned().unwrap_or_default();
    let minimized = s.dock().is_minimized(&f.id);
    let active = active_option(s, &f, tab, n, editing_here);
    let reduced = s.reduced_motion();
    let fade = || if reduced { Transition::none() } else { face_transition(s.knobs()) };
    let max = s.dock_pane_h().map(|h| (h - PANE_GAP).max(MIN_H));
    let live = !super::busy(s, &f);
    let header_tint = composer_fold::header_tint(s, live);

    let text_of = if field.description.is_empty() { &field.title } else { &field.description };
    // Render question prompt as Markdown when open and containing formatting/paragraphs; folded in
    // composer mode it clamps to 2 lines (`session-question-dock-classic.tsx:1060`, `opencode#68559`).
    let has_md = !minimized && (text_of.contains('\n') || text_of.contains('`') || text_of.contains("**") || text_of.contains("- "));
    let question = if has_md {
        readable(p, col().key("q-text").w_full().child(crate::timeline::parts::markdown_view::<S>(p, text_of, 1.0, false)))
    } else {
        let q = text(text_of.clone()).key("q-text").font(QUESTION).color(p.text).wrap_anywhere();
        readable(p, if minimized { q.max_lines(2) } else { q })
    };
    let prob = (!minimized && s.dock().form == f.id && s.dock().checked == Some(tab)).then(|| problem(s, &f, tab)).flatten().map(|err| {
        let msg = match err {
            Problem::Required => opencode_i18n::t!("session.question.problem.required").to_owned(),
            Problem::Min(n) => opencode_i18n::plural!("session.question.problem.min", n),
            Problem::Max(n) => opencode_i18n::plural!("session.question.problem.max", n),
        };
        text(msg).key("q-problem").role("alert").font(QUESTION).color(p.danger).wrap()
    });
    // `question-details`: first 16 pt line centred on the 28 pt header controls (`padding-block-start: 6px`).
    let details = crate::scroller::scroller(format!("q-details-{tab}"))
        .hidden(col().w_full().shrink().min_h(0.0).pt(6.0).gap(4.0), col().w_full().gap(4.0).child(question).children(prob));
    let details = match max {
        Some(m) => details.max_h(((m - 120.0) * 0.45).max(48.0)),
        None => details,
    };

    let header = composer_fold::header(s, p, &f, tab, details, minimized, live);

    let first_has_desc = list.first().is_some_and(|(_, _, desc)| !desc.is_empty());
    let options = (!minimized && n > 0).then(|| {
        let mut answers = col()
            .key(format!("q-options-{tab}"))
            .w_full()
            .gap(1.0)
            .role("listbox")
            .label(text_of.clone())
            .focusable(live)
            .no_focus_ring()
            .on_key(|s: &mut S, ev, tx| key(s, ev, tx));
        for (i, (value, label, desc)) in list.iter().enumerate() {
            let picked = picks.contains(value);
            let prev_picked = i > 0 && picks.contains(&list[i - 1].0);
            let next_picked = i + 1 < n && picks.contains(&list[i + 1].0);
            // While the header is hovered, the keyboard-highlighted answer steps back unless picked
            // (`question-answer-composer.css:403-412`, `opencode#68559`).
            let is_active = active == Some(i) && !(header_tint && !picked);
            let row_el = option_row(p, picked, is_active, prev_picked, next_picked, desc.is_empty())
                .key(format!("q-opt-{i}"))
                .role("option")
                .label(label.clone())
                .checked(picked)
                .no_focus_ring()
                .child(mark(p, multi, picked, reduced, Some(p.layer1)))
                .child(
                    col()
                        .key("main")
                        .grow(1.0)
                        .shrink()
                        .gap(2.0)
                        .child(text(label.clone()).key("label").dir(rune::Direction::Auto).font(LABEL).color(p.text).wrap_anywhere())
                        .children((!desc.is_empty()).then(|| text(desc.clone()).key("description").dir(rune::Direction::Auto).font(DESC).color(p.muted).wrap_anywhere())),
                )
                .children((i < 9).then(|| shortcut(p, i + 1, picked, reduced)));
            let row_el = if live {
                row_el
                    // The listbox (`q-options-{tab}`) is the single Tab stop in composer mode
                    // (`session-question-dock-classic.tsx:81`), so Tab jumps straight to `q-input`.
                    .focusable(false)
                    .on_hover_change(move |s: &mut S, inside: bool, _tx: &mut Tx| {
                        if inside && let Some(f) = asking(s) {
                            let (tab, _) = place(s, &f);
                            if !editing(s, &f, tab) {
                                let d = dock(s, &f);
                                d.active_option = Some(i);
                                d.keyboard = false;
                            }
                        }
                    })
                    .on_press_tx(move |s: &mut S, tx: &mut Tx| {
                        let Some(f) = asking(s) else { return };
                        s.dock().note_interacted(&f.id);
                        let (tab, _) = place(s, &f);
                        select(s, &f, tab, i);
                        let d = dock(s, &f);
                        d.focus = i;
                        d.active_option = Some(i);
                        d.keyboard = tx.focus_visible();
                        // Single-choice clicks answer and advance (`opencode#68047`).
                        if !f.multi(tab) {
                            next(s, &f, tx);
                        }
                    })
            } else {
                row_el.disabled(true).focusable(false)
            };
            answers = answers.child(row_el);
        }
        // Highlight reaches 6 pt from card edges while answers stay on the 16 pt line
        // (`question-answer-composer.css:93-105`). Omitting `w_full` lets the parent column stretch
        // across `ml(-10) mr(-6)` so both negative margins widen the highlight box symmetrically.
        crate::scroller::scroller(format!("q-scroll-{}-{tab}", f.id))
            .hidden(col().shrink().min_h(0.0).ml(-10.0).mr(-6.0).transition(fade()), answers)
    });

    // `question-body`: 16 pt start (`question-answer-composer.css:21`), 12 pt end from the base
    // dock (`packages/session-ui/src/components/question-prompt.css:23`).
    let body = col()
        .key("question")
        .w_full()
        .pt(if minimized { 12.0 } else { 10.0 })
        .pb(if minimized { 12.0 } else { 6.0 })
        .pl(16.0)
        .pr(12.0)
        .gap(if minimized { 0.0 } else if first_has_desc { 4.0 } else { 2.0 })
        .radius(crate::composer::RADIUS)
        .fill(p.bg_base)
        .transition(fade())
        .child(header)
        .children(options)
        .elevate(p.raised);
    let body = match max {
        Some(m) if !minimized => body.max_h((m - FOOTER_H).max(0.0)),
        Some(m) => body.max_h(m),
        None => body,
    };
    if minimized {
        return Some(vec![body]);
    }

    // Bottom composer card (`question-answer-composer.css:139-171`): raised shadow, no border,
    // 12 pt radius, `bg-layer-01` in dark / `bg-base` in light, 8 pt below the preset card.
    // A typed answer stays visible in the composer field, faint, after another answer is picked
    // (`session-question-dock-classic.tsx:195-200,689-700`, `opencode#67990`).
    let allow_custom = has_custom(field);
    let on = s.dock().custom_on(&k);
    let empty_edit = TextEdit::new("");
    let shown_edit = s.dock().typed.get(&k).unwrap_or(&empty_edit);
    let has_text = !shown_edit.text.trim().is_empty();
    let unchosen = !on && has_text;
    let custom_chosen = on && has_text;
    let mark_shown = shown_edit.focused || has_text;
    let (form_id, field_key) = (f.id.clone(), field.key.clone());
    let mut input = crate::style::field(shown_edit, COMPOSER_INPUT)
        .key("q-input")
        .spellcheck(s.composer_spellcheck())
        .label(answer_label())
        .dir(rune::Direction::Auto)
        .w_full()
        .color(if unchosen { p.faint } else { p.text })
        .placeholder(answer_label(), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection);
    if live {
        input = input
            .on_edit(move |s: &mut S| s.dock_mut().typed_mut(&form_id, &field_key))
            .on_focus_change(|s: &mut S, focused: bool, _tx: &mut Tx| {
                if focused {
                    s.composer_edit_mut().focused = false;
                    if let Some(f) = asking(s) {
                        let (tab, _) = place(s, &f);
                        activate_kept_draft(s, &f, tab);
                    }
                }
            })
            .on_input_change(|s: &mut S, _| {
                let Some(f) = asking(s) else { return };
                let (tab, _) = place(s, &f);
                let k = f.key(tab);
                let empty = s.dock().typed.get(&k).is_none_or(|t| t.text.is_empty());
                let d = dock(s, &f);
                if empty {
                    d.custom.remove(&k);
                } else {
                    d.custom.insert(k.clone());
                    d.active_option = None;
                    if !f.multi(tab) {
                        d.picks.remove(&k);
                    }
                }
            })
            .on_input_key(|s: &mut S, ev, tx| typed_key(s, ev, tx));
    } else {
        input = input.disabled(true).focusable(false);
    }
    let input = crate::scroller::scroller(format!("q-input-scroll-{tab}"))
        .build::<S>(p, col().grow(1.0).min_w(0.0).max_h(FIELD_MAX_H), input);
    // Custom answer mark button (`question-custom-mark`, `session-question-dock-classic.tsx:1096-1120`,
    // `question-answer-composer.css:216-262`, `opencode#67990`): persistently mounted when `n > 0`
    // so the 4 pt flex gap + 4 pt field pad align resting text at 16 pt and slide smoothly over 180 ms.
    let mark_ease = if reduced { crate::style::INSTANT } else { Anim::new(Curve::tween(0.18, Easing::cubic(0.2, 0.0, 0.0, 1.0))) };
    let custom_mark = (n > 0).then(|| {
        let can_toggle = live && mark_shown && has_text;
        let btn = row()
            .key("question-custom-mark")
            .role(if multi { "checkbox" } else { "radio" })
            .checked(custom_chosen)
            .label_static(answer_label())
            .ml(if mark_shown { 8.0 } else { 0.0 })
            .size(if mark_shown { 16.0 } else { 0.0 }, 28.0)
            .opacity(if mark_shown { 1.0 } else { 0.0 })
            .center()
            .self_start()
            .frame_motion(mark_ease)
            .opacity_motion(mark_ease)
            .focus_default(p)
            .preserve_focus_on_press(true)
            .child(mark(p, multi, custom_chosen, reduced, Some(p.layer1)));
        let btn = if mark_shown { btn } else { btn.clip_soft(0.0) };
        if can_toggle {
            btn.on_key(|s: &mut S, ev, tx| {
                if enter(ev, SubmitKey::Enter) != Some(Enter::Submit) {
                    return false;
                }
                let Some(f) = asking(s) else { return false };
                if super::busy(s, &f) || !s.dock().allow_submit_key(&f.id, s.clock()) {
                    return true;
                }
                if !tx.key_repeat() {
                    dock(s, &f).keyboard = true;
                    next(s, &f, tx);
                }
                true
            })
            .on_press_tx(move |s: &mut S, _tx: &mut Tx| {
                let Some(f) = asking(s) else { return };
                s.dock().note_interacted(&f.id);
                let (tab, _) = place(s, &f);
                let k = f.key(tab);
                let has_text = s.dock().typed.get(&k).is_some_and(|t| !t.text.trim().is_empty());
                if !has_text {
                    return;
                }
                let multi = f.multi(tab);
                let d = dock(s, &f);
                if multi && d.custom_on(&k) {
                    d.custom.remove(&k);
                } else {
                    d.custom.insert(k.clone());
                    d.active_option = None;
                    if !multi {
                        d.picks.remove(&k);
                    }
                }
            })
        } else {
            btn.disabled(true).focusable(false)
        }
    });
    let input_pl = if n == 0 { 8.0 } else if mark_shown { 6.0 } else { 4.0 };
    let input_wrap = row().key("q-field").grow(1.0).shrink().min_w(0.0).min_h(28.0).pl(input_pl).py(4.0).frame_motion(mark_ease).child(input);

    let last = f.last(tab);
    // The New question UI sends with Enter, as the chat composer does (`opencode#68047`).
    let submit = super::submit_keys(SubmitKey::Enter);
    let advance_label = if last { opencode_i18n::t!("ui.promptInput.send") } else { opencode_i18n::t!("ui.common.next") };
    let advance_btn = composer_advance_button::<S>(p, last, advance_label, submit, live);

    // Hide the custom answer field & card chrome when this question only accepts preset options
    // (`allowCustom`, `question-answer-composer.css:70-75`, `opencode#67999`).
    let mut footer = if allow_custom {
        row()
            .key("question-footer")
            .w_full()
            .mt(8.0)
            .padding(8.0)
            .gap(4.0)
            .items_end()
            .radius(crate::composer::RADIUS)
            .fill(if p.dark { p.layer1 } else { p.bg_base })
            .elevate(p.raised)
            .transition(fade())
            .children(custom_mark)
            .child(input_wrap)
            .child(row().key("q-actions").child(advance_btn))
    } else {
        row()
            .key("question-footer")
            .w_full()
            .mt(8.0)
            .justify_end()
            .transition(fade())
            .child(row().key("q-actions").child(advance_btn))
    };
    if live && allow_custom {
        // Clicking empty space on the composer card (padding, gutter) focuses `q-input` at the
        // end and selects any kept draft (`session-question-dock-classic.tsx:700`).
        footer = footer
            .preserve_focus_on_press(true)
            .press_on_down()
            .on_press_tx(|s: &mut S, tx: &mut Tx| {
                let Some(f) = asking(s) else { return };
                s.dock().note_interacted(&f.id);
                let (tab, _) = place(s, &f);
                s.composer_edit_mut().focused = false;
                activate_kept_draft(s, &f, tab);
                let e = s.dock_mut().typed_mut(&f.id, &f.fields[tab].key);
                if !e.focused {
                    let end = e.text.len();
                    e.set_selection(end, end);
                    e.focused = true;
                }
                tx.focus("q-input", false);
            });
    }

    Some(vec![body, footer])
}

/// Option row styling in composer mode (`question-answer-composer.css:50-137`): borderless,
/// flat highlight on `layer-01` / `layer-02`, and adjacent picked rows round outer corners only.
fn option_row(p: &Pal, picked: bool, active: bool, prev_picked: bool, next_picked: bool, single_line: bool) -> El {
    let top_r = if picked && prev_picked { 0.0 } else { 6.0 };
    let bot_r = if picked && next_picked { 0.0 } else { 6.0 };
    let bg = match (picked, active) {
        (true, true) => flat(p.hover, p.layer2),
        (true, false) => p.layer2,
        (false, true) => p.layer1,
        (false, false) => Color::TRANSPARENT,
    };
    let r = row()
        .w_full()
        .min_h(34.0)
        .px(10.0)
        .py(if single_line { 6.0 } else { 7.0 })
        .gap(10.0)
        .corners([top_r, top_r, bot_r, bot_r])
        .fill(bg)
        .motion(Spring::NONE);
    if single_line { r.center_y() } else { r.items_start() }
}

/// Labelled Next / Send button in the composer footer (`session-question-dock-classic.tsx:1031-1047`,
/// `opencode#68047`): `Submit` variant on the last question, `Neutral` before it, normal 28 pt height.
fn composer_advance_button<S: DockHost>(p: &Pal, last: bool, label: &'static str, submit_keys: Vec<String>, live: bool) -> El {
    let variant = if last { Variant::Submit } else { Variant::Neutral };
    let b = button(p, "q-next", label, variant, None, live);
    if !live {
        return b;
    }
    b.help(label).help_keys(submit_keys).help_above().on_press_tx(|s: &mut S, tx: &mut Tx| {
        if let Some(f) = asking(s) {
            next(s, &f, tx);
        }
    })
}

/// Keys while the composer-integrated question dock shows (`listKeys` + `nav`,
/// `session-question-dock-classic.tsx:346-465`).
pub fn key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(f) = asking(s) else { return false };
    let (tab, _) = place(s, &f);
    let editing_here = editing(s, &f, tab) || tx.focused() == Some("q-input");
    if !editing_here && !focus_in_dock(tx.focused()) {
        return false;
    }
    if super::busy(s, &f) {
        return ev.key == Key::Escape || back(ev) || advance(ev);
    }
    if ev.key == Key::Escape {
        if editing_here {
            leave_composer_field(s, &f, tab, tx);
        } else {
            dock(s, &f).keyboard = true;
            dismiss(s, &f, tx);
        }
        return true;
    }
    if back(ev) {
        s.dock().note_interacted(&f.id);
        dock(s, &f).keyboard = true;
        if tab > 0 {
            jump(s, &f, tab - 1, tx);
        }
        return true;
    }
    if advance(ev) {
        if !s.dock().allow_submit_key(&f.id, s.clock()) {
            return true;
        }
        dock(s, &f).keyboard = true;
        enter_answer(s, &f, tab, tx);
        return true;
    }
    if s.dock().is_minimized(&f.id) || editing_here || ev.mods.alt || ev.mods.ctrl || ev.mods.cmd || matches!(ev.key, Key::Command(_)) {
        return false;
    }
    let field = &f.fields[tab];
    let n = rows(field).len();
    let allow_custom = has_custom(field);
    if n == 0 && allow_custom && ev.key == Key::Down && !ev.mods.shift {
        s.dock().note_interacted(&f.id);
        jump_to_field(s, &f, tab, tx);
        return true;
    }
    if !focus_in_options(tx.focused()) {
        return false;
    }
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let forward_jump = if rtl { ev.key == Key::Left } else { ev.key == Key::Right };
    if allow_custom
        && !ev.mods.shift
        && (forward_jump
            || (ev.key == Key::Tab
                && (tx.focused().is_none() || n == 0 || !s.dock().typed.get(&f.key(tab)).is_some_and(|t| !t.text.trim().is_empty()))))
    {
        s.dock().note_interacted(&f.id);
        jump_to_field(s, &f, tab, tx);
        return true;
    }
    let active = active_option(s, &f, tab, n, false);
    if n > 0 {
        match &ev.key {
            Key::Down => {
                s.dock().note_interacted(&f.id);
                match active {
                    None => highlight_option(s, &f, tab, 0, tx),
                    Some(i) if i + 1 >= n && allow_custom => jump_to_field(s, &f, tab, tx),
                    Some(i) if i + 1 >= n => highlight_option(s, &f, tab, 0, tx),
                    Some(i) => highlight_option(s, &f, tab, i + 1, tx),
                }
                return true;
            }
            Key::Up => {
                s.dock().note_interacted(&f.id);
                let to = match active {
                    None | Some(0) => n - 1,
                    Some(i) => i - 1,
                };
                highlight_option(s, &f, tab, to, tx);
                return true;
            }
            Key::Home => {
                s.dock().note_interacted(&f.id);
                highlight_option(s, &f, tab, 0, tx);
                return true;
            }
            Key::End => {
                s.dock().note_interacted(&f.id);
                highlight_option(s, &f, tab, n - 1, tx);
                return true;
            }
            _ => {}
        }
    }
    let enter_kind = enter(ev, SubmitKey::Enter);
    if enter_kind == Some(Enter::Submit) {
        if !s.dock().allow_submit_key(&f.id, s.clock()) {
            return true;
        }
        if !tx.key_repeat() {
            dock(s, &f).keyboard = true;
            enter_answer(s, &f, tab, tx);
        }
        return true;
    }
    // Typing starts the custom answer, as typing anywhere starts the chat draft. Numbers and Space still pick
    // (`packages/app/src/session/requests/session-question-dock-classic.tsx:524-530`, `opencode#67989`).
    if let Key::Text(t) = &ev.key
        && allow_custom
        && t.chars().count() == 1
        && !t.chars().any(char::is_control)
        && t != " "
        && !(n > 0 && matches!(t.as_str(), "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
    {
        let k = f.key(tab);
        let multi = f.multi(tab);
        let d = dock(s, &f);
        (d.active_option, d.keyboard) = (None, true);
        d.custom.insert(k.clone());
        if !multi {
            d.picks.remove(&k);
        }
        enter_field(s, &f, tab);
        let edit = s.dock_mut().typed_mut(&f.id, &f.fields[tab].key);
        let end = edit.text.len();
        edit.set_selection(end, end);
        edit.key(ev, None);
        edit.mark_edited();
        tx.focus("q-input", false);
        return true;
    }
    let digit = match &ev.key {
        Key::Text(t) if t.chars().count() == 1 => t.chars().next().and_then(|c| c.to_digit(10)).filter(|d| *d >= 1).map(|d| d as usize - 1),
        _ => None,
    };
    if digit == Some(n) && allow_custom {
        if !tx.key_repeat() {
            s.dock().note_interacted(&f.id);
            jump_to_field(s, &f, tab, tx);
        }
        return true;
    }
    let is_digit = digit.is_some();
    let pick_idx = if matches!(&ev.key, Key::Text(t) if t == " ") || enter_kind == Some(Enter::Select) {
        active
    } else {
        digit
    };
    let Some(i) = pick_idx.filter(|&i| i < n) else { return false };
    if !tx.key_repeat() {
        if is_digit && !f.multi(tab) && !s.dock().allow_submit_key(&f.id, s.clock()) {
            return true;
        }
        s.dock().note_interacted(&f.id);
        select(s, &f, tab, i);
        let d = dock(s, &f);
        (d.focus, d.active_option, d.keyboard) = (i, Some(i), true);
        // A number key answers a single-choice question and advances (`opencode#68047`).
        if is_digit && !f.multi(tab) {
            next(s, &f, tx);
        } else {
            reveal_option(&f.id, tab, i, tx);
        }
    }
    true
}

/// Re-selects any kept draft when `q-input` regains focus (`session-question-dock-classic.tsx:700`).
fn activate_kept_draft<S: DockHost>(s: &mut S, f: &Form, tab: usize) {
    let k = f.key(tab);
    let has_text = s.dock().typed.get(&k).is_some_and(|t| !t.text.trim().is_empty());
    let multi = f.multi(tab);
    let d = dock(s, f);
    d.active_option = None;
    if has_text {
        d.custom.insert(k.clone());
        if !multi {
            d.picks.remove(&k);
        }
    }
}

fn highlight_option<S: DockHost>(s: &mut S, f: &Form, tab: usize, i: usize, tx: &mut Tx) {
    tx.instant();
    let d = dock(s, f);
    (d.focus, d.active_option, d.keyboard) = (i, Some(i), true);
    reveal_option(&f.id, tab, i, tx);
}

fn jump_to_field<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    activate_kept_draft(s, f, tab);
    dock(s, f).keyboard = true;
    enter_field(s, f, tab);
    let edit = s.dock_mut().typed_mut(&f.id, &f.fields[tab].key);
    let end = edit.text.len();
    edit.set_selection(end, end);
    tx.focus("q-input", false);
}

/// Leaves `q-input` on `Escape`, returning focus to the options listbox (or `q-dismiss` when there
/// are no preset options) while preserving any typed draft so a second `Escape` dismisses the
/// question (`packages/app/src/session/requests/session-question-dock-classic.tsx:891-900`).
fn leave_composer_field<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    blur_typing(s, f, tab);
    let n = rows(&f.fields[tab]).len();
    if n == 0 {
        dock(s, f).keyboard = true;
        tx.focus("q-dismiss", true);
    } else {
        let rest = resting_option(s, f, tab).min(n - 1);
        let d = dock(s, f);
        (d.focus, d.active_option, d.keyboard) = (rest, Some(rest), true);
        reveal_option(&f.id, tab, rest, tx);
    }
}

fn enter_answer<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    let k = f.key(tab);
    let has_typed = s.dock().custom_on(&k) && s.dock().typed.get(&k).is_some_and(|t| !t.text.trim().is_empty());
    let editing_here = editing(s, f, tab) || tx.focused() == Some("q-input");
    let in_list = tx.focused().is_some_and(|key| key.starts_with("q-options-") || key.starts_with("q-opt-"))
        || (tx.focused().is_none() && !has_typed);
    let n = rows(&f.fields[tab]).len();
    if in_list && let Some(i) = active_option(s, f, tab, n, editing_here) && !f.multi(tab) {
        select(s, f, tab, i);
    }
    next(s, f, tx);
}

/// Where a question lands on arrival or after switching tabs in composer mode (`land()`,
/// `session-question-dock-classic.tsx:337-343,392`): in the composer field when there are no
/// preset options or a typed answer is already active, else on the options listbox.
pub(super) fn land<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    let n = rows(&f.fields[tab]).len();
    let k = f.key(tab);
    let has_typed = s.dock().custom_on(&k) && s.dock().typed.get(&k).is_some_and(|t| !t.text.is_empty());
    if has_custom(&f.fields[tab]) && (n == 0 || has_typed) {
        dock(s, f).active_option = None;
        enter_field(s, f, tab);
        tx.focus_when_shown("q-input", false);
    } else if n > 0 {
        let rest = resting_option(s, f, tab).min(n - 1);
        let d = dock(s, f);
        d.focus = rest;
        d.active_option = Some(rest);
        reveal_option(&f.id, tab, rest, tx);
    }
}

/// Keys in the composer custom-answer field (`session-question-dock-classic.tsx:880-942`):
/// Esc exits editing back to options (or Dismiss when `n == 0`), Back/Advance work as anywhere,
/// Up on the first line returns to the last preset answer, the submit key advances, and everything
/// else edits text.
fn typed_key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(f) = asking(s) else { return false };
    let (tab, _) = place(s, &f);
    if super::busy(s, &f) {
        return ev.key == Key::Escape || back(ev) || advance(ev);
    }
    if ev.key == Key::Escape {
        leave_composer_field(s, &f, tab, tx);
        return true;
    }
    if back(ev) {
        s.dock().note_interacted(&f.id);
        dock(s, &f).keyboard = true;
        if tab > 0 {
            jump(s, &f, tab - 1, tx);
        }
        return true;
    }
    if advance(ev) {
        if !s.dock().allow_submit_key(&f.id, s.clock()) {
            return true;
        }
        dock(s, &f).keyboard = true;
        next(s, &f, tx);
        return true;
    }
    if ev.mods.cmd || ev.mods.ctrl {
        return s.dock_shortcut(ev, tx);
    }
    let n = rows(&f.fields[tab]).len();
    if ev.key == Key::Up && !ev.mods.shift && !ev.mods.alt && n > 0 {
        let k = f.key(tab);
        let at_top = s.dock().typed.get(&k).is_none_or(|t| !t.is_composing() && t.anchor == t.focus && t.text[..t.focus].rfind('\n').is_none());
        if at_top {
            s.dock().note_interacted(&f.id);
            stop_typing(s, &f, tab);
            let d = dock(s, &f);
            (d.focus, d.active_option, d.keyboard) = (n - 1, Some(n - 1), true);
            reveal_option(&f.id, tab, n - 1, tx);
            return true;
        }
    }
    match enter(ev, SubmitKey::Enter) {
        Some(Enter::Submit) => {
            if !s.dock().allow_submit_key(&f.id, s.clock()) {
                return true;
            }
            if !tx.key_repeat() {
                dock(s, &f).keyboard = true;
                next(s, &f, tx);
            }
            return true;
        }
        Some(Enter::Select) if !ev.mods.shift => {
            insert_typed_newline(s, &f, tab);
            return true;
        }
        _ => {}
    }
    false
}

/// Keeps the highlighted preset row visible inside the options scroller and moves keyboard focus
/// onto the listbox (`session-question-dock-classic.tsx:274-284`).
fn reveal_option(form_id: &str, tab: usize, i: usize, tx: &mut Tx) {
    tx.focus(format!("q-options-{tab}"), false);
    tx.scroll_into_view_in(format!("q-scroll-{form_id}-{tab}"), format!("q-opt-{i}"));
}

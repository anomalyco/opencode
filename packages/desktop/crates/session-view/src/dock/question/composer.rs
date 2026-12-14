//! Composer-integrated question dock (`session-question-dock-classic.tsx` with `composer=true`,
//! `question-answer-composer.css`, `opencode#66825`): preset answers in a raised card above,
//! and a composer-styled custom answer field with the single Next/Send button 8 pt below.

use rune::{
    Anim, Color, Curve, Easing, El, Key, KeyEvent, Spring, TextEdit, TextStyle, Tx, col, row, text,
};

use super::classic::{
    CustomInputSpec, OptionContent, QUESTION, attach_option_content, build_custom_input,
    details_scroll, dock_fade, mark, max_dock_h, options_scroll, press_option, prompt_text,
    set_modality, wrap_body_card,
};
use super::composer_fold;
use super::*;
use crate::dock::{Variant, button, flat};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::style::readable;

/// Composer custom-answer input (`question-answer-composer.css:164`).
const COMPOSER_INPUT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
const FOOTER_H: f32 = 52.0;

fn answer_label() -> &'static str {
    opencode_i18n::t!("ui.question.custom.placeholder")
}

fn active_option<S: DockHost>(
    s: &S,
    f: &Form,
    tab: usize,
    n: usize,
    editing_here: bool,
) -> Option<usize> {
    if n == 0 || editing_here {
        return None;
    }
    match s.dock().state.for_form(&f.id) {
        Some(a) => a.active_option.filter(|&i| i < n),
        None => Some(resting_option(s, f, tab).min(n - 1)),
    }
}

pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let f = asking(s)?;
    let (tab, _) = place(s, &f);
    let (field, multi, k) = (&f.fields[tab], f.multi(tab), f.key(tab));
    let editing_here = editing(s, &f, tab);
    let list = rows(field);
    let n = list.len();
    let picks = s.dock().picks.get(&k).cloned().unwrap_or_default();
    let (minimized, reduced, max, live) = (
        s.dock().is_minimized(&f.id),
        s.reduced_motion(),
        max_dock_h(s),
        !busy(s, &f),
    );
    let active = active_option(s, &f, tab, n, editing_here);
    let header_tint = composer_fold::header_tint(s, &f.id, live);

    let text_of = field_prompt(field);
    // Open prompts with Markdown render formatted; folded clamps to 2 lines (`session-question-dock-classic.tsx:1060`, `opencode#68559`).
    let has_md = !minimized
        && (text_of.contains('\n')
            || text_of.contains('`')
            || text_of.contains("**")
            || text_of.contains("- "));
    let question = if has_md {
        readable(
            p,
            col()
                .key("q-text")
                .w_full()
                .child(crate::timeline::parts::markdown_view::<S>(
                    p, text_of, 1.0, false,
                )),
        )
    } else {
        prompt_text(p, text_of, minimized.then_some(2))
    };
    let checked = (!minimized)
        .then(|| s.dock().state.for_form(&f.id).and_then(|a| a.checked))
        .flatten();
    let prob = (checked == Some(tab))
        .then(|| problem(s, &f, tab))
        .flatten()
        .map(|err| problem_alert(p, err));
    let details = details_scroll(
        tab,
        max,
        col().w_full().shrink().min_h(0.0).pt(6.0).gap(4.0),
        col().w_full().gap(4.0).child(question).children(prob),
    );
    let header = composer_fold::header(s, p, &f, tab, details, minimized, live);

    let first_has_desc = list.first().is_some_and(|(_, _, desc)| !desc.is_empty());
    let options = (!minimized && n > 0).then(|| {
        let mut answers = col()
            .key(format!("q-options-{tab}"))
            .w_full()
            .gap(1.0)
            .role("listbox")
            .label(text_of.to_owned())
            .focusable(live)
            .no_focus_ring()
            .on_key(|s: &mut S, ev, tx| key(s, ev, tx));
        for (i, (value, label, desc)) in list.iter().enumerate() {
            let picked = picks.contains(value);
            let prev_picked = i > 0 && picks.contains(&list[i - 1].0);
            let next_picked = i + 1 < n && picks.contains(&list[i + 1].0);
            // Hovered header steps back unpicked active highlight (`question-answer-composer.css:403-412`, `opencode#68559`).
            let is_active = active == Some(i) && !(header_tint && !picked);
            let base = option_row(
                p,
                picked,
                is_active,
                prev_picked,
                next_picked,
                desc.is_empty(),
            );
            let row_el = attach_option_content(
                base,
                p,
                OptionContent {
                    role: "option",
                    multi,
                    idx: i,
                    label,
                    desc,
                    picked,
                    instant: reduced,
                    unpicked: Some(p.layer1),
                    gap: 2.0,
                },
            );
            let row_el = if live {
                // Listbox `q-options-{tab}` is the single Tab stop (`session-question-dock-classic.tsx:81`); single-choice clicks advance (`opencode#68047`).
                row_el
                    .focusable(false)
                    .on_hover_change(move |s: &mut S, inside: bool, _tx: &mut Tx| {
                        if inside
                            && let Some(f) = asking(s)
                            && !editing(s, &f, place(s, &f).0)
                        {
                            step(
                                &mut dock(s, &f).state,
                                Event::Highlight {
                                    option: i,
                                    modality: InputModality::Pointer,
                                },
                            );
                        }
                    })
                    .on_press(move |s: &mut S, tx: &mut Tx| press_option(s, i, true, tx))
            } else {
                row_el.disabled(true).focusable(false)
            };
            answers = answers.child(row_el);
        }
        // Negative inline margins reach 6 pt from card edges (`question-answer-composer.css:93-105`).
        options_scroll(
            s,
            &f.id,
            tab,
            col().shrink().min_h(0.0).ml(-10.0).mr(-6.0),
            answers,
        )
    });

    let allow_custom = has_custom(field);
    let footer_h = if !minimized && allow_custom {
        rune::memo::layout_with("question-footer", |r| (r[3].round() + 8.0).max(FOOTER_H))
            .unwrap_or(FOOTER_H)
    } else {
        FOOTER_H
    };
    // `question-body` (`question-answer-composer.css:21`, `packages/session-ui/src/components/question-prompt.css:23`).
    let body = wrap_body_card(
        s,
        p,
        header,
        options,
        None,
        [
            if minimized { 12.0 } else { 10.0 },
            12.0,
            if minimized { 12.0 } else { 6.0 },
            16.0,
        ],
        if minimized {
            0.0
        } else if first_has_desc {
            4.0
        } else {
            2.0
        },
        max.map(|m| {
            if minimized {
                m
            } else {
                (m - footer_h).max(0.0)
            }
        }),
    );
    if minimized {
        return Some(vec![body]);
    }

    // Bottom composer card & kept faint draft + custom mark (`question-answer-composer.css:70-75,139-171,216-262`,
    // `session-question-dock-classic.tsx:195-200,689-700,1031-1047,1096-1120`, `opencode#67990`, `opencode#67999`, `opencode#68047`).
    let on = s.dock().custom_on(&k);
    let empty_edit = TextEdit::new("");
    let shown_edit = s.dock().typed.get(&k).unwrap_or(&empty_edit);
    let has_text = !shown_edit.text.trim().is_empty();
    let (unchosen, custom_chosen, mark_shown) = (
        !on && has_text,
        on && has_text,
        shown_edit.focused || has_text,
    );
    let input = build_custom_input::<S>(
        s,
        p,
        &f,
        tab,
        live,
        CustomInputSpec {
            font: COMPOSER_INPUT,
            label: answer_label(),
            ink: if unchosen { p.faint } else { p.text },
            placeholder_ink: p.faint,
            on_focus: activate_kept_draft::<S>,
            on_change: |s, f, tab| {
                let (k, empty, multi) =
                    (f.key(tab), !has_typed_text(s, f, tab, false), f.multi(tab));
                let d = dock(s, f);
                if empty {
                    d.custom.remove(&k);
                } else {
                    mark_custom_active(d, &k, multi);
                }
            },
            on_key: typed_key::<S>,
        },
    );
    let custom_mark = (n > 0).then(|| {
        let btn = custom_mark_face(p, multi, custom_chosen, mark_shown, reduced);
        if live && mark_shown && has_text {
            btn.on_key(|s: &mut S, ev, tx| {
                if enter(ev, SubmitKey::Enter) != Some(Enter::Submit) {
                    return false;
                }
                if let Some(f) = asking(s) {
                    if !busy(s, &f) {
                        try_submit_key(s, &f, tx, next);
                    }
                    return true;
                }
                false
            })
            .on_press(|s: &mut S, _tx: &mut Tx| {
                let Some(f) = asking(s) else { return };
                s.dock().note_interacted(&f.id);
                let (tab, _) = place(s, &f);
                if !has_typed_text(s, &f, tab, true) {
                    return;
                }
                let (k, multi) = (f.key(tab), f.multi(tab));
                let d = dock(s, &f);
                if multi && d.custom_on(&k) {
                    d.custom.remove(&k);
                } else {
                    mark_custom_active(d, &k, multi);
                }
            })
        } else {
            btn.disabled(true).focusable(false)
        }
    });
    let input_wrap = input_wrap_el(input, n, mark_shown, reduced);

    let last = f.last(tab);
    let advance_btn = advance_button_face(p, last, live);
    let advance_btn = if live {
        advance_btn.on_press(|s: &mut S, tx: &mut Tx| {
            if let Some(f) = asking(s) {
                next(s, &f, tx)
            }
        })
    } else {
        advance_btn
    };

    let mut footer = composer_footer_frame(
        p,
        dock_fade(s),
        allow_custom,
        custom_mark,
        input_wrap,
        advance_btn,
    );
    if live && allow_custom {
        footer = footer
            .preserve_focus_on_press(true)
            .press_on_down()
            .on_press(|s: &mut S, tx: &mut Tx| {
                let Some(f) = asking(s) else { return };
                s.dock().note_interacted(&f.id);
                let (tab, _) = place(s, &f);
                s.composer_edit_mut().focused = false;
                activate_kept_draft(s, &f, tab);
                if !editing(s, &f, tab) {
                    focus_field_end(s, &f, tab);
                }
                tx.focus("q-input", false);
            });
    }
    Some(vec![body, footer])
}

#[inline(never)]
fn problem_alert(p: &Pal, err: Problem) -> El {
    let msg = match err {
        Problem::Required => opencode_i18n::t!("session.question.problem.required").to_owned(),
        Problem::Min(n) => opencode_i18n::plural!("session.question.problem.min", n),
        Problem::Max(n) => opencode_i18n::plural!("session.question.problem.max", n),
    };
    text(msg)
        .key("q-problem")
        .role("alert")
        .font(QUESTION)
        .color(p.danger)
        .wrap()
}

fn mark_ease(reduced: bool) -> Anim {
    if reduced {
        crate::style::INSTANT
    } else {
        Anim::new(Curve::tween(0.18, Easing::cubic(0.2, 0.0, 0.0, 1.0)))
    }
}

#[inline(never)]
fn custom_mark_face(
    p: &Pal,
    multi: bool,
    custom_chosen: bool,
    mark_shown: bool,
    reduced: bool,
) -> El {
    let ease = mark_ease(reduced);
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
        .frame_motion(ease)
        .opacity_motion(ease)
        .focus_default(p)
        .preserve_focus_on_press(true)
        .child(mark(p, multi, custom_chosen, reduced, Some(p.layer1)));
    if mark_shown { btn } else { btn.clip_soft(0.0) }
}

#[inline(never)]
fn input_wrap_el(input: El, n: usize, mark_shown: bool, reduced: bool) -> El {
    let input_pl = if n == 0 {
        8.0
    } else if mark_shown {
        6.0
    } else {
        4.0
    };
    col()
        .key("q-field")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(28.0)
        .pl(input_pl)
        .py(4.0)
        .frame_motion(mark_ease(reduced))
        .child(input)
}

#[inline(never)]
fn advance_button_face(p: &Pal, last: bool, live: bool) -> El {
    let advance_label = if last {
        opencode_i18n::t!("ui.promptInput.send")
    } else {
        opencode_i18n::t!("ui.common.next")
    };
    let b = button(
        p,
        "q-next",
        advance_label,
        if last {
            Variant::Submit
        } else {
            Variant::Neutral
        },
        None,
        live,
    );
    if live {
        b.help(advance_label)
            .help_keys(submit_keys(SubmitKey::Enter))
            .help_above()
    } else {
        b
    }
}

#[inline(never)]
fn composer_footer_frame(
    p: &Pal,
    fade: rune::Transition,
    allow_custom: bool,
    custom_mark: Option<El>,
    input_wrap: El,
    advance_btn: El,
) -> El {
    let actions_el = row().key("q-actions").child(advance_btn);
    let base_footer = row()
        .key("question-footer")
        .w_full()
        .mt(8.0)
        .transition(fade);
    if allow_custom {
        base_footer
            .padding(8.0)
            .gap(4.0)
            .items_end()
            .radius(crate::composer::RADIUS)
            .fill(if p.dark { p.layer1 } else { p.bg_base })
            .elevate(p.raised)
            .children(custom_mark)
            .child(input_wrap)
            .child(actions_el)
    } else {
        base_footer.justify_end().child(actions_el)
    }
}

#[inline(never)]
fn option_nav_target(
    key: &Key,
    active: Option<usize>,
    n: usize,
    allow_custom: bool,
) -> Option<Option<usize>> {
    match key {
        Key::Down => match active {
            None => Some(Some(0)),
            Some(i) if i + 1 >= n && allow_custom => Some(None),
            Some(i) if i + 1 >= n => Some(Some(0)),
            Some(i) => Some(Some(i + 1)),
        },
        Key::Up => Some(Some(active.filter(|&i| i > 0).map_or(n - 1, |i| i - 1))),
        Key::Home => Some(Some(0)),
        Key::End => Some(Some(n - 1)),
        _ => None,
    }
}

/// Composer option row (`question-answer-composer.css:50-137`).
#[inline(never)]
fn option_row(
    p: &Pal,
    picked: bool,
    active: bool,
    prev_picked: bool,
    next_picked: bool,
    single_line: bool,
) -> El {
    let (top_r, bot_r) = (
        if picked && prev_picked { 0.0 } else { 6.0 },
        if picked && next_picked { 0.0 } else { 6.0 },
    );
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
    if single_line {
        r.center_y()
    } else {
        r.items_start()
    }
}

/// Composer question dock keys (`listKeys` + `nav`, `packages/app/src/session/requests/session-question-dock-classic.tsx:346-465,524-530`, `opencode#67989`, `opencode#68047`).
pub fn key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(f) = asking(s) else { return false };
    let (tab, _) = place(s, &f);
    let editing_here = editing(s, &f, tab) || tx.focused() == Some("q-input");
    if !editing_here && !focus_in_dock(tx.focused()) {
        return false;
    }
    if busy(s, &f) {
        return is_busy_key(ev);
    }
    if ev.key == Key::Escape {
        if editing_here {
            leave_composer_field(s, &f, tab, tx);
        } else {
            step(
                &mut dock(s, &f).state,
                Event::Modality(InputModality::Keyboard),
            );
            dismiss(s, &f, tx);
        }
        return true;
    }
    if step_back_or_advance(s, &f, tab, ev, true, enter_answer::<S>, tx) {
        return true;
    }
    if s.dock().is_minimized(&f.id)
        || editing_here
        || ev.mods.alt
        || ev.mods.ctrl
        || ev.mods.cmd
        || matches!(ev.key, Key::Command(_))
    {
        return false;
    }
    let field = &f.fields[tab];
    let (n, allow_custom) = (rows(field).len(), has_custom(field));
    if n == 0 && allow_custom && ev.key == Key::Down && !ev.mods.shift {
        s.dock().note_interacted(&f.id);
        jump_to_field(s, &f, tab, tx);
        return true;
    }
    if !focus_in_options(tx.focused()) {
        return false;
    }
    let forward_jump = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        ev.key == Key::Left
    } else {
        ev.key == Key::Right
    };
    if allow_custom
        && !ev.mods.shift
        && (forward_jump
            || (ev.key == Key::Tab
                && (tx.focused().is_none() || n == 0 || !has_typed_text(s, &f, tab, true))))
    {
        s.dock().note_interacted(&f.id);
        jump_to_field(s, &f, tab, tx);
        return true;
    }
    let active = active_option(s, &f, tab, n, false);
    if n > 0
        && let Some(target) = option_nav_target(&ev.key, active, n, allow_custom)
    {
        s.dock().note_interacted(&f.id);
        match target {
            Some(to) => highlight_option(s, &f, tab, to, true, tx),
            None => jump_to_field(s, &f, tab, tx),
        }
        return true;
    }
    let enter_kind = enter(ev, SubmitKey::Enter);
    if enter_kind == Some(Enter::Submit) {
        try_submit_key(s, &f, tx, |s, f, tx| enter_answer(s, f, tab, tx));
        return true;
    }
    if let Key::Text(t) = &ev.key
        && allow_custom
        && t.chars().count() == 1
        && !t.chars().any(char::is_control)
        && t != " "
        && !(n > 0
            && matches!(
                t.as_str(),
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
            ))
    {
        let (k, multi) = (f.key(tab), f.multi(tab));
        let d = dock(s, &f);
        step(&mut d.state, Event::Modality(InputModality::Keyboard));
        mark_custom_active(d, &k, multi);
        let edit = focus_field_end(s, &f, tab);
        edit.key(ev, None);
        edit.mark_edited();
        tx.focus("q-input", false);
        return true;
    }
    let digit = digit_option(ev);
    if digit == Some(n) && allow_custom {
        if !tx.key_repeat() {
            s.dock().note_interacted(&f.id);
            jump_to_field(s, &f, tab, tx);
        }
        return true;
    }
    let is_digit = digit.is_some();
    let pick_idx =
        if matches!(&ev.key, Key::Text(t) if t == " ") || enter_kind == Some(Enter::Select) {
            active
        } else {
            digit
        };
    let Some(i) = pick_idx.filter(|&i| i < n) else {
        return false;
    };
    if !tx.key_repeat() {
        if is_digit && !f.multi(tab) && !s.dock().allow_submit_key(&f.id, s.clock()) {
            return true;
        }
        s.dock().note_interacted(&f.id);
        select(s, &f, tab, i);
        let d = dock(s, &f);
        d.focus = i;
        step(
            &mut d.state,
            Event::Highlight {
                option: i,
                modality: InputModality::Keyboard,
            },
        );
        if is_digit && !f.multi(tab) {
            next(s, &f, tx)
        } else {
            reveal_option(&f.id, tab, i, tx)
        }
    }
    true
}

fn focus_field_end<'a, S: DockHost>(s: &'a mut S, f: &Form, tab: usize) -> &'a mut TextEdit {
    enter_field(s, f, tab);
    let edit = s.dock_mut().typed_mut(&f.id, &f.fields[tab].key);
    let end = edit.text.len();
    edit.set_selection(end, end);
    edit
}

fn highlight_option<S: DockHost>(
    s: &mut S,
    f: &Form,
    tab: usize,
    i: usize,
    instant: bool,
    tx: &mut Tx,
) {
    if instant {
        tx.instant();
    }
    let d = dock(s, f);
    d.focus = i;
    step(
        &mut d.state,
        Event::Highlight {
            option: i,
            modality: InputModality::Keyboard,
        },
    );
    reveal_option(&f.id, tab, i, tx);
}

fn jump_to_field<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    activate_kept_draft(s, f, tab);
    set_modality(s, f, InputModality::Keyboard);
    focus_field_end(s, f, tab);
    tx.focus("q-input", false);
}

/// Escapes `q-input` back to listbox/Dismiss while keeping draft (`packages/app/src/session/requests/session-question-dock-classic.tsx:891-900`).
fn leave_composer_field<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    blur_typing(s, f, tab);
    let n = rows(&f.fields[tab]).len();
    if n == 0 {
        set_modality(s, f, InputModality::Keyboard);
        tx.focus("q-dismiss", true);
    } else {
        let rest = land_composer_resting(s, f, tab, n);
        set_modality(s, f, InputModality::Keyboard);
        reveal_option(&f.id, tab, rest, tx);
    }
}

fn enter_answer<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    let has_typed = s.dock().custom_on(&f.key(tab)) && has_typed_text(s, f, tab, true);
    let editing_here = editing(s, f, tab) || tx.focused() == Some("q-input");
    let in_list = tx
        .focused()
        .is_some_and(|k| k.starts_with("q-options-") || k.starts_with("q-opt-"))
        || (tx.focused().is_none() && !has_typed);
    if in_list
        && let Some(i) = active_option(s, f, tab, rows(&f.fields[tab]).len(), editing_here)
        && !f.multi(tab)
    {
        select(s, f, tab, i);
    }
    next(s, f, tx);
}

/// Composer focus landing on arrival/tab switch (`session-question-dock-classic.tsx:274-284,337-343,392`).
pub(super) fn land<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    let n = rows(&f.fields[tab]).len();
    if has_custom(&f.fields[tab])
        && (n == 0 || (s.dock().custom_on(&f.key(tab)) && has_typed_text(s, f, tab, false)))
    {
        step(&mut dock(s, f).state, Event::ActiveOption(None));
        enter_field(s, f, tab);
        tx.focus_when_shown("q-input", false);
    } else if n > 0 {
        let rest = land_composer_resting(s, f, tab, n);
        reveal_option(&f.id, tab, rest, tx);
    }
}

/// Composer custom-field keys (`session-question-dock-classic.tsx:880-942`).
fn typed_key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(f) = asking(s) else { return false };
    let (tab, _) = place(s, &f);
    if busy(s, &f) {
        return is_busy_key(ev);
    }
    if ev.key == Key::Escape {
        leave_composer_field(s, &f, tab, tx);
        return true;
    }
    if step_back_or_advance(s, &f, tab, ev, true, |s, f, _, tx| next(s, f, tx), tx) {
        return true;
    }
    if ev.mods.cmd || ev.mods.ctrl {
        return s.dock_shortcut(ev, tx);
    }
    let n = rows(&f.fields[tab]).len();
    if ev.key == Key::Up && !ev.mods.shift && !ev.mods.alt && n > 0 {
        let collapsed = s
            .dock()
            .typed
            .get(&f.key(tab))
            .is_none_or(|t| !t.is_composing() && t.anchor == t.focus);
        if collapsed && tx.input_at_visual_edge("q-input", true) == Some(true) {
            s.dock().note_interacted(&f.id);
            stop_typing(s, &f, tab);
            highlight_option(s, &f, tab, n - 1, false, tx);
            return true;
        }
    }
    handle_typed_enter(s, &f, tab, ev, SubmitKey::Enter, tx)
}

fn reveal_option(form_id: &str, tab: usize, i: usize, tx: &mut Tx) {
    tx.focus(format!("q-options-{tab}"), false);
    tx.scroll_into_view_in(format!("q-scroll-{form_id}-{tab}"), format!("q-opt-{i}"));
}

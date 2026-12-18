//! Composer-integrated question dock (`session-question-dock-classic.tsx` with `composer=true`,
//! `question-answer-composer.css`, `opencode#66825`): preset answers in a raised card above,
//! and a composer-styled custom answer field with the single Next/Send button 8 pt below.

mod inner;

use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, col};

use super::shared::{
    CustomInputSpec, build_custom_input, dock_fade, max_dock_h, options_scroll, press_option,
    set_modality, wrap_body_card,
};
use super::composer_fold;
use super::*;
use crate::palette::Pal;
use crate::style::readable;
use inner::{
    OptionKeyAction, OptionsListParams, advance_button_face, body_card_layout, build_details,
    build_options_list, classify_option_key, composer_footer_frame, custom_mark_face,
    input_wrap_el, prompt_has_markdown,
};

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

pub fn face<S: DockHost>(s: &S, p: &Pal, f: &Form, bound: std::rc::Rc<BoundRequest>) -> Vec<El> {
    let (tab, _) = place(s, f);
    let (field, multi, k) = (&f.fields[tab], f.multi(tab), f.key(tab));
    let editing_here = editing(s, f, tab);
    let n = row_count(field);
    let (minimized, reduced, max, live) = (
        s.dock().is_minimized(&f.id),
        s.reduced_motion(),
        max_dock_h(s),
        !busy(s, f),
    );
    let active = active_option(s, f, tab, n, editing_here);
    let header_tint = composer_fold::header_tint(s, &f.id, live);

    let text_of = field_prompt(field);
    let markdown_el = prompt_has_markdown(minimized, text_of).then(|| {
        readable(
            p,
            col()
                .key("q-text")
                .w_full()
                .child(crate::timeline::parts::markdown_view::<S>(
                    p, text_of, 1.0, false,
                )),
        )
    });
    let checked = (!minimized)
        .then(|| s.dock().state.for_form(&f.id).and_then(|a| a.checked))
        .flatten();
    let prob = (checked == Some(tab)).then(|| problem(s, f, tab)).flatten();
    let details = build_details(p, tab, max, text_of, minimized, markdown_el, prob);
    let header = composer_fold::header(s, p, f, &bound, tab, details, minimized, live);

    let (first_has_desc, options) = if !minimized && n > 0 {
        let list = rows(field);
        let picks: &[String] = s.dock().picks.get(&k).map_or(&[], Vec::as_slice);
        let first_has_desc = list.first().is_some_and(|(_, _, desc)| !desc.is_empty());
        let answers = build_options_list(
            p,
            OptionsListParams {
                tab,
                text_of,
                list: &list,
                picks,
                multi,
                reduced,
                live,
                active,
                header_tint,
            },
            &|answers| {
                let b = std::rc::Rc::clone(&bound);
                answers.on_key(move |s: &mut S, ev, tx| key_for(s, &b, ev, tx))
            },
            &|row_el, i| {
                let b_hover = std::rc::Rc::clone(&bound);
                let b_press = std::rc::Rc::clone(&bound);
                row_el
                    .on_hover_change(move |s: &mut S, inside: bool, _tx: &mut Tx| {
                        if inside
                            && let Some(f) = asking_for(s, &b_hover)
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
                    .on_press(move |s: &mut S, tx: &mut Tx| press_option(s, &b_press, i, tx))
            },
        );
        // Negative inline margins reach 6 pt from card edges (`question-answer-composer.css:93-105`).
        let scroll = options_scroll(
            s,
            &f.id,
            tab,
            col().shrink().min_h(0.0).ml(-10.0).mr(-6.0),
            answers,
        );
        (first_has_desc, Some(scroll))
    } else {
        (false, None)
    };

    let allow_custom = has_custom(field);
    let (body_pad, body_gap, body_max) =
        body_card_layout(minimized, allow_custom, first_has_desc, max);
    // `question-body` (`question-answer-composer.css:21`, `packages/session-ui/src/components/question-prompt.css:23`).
    let body = wrap_body_card(s, p, header, options, None, body_pad, body_gap, body_max);
    if minimized {
        return vec![body];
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
        f,
        &bound,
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
            on_key: typed_key_with::<S>,
        },
    );
    let custom_mark = (n > 0).then(|| {
        let btn = custom_mark_face(p, multi, custom_chosen, mark_shown, reduced);
        if live && mark_shown && has_text {
            let b_key = std::rc::Rc::clone(&bound);
            let b_press = std::rc::Rc::clone(&bound);
            btn.on_key(move |s: &mut S, ev, tx| {
                if enter(ev) != Some(Enter::Submit) {
                    return false;
                }
                if let Some(f) = asking_for(s, &b_key) {
                    if !busy(s, &f) {
                        try_submit_key(s, &f, tx, next);
                    }
                    return true;
                }
                false
            })
            .on_press(move |s: &mut S, _tx: &mut Tx| {
                let Some(f) = asking_for(s, &b_press) else { return };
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

    let advance_btn = advance_button_face(p, f.last(tab), live);
    let advance_btn = if live {
        let b_adv = std::rc::Rc::clone(&bound);
        advance_btn.on_press(move |s: &mut S, tx: &mut Tx| {
            if let Some(f) = asking_for(s, &b_adv) {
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
        let b_foot = std::rc::Rc::clone(&bound);
        footer = footer
            .preserve_focus_on_press(true)
            .press_on_down()
            .on_press(move |s: &mut S, tx: &mut Tx| {
                let Some(f) = asking_for(s, &b_foot) else { return };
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
    vec![body, footer]
}

/// Composer question dock keys (`listKeys` + `nav`, `packages/app/src/session/requests/session-question-dock-classic.tsx:346-465,524-530`, `opencode#67989`, `opencode#68047`).
pub fn key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(bound) = s.dock().rendered_for(DockKind::Question) else { return false };
    key_for(s, &bound, ev, tx)
}

fn key_for<S: DockHost>(s: &mut S, bound: &BoundRequest, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(f) = asking_for(s, bound) else { return false };
    key_with(s, f, ev, tx)
}

fn key_with<S: DockHost>(s: &mut S, f: Form, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let (tab, _) = place(s, &f);
    let editing_here = editing(s, &f, tab) || tx.focused() == Some("q-input");
    if !editing_here && !focus_in_dock(tx.focused()) {
        return false;
    }
    if busy(s, &f) {
        return is_busy_key(ev, tx);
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
    let (n, allow_custom) = (row_count(field), has_custom(field));
    let active = active_option(s, &f, tab, n, false);
    match classify_option_key(
        ev,
        tx.focused(),
        tx.key_repeat(),
        n,
        allow_custom,
        active,
        &|| has_typed_text(s, &f, tab, true),
    ) {
        OptionKeyAction::Pass => false,
        OptionKeyAction::Consume => true,
        OptionKeyAction::JumpToField => {
            s.dock().note_interacted(&f.id);
            jump_to_field(s, &f, tab, tx);
            true
        }
        OptionKeyAction::Highlight(to) => {
            s.dock().note_interacted(&f.id);
            highlight_option(s, &f, tab, to, true, tx);
            true
        }
        OptionKeyAction::Submit => {
            try_submit_key(s, &f, tx, |s, f, tx| enter_answer(s, f, tab, tx));
            true
        }
        OptionKeyAction::TypeIntoCustom => {
            let (k, multi) = (f.key(tab), f.multi(tab));
            let d = dock(s, &f);
            step(&mut d.state, Event::Modality(InputModality::Keyboard));
            mark_custom_active(d, &k, multi);
            let edit = focus_field_end(s, &f, tab);
            edit.key(ev, None);
            edit.mark_edited();
            tx.focus("q-input", false);
            true
        }
        OptionKeyAction::Pick { index: i, is_digit } => {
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
            true
        }
    }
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
    let n = row_count(&f.fields[tab]);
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
        && let Some(i) = active_option(s, f, tab, row_count(&f.fields[tab]), editing_here)
        && !f.multi(tab)
    {
        select(s, f, tab, i);
    }
    next(s, f, tx);
}

/// Composer focus landing on arrival/tab switch (`session-question-dock-classic.tsx:274-284,337-343,392`).
pub(super) fn land<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    let n = row_count(&f.fields[tab]);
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
fn typed_key_with<S: DockHost>(s: &mut S, f: Form, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let (tab, _) = place(s, &f);
    if busy(s, &f) {
        return is_busy_key(ev, tx);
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
    let n = row_count(&f.fields[tab]);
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
    handle_typed_enter(s, &f, tab, ev, tx)
}

fn reveal_option(form_id: &str, tab: usize, i: usize, tx: &mut Tx) {
    tx.focus(format!("q-options-{tab}"), false);
    tx.scroll_into_view_in(format!("q-scroll-{form_id}-{tab}"), format!("q-opt-{i}"));
}

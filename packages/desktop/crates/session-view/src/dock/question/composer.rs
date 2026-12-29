//! Composer-integrated question dock (`session-question-dock-classic.tsx` with `composer=true`,
//! `question-answer-composer.css`, `opencode#66825`): preset answers in a raised card above,
//! and a composer-styled custom answer field with the single Next/Send button 8 pt below.

mod inner;

use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, col};

use super::shared::{
    CustomInputSpec, build_custom_input, dock_fade, hover_option, max_dock_h, options_scroll,
    press_option, wrap_body_card,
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

#[inline(never)]
fn active_option_ops(
    s: &dyn ops::DockOps,
    f: &Form,
    tab: usize,
    n: usize,
    editing_here: bool,
) -> Option<usize> {
    if n == 0 || editing_here {
        return None;
    }
    let d = s.dock();
    match d.state.for_form(&f.id) {
        Some(a) => a.active_option.filter(|&i| i < n),
        None => Some(resting_option_dock(d, f, tab).min(n - 1)),
    }
}

struct HeaderArgs<'a> {
    f: &'a Form, bound: &'a std::rc::Rc<BoundRequest>, tab: usize, details: El, minimized: bool, live: bool,
}

struct BodyCardArgs {
    header: El, options: Option<El>, pad: [f32; 4], gap: f32, max_h: Option<f32>,
}

struct CustomInputArgs<'a> {
    f: &'a Form, bound: &'a std::rc::Rc<BoundRequest>, tab: usize, live: bool, unchosen: bool,
}

#[inline(never)]
fn custom_on_change_ops(s: &mut dyn ops::DockOps, f: &Form, tab: usize) {
    let (k, empty, multi) = (f.key(tab), !has_typed_text_dock(s.dock(), f, tab, false), f.multi(tab));
    let d = ensure_dock_mut(s.dock_mut(), f);
    if empty {
        d.custom.remove(&k);
    } else {
        mark_custom_active(d, &k, multi);
    }
}

#[inline(never)]
fn custom_mark_key_ops(s: &mut dyn ops::DockOps, bound: &BoundRequest, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if enter(ev) != Some(Enter::Submit) {
        return false;
    }
    if let Some(f) = asking_for_ops(s, bound) {
        if !s.dock_busy(&f.id) && ops::question_begin_submit_key(s, &f, tx) {
            ops::question_next(s, &f, tx);
        }
        return true;
    }
    false
}

#[inline(never)]
fn custom_mark_press_ops(s: &mut dyn ops::DockOps, bound: &BoundRequest) {
    let Some(f) = asking_for_ops(s, bound) else { return };
    s.dock().note_interacted(&f.id);
    let (tab, _) = place_dock(s.dock(), &f);
    if !has_typed_text_dock(s.dock(), &f, tab, true) {
        return;
    }
    let (k, multi) = (f.key(tab), f.multi(tab));
    let d = ensure_dock_mut(s.dock_mut(), &f);
    if d.custom_on(&k) {
        d.custom.remove(&k);
        if let Some(reads) = d.reading.get_mut(&k) { reads.activate = false; }
    } else {
        mark_custom_active(d, &k, multi);
    }
}

#[inline(never)]
fn footer_press_ops(s: &mut dyn ops::DockOps, bound: &BoundRequest, tx: &mut Tx) {
    let Some(f) = asking_for_ops(s, bound) else { return };
    ops::question_cancel_confirm(s, tx);
    s.dock().note_interacted(&f.id);
    let (tab, _) = place_dock(s.dock(), &f);
    s.composer_edit_mut().focused = false;
    ops::question_activate_kept_draft(s, &f, tab);
    if !editing_key_dock(s.dock(), &f.id, &f.fields[tab].key) {
        focus_field_end_ops(s, &f, tab);
    }
    tx.focus("q-input", false);
}

mod face_ops {
    use std::rc::Rc;
    use rune::{El, Transition, Tx};
    use super::{
        BodyCardArgs, BoundRequest, COMPOSER_INPUT, CustomInputArgs, CustomInputSpec, Dock,
        DockHost, Form, HeaderArgs, Problem, activate_kept_draft, active_option_ops, answer_label,
        asking_for, build_custom_input, busy, composer_fold, custom_mark_key_ops,
        custom_mark_press_ops, custom_on_change_ops, dock_fade, editing, footer_press_ops,
        hover_option, key_for_ops, max_dock_h, next, options_scroll, place, press_option, problem,
        typed_key_with, wrap_body_card,
    };
    use crate::palette::Pal;

    pub(super) trait FaceOps: 'static {
        fn dock(&self) -> &Dock;
        fn place(&self, f: &Form) -> (usize, usize);
        fn editing(&self, f: &Form, tab: usize) -> bool;
        fn reduced_motion(&self) -> bool;
        fn max_dock_h(&self) -> Option<f32>;
        fn busy(&self, f: &Form) -> bool;
        fn active_option(&self, f: &Form, tab: usize, n: usize, editing_here: bool) -> Option<usize>;
        fn header_tint(&self, form_id: &str, live: bool) -> bool;
        fn markdown_view(&self, p: &Pal, scope: &str, width: f32, text: &str) -> El;
        fn problem(&self, f: &Form, tab: usize) -> Option<Problem>;
        fn header(&self, p: &Pal, a: HeaderArgs<'_>) -> El;
        fn attach_answers_key(&self, answers: El, bound: &Rc<BoundRequest>) -> El;
        fn attach_option_row(&self, row_el: El, bound: &Rc<BoundRequest>, tab: usize, i: usize) -> El;
        fn options_scroll(&self, form_id: &str, tab: usize, outer: El, answers: El) -> El;
        fn wrap_body_card(&self, p: &Pal, a: BodyCardArgs) -> El;
        fn build_custom_input(&self, p: &Pal, a: CustomInputArgs<'_>) -> El;
        fn attach_custom_mark(&self, btn: El, bound: &Rc<BoundRequest>) -> El;
        fn image_controls(&self, p: &Pal, id: &str, key: &str) -> (Option<El>, Option<El>);
        fn attach_advance(&self, btn: El, bound: &Rc<BoundRequest>) -> El;
        fn dock_fade(&self) -> Transition;
        fn attach_footer_press(&self, footer: El, bound: &Rc<BoundRequest>) -> El;
    }

    const _: Option<&dyn FaceOps> = None;

    impl<S: DockHost> FaceOps for S {
        fn dock(&self) -> &Dock { <S as DockHost>::dock(self) }
        fn place(&self, f: &Form) -> (usize, usize) { place(self, f) }
        fn editing(&self, f: &Form, tab: usize) -> bool { editing(self, f, tab) }
        fn reduced_motion(&self) -> bool { <S as crate::TimelineHost>::reduced_motion(self) }
        fn max_dock_h(&self) -> Option<f32> { max_dock_h(self) }
        fn busy(&self, f: &Form) -> bool { busy(self, f) }
        fn active_option(&self, f: &Form, tab: usize, n: usize, editing_here: bool) -> Option<usize> {
            active_option_ops(self, f, tab, n, editing_here)
        }
        fn header_tint(&self, form_id: &str, live: bool) -> bool { composer_fold::header_tint(self, form_id, live) }
        fn markdown_view(&self, p: &Pal, scope: &str, width: f32, text: &str) -> El {
            <S as crate::TimelineHost>::enter_code_blocks(self, <S as crate::TimelineHost>::active_session_id(self), || {
                crate::style::markdown_styled_wrap_scanned::<S>(
                    p, text, 1.0, false, true, crate::style::markdown_style(p, p.text, width), &[],
                    crate::copied::shared(self), || None, || None, &[], None, None,
                    crate::style::CodeWrap::of(self, scope).with_overflow_frame(Some(Rc::from("q-details-wrap"))),
                    None, None, 0,
                )
            })
        }
        fn problem(&self, f: &Form, tab: usize) -> Option<Problem> { problem(self, f, tab) }
        fn header(&self, p: &Pal, a: HeaderArgs<'_>) -> El {
            composer_fold::header(self, p, a.f, a.bound, a.tab, a.details, a.minimized, a.live)
        }
        fn attach_answers_key(&self, answers: El, bound: &Rc<BoundRequest>) -> El {
            let b = Rc::clone(bound);
            answers.on_key(move |s: &mut S, ev, tx| key_for_ops(s, &b, ev, tx))
        }
        fn attach_option_row(&self, row_el: El, bound: &Rc<BoundRequest>, tab: usize, i: usize) -> El {
            let b_hover = Rc::clone(bound);
            let b_press = Rc::clone(bound);
            row_el
                .on_hover_change(move |s: &mut S, inside: bool, _tx: &mut Tx| {
                    if inside { hover_option(s, &b_hover, i); }
                })
                .on_press(move |s: &mut S, tx: &mut Tx| press_option(s, &b_press, tab, i, tx))
        }
        fn options_scroll(&self, form_id: &str, tab: usize, outer: El, answers: El) -> El {
            options_scroll(self, form_id, tab, outer, answers)
        }
        fn wrap_body_card(&self, p: &Pal, a: BodyCardArgs) -> El {
            wrap_body_card(self, p, a.header, a.options, None, a.pad, a.gap, a.max_h)
        }
        fn build_custom_input(&self, p: &Pal, a: CustomInputArgs<'_>) -> El {
            build_custom_input::<S>(
                self, p, a.f, a.bound, a.tab, a.live,
                CustomInputSpec {
                    font: COMPOSER_INPUT,
                    label: answer_label(),
                    ink: if a.unchosen { p.faint } else { p.text },
                    placeholder_ink: p.faint,
                    on_focus: activate_kept_draft::<S>,
                    on_change: |s, f, tab| custom_on_change_ops(s, f, tab),
                    on_key: typed_key_with::<S>,
                },
            )
        }
        fn attach_custom_mark(&self, btn: El, bound: &Rc<BoundRequest>) -> El {
            let (b_key, b_press) = (Rc::clone(bound), Rc::clone(bound));
            btn.on_key(move |s: &mut S, ev, tx| custom_mark_key_ops(s, &b_key, ev, tx))
                .on_press(move |s: &mut S, _tx: &mut Tx| custom_mark_press_ops(s, &b_press))
        }
        fn attach_advance(&self, btn: El, bound: &Rc<BoundRequest>) -> El {
            let b_adv = Rc::clone(bound);
            btn.on_press(move |s: &mut S, tx: &mut Tx| {
                if let Some(f) = asking_for(s, &b_adv) { next(s, &f, tx); }
            })
        }
        fn image_controls(&self, p: &Pal, id: &str, key: &str) -> (Option<El>, Option<El>) {
            if !self.dock_images(id) {
                return (None, None);
            }
            let chips = <S as DockHost>::dock(self).images.get(key).and_then(|files| {
                crate::composer::attachments::answer_chips(self, p, files, super::images::Target::current(self))
            });
            let label = opencode_i18n::t!("rune.dialog.images");
            (Some(crate::composer::attach_button::<S>(p).label_static(label).help(label)), chips)
        }
        fn dock_fade(&self) -> Transition { dock_fade(self) }
        fn attach_footer_press(&self, footer: El, bound: &Rc<BoundRequest>) -> El {
            let b_foot = Rc::clone(bound);
            footer
                .preserve_focus_on_press(true)
                .press_on_down()
                .on_press(move |s: &mut S, tx: &mut Tx| footer_press_ops(s, &b_foot, tx))
        }
    }
}

#[inline]
pub fn face<S: DockHost>(s: &S, p: &Pal, f: &Form, bound: std::rc::Rc<BoundRequest>) -> Vec<El> {
    face_inner(s, p, f, bound)
}

#[inline(never)]
fn face_inner(s: &dyn face_ops::FaceOps, p: &Pal, f: &Form, bound: std::rc::Rc<BoundRequest>) -> Vec<El> {
    let (tab, _) = s.place(f);
    let (field, multi, k) = (&f.fields[tab], f.multi(tab), f.key(tab));
    let editing_here = s.editing(f, tab);
    let n = row_count(field);
    let (minimized, reduced, max, live) = (s.dock().is_minimized(&f.id), s.reduced_motion(), s.max_dock_h(), !s.busy(f));
    let active = s.active_option(f, tab, n, editing_here);
    let header_tint = s.header_tint(&f.id, live);

    let text_of = field_prompt(field);
    let markdown_el = prompt_has_markdown(minimized, text_of).then(|| {
        let scope = format!("q-{}-md-{tab}", f.id);
        let width = composer_fold::prompt_width(f.fields.len(), minimized);
        // `finish_markdown_el` clears `selection_group` for timeline callers; `q-text` sits in the dock outside `timeline/chrome.rs`'s group.
        readable(p, col().key("q-text").w_full().selection_group(true).child(s.markdown_view(p, &scope, width, text_of)))
    });
    let checked = (!minimized).then(|| s.dock().state.for_form(&f.id).and_then(|a| a.checked)).flatten();
    let prob = (checked == Some(tab)).then(|| s.problem(f, tab)).flatten();
    let details = build_details(p, tab, max, text_of, minimized, markdown_el, prob);
    let header = s.header(p, HeaderArgs { f, bound: &bound, tab, details, minimized, live });

    let (first_has_desc, options) = if !minimized && n > 0 {
        let list = rows(field);
        let picks: &[String] = s.dock().picks.get(&k).map_or(&[], Vec::as_slice);
        let first_has_desc = list.first().is_some_and(|(_, _, desc)| !desc.is_empty());
        let answers = build_options_list(
            p,
            OptionsListParams { tab, text_of, list: &list, picks, multi, reduced, live, active, header_tint },
            &|answers| s.attach_answers_key(answers, &bound),
            &|row_el, i| s.attach_option_row(row_el, &bound, tab, i),
        );
        let scroll = s.options_scroll(&f.id, tab, col().shrink().min_h(0.0).ml(-10.0).mr(-6.0), answers);
        (first_has_desc, Some(scroll))
    } else {
        (false, None)
    };

    let allow_custom = has_custom(field);
    let (body_pad, body_gap, body_max) = body_card_layout(minimized, allow_custom, first_has_desc, max);
    let body = s.wrap_body_card(p, BodyCardArgs { header, options, pad: body_pad, gap: body_gap, max_h: body_max });
    if minimized {
        return vec![body];
    }

    let on = s.dock().custom_on(&k);
    let empty_edit = TextEdit::new("");
    let shown_edit = s.dock().typed.get(&k).unwrap_or(&empty_edit);
    let has_text = !shown_edit.text.trim().is_empty() || s.dock().images.contains_key(&k);
    let (unchosen, custom_chosen, mark_shown) = (!on && has_text, on && has_text, shown_edit.focused || has_text);
    let input = s.build_custom_input(p, CustomInputArgs { f, bound: &bound, tab, live, unchosen });
    let show_custom_mark = multi && n > 0;
    let custom_mark = show_custom_mark.then(|| {
        let btn = custom_mark_face(p, custom_chosen, mark_shown, reduced);
        if live && mark_shown && has_text {
            s.attach_custom_mark(btn, &bound)
        } else {
            btn.disabled(true).focusable(false)
        }
    });
    let input_wrap = input_wrap_el(input, show_custom_mark, mark_shown, reduced);
    let reading = s.dock().reading_images(&f.id);
    let advance_btn = advance_button_face(p, f.last(tab), live && !reading, reading);
    let advance_btn = if live && !reading { s.attach_advance(advance_btn, &bound) } else { advance_btn };
    let (attach, chips) = if allow_custom && field.custom {
        s.image_controls(p, &f.id, &k)
    } else {
        (None, None)
    };
    let attach = attach.map(|btn| if live && !reading { btn } else { btn.disabled(true).focusable(false).opacity(0.45) });
    let chips = chips.map(|strip| if unchosen { strip.opacity(0.4) } else { strip });
    let actions = rune::row().key("q-actions").gap(4.0).children(attach).child(advance_btn);
    let mut footer = composer_footer_frame(p, s.dock_fade(), allow_custom, custom_mark, input_wrap, actions, chips);
    if live && allow_custom {
        // Keep the clickable padding wrapper a non-focusable group so it does not become an
        // opaque unnamed button swallowing `q-input` and `q-next` in screen-reader browse mode.
        footer = s.attach_footer_press(footer, &bound).role("group").focusable(false);
    }
    vec![body, footer]
}

/// Composer question dock keys (`listKeys` + `nav`, `packages/app/src/session/requests/session-question-dock-classic.tsx:346-465,524-530`, `opencode#67989`, `opencode#68047`).
#[inline]
pub fn key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    key_ops(s, ev, tx)
}

#[inline(never)]
fn key_ops(s: &mut dyn ops::DockOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(bound) = s.dock().rendered_for(DockKind::Question) else { return false };
    key_for_ops(s, &bound, ev, tx)
}

#[inline(never)]
fn key_for_ops(
    s: &mut dyn ops::DockOps,
    bound: &std::rc::Rc<BoundRequest>,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let Some(f) = asking_for_ops(s, bound) else { return false };
    key_with_ops(s, bound, f, ev, tx)
}

#[inline(never)]
fn key_with_ops(
    s: &mut dyn ops::DockOps,
    bound: &std::rc::Rc<BoundRequest>,
    f: Form,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let (tab, _) = place_dock(s.dock(), &f);
    let focused = effective_focus(tx);
    let editing_here = editing_key_dock(s.dock(), &f.id, &f.fields[tab].key) || focused == Some("q-input");
    if !editing_here && !focus_in_dock(focused) {
        return false;
    }
    if s.dock_busy(&f.id) {
        return is_busy_key(ev, tx);
    }
    if ev.key == Key::Escape {
        if editing_here {
            leave_composer_field_ops(s, &f, tab, tx);
        } else {
            step(
                &mut ensure_dock_mut(s.dock_mut(), &f).state,
                Event::Modality(InputModality::Keyboard),
            );
            ops::question_dismiss(s, &f, tx);
        }
        return true;
    }
    if ops::question_step_back_or_advance(s, bound, &f, tab, ev, submit_list_answer_ops, tx) {
        return true;
    }
    let nav_step = opencode_ui::popover::nav_step_tx(ev, false, tx);
    if s.dock().is_minimized(&f.id)
        || editing_here
        || ev.mods.alt
        || (ev.mods.ctrl && nav_step.is_none())
        || ev.mods.cmd
        || matches!(ev.key, Key::Command(_))
    {
        return false;
    }
    if s.dock().confirm.is_for(&f.id) {
        return true;
    }
    let field = &f.fields[tab];
    let (n, allow_custom) = (row_count(field), has_custom(field));
    let active = active_option_ops(s, &f, tab, n, false);
    let action = {
        let ro: &dyn ops::DockOps = s;
        classify_option_key(
            ev,
            nav_step,
            effective_focus(tx),
            tx.key_repeat(),
            n,
            allow_custom,
            active,
            &|| has_typed_text_dock(ro.dock(), &f, tab, true),
        )
    };
    match action {
        OptionKeyAction::Pass => false,
        OptionKeyAction::Consume => true,
        OptionKeyAction::JumpToField => {
            s.dock().note_interacted(&f.id);
            jump_to_field_ops(s, &f, tab, tx);
            true
        }
        OptionKeyAction::Highlight(to) => {
            s.dock().note_interacted(&f.id);
            highlight_option_ops(s, &f, tab, to, true, tx);
            true
        }
        OptionKeyAction::Submit => {
            if ops::question_begin_submit_key(s, &f, tx) {
                submit_list_answer_ops(s, bound, &f, tab, tx);
            }
            true
        }
        OptionKeyAction::TypeIntoCustom => {
            let (k, multi) = (f.key(tab), f.multi(tab));
            let d = ensure_dock_mut(s.dock_mut(), &f);
            step(&mut d.state, Event::Modality(InputModality::Keyboard));
            mark_custom_active(d, &k, multi);
            let edit = focus_field_end_ops(s, &f, tab);
            edit.key(ev, None);
            edit.mark_edited();
            tx.focus("q-input", false);
            true
        }
        OptionKeyAction::Pick { index: i, is_digit } => {
            if is_digit && !f.multi(tab) && !s.dock().allow_submit_key(&f.id, s.clock()) {
                return true;
            }
            let confirm_value = if is_digit && !f.multi(tab) {
                option_value_dock(&f, tab, i)
            } else {
                None
            };
            s.dock().note_interacted(&f.id);
            ops::question_select(s, &f, tab, i);
            let d = ensure_dock_mut(s.dock_mut(), &f);
            d.focus = i;
            step(
                &mut d.state,
                Event::Highlight {
                    option: i,
                    modality: InputModality::Keyboard,
                },
            );
            if is_digit && !f.multi(tab) {
                if let Some(value) = confirm_value {
                    ops::question_confirm_single(s, &f, std::rc::Rc::clone(bound), tab, value, tx);
                }
            } else {
                reveal_option(&f.id, tab, i, tx);
            }
            true
        }
    }
}

#[inline(never)]
fn focus_field_end_ops<'a>(s: &'a mut dyn ops::DockOps, f: &Form, tab: usize) -> &'a mut TextEdit {
    ops::question_enter_field(s, f, tab);
    let edit = s.dock_mut().typed_mut(&f.id, &f.fields[tab].key);
    let end = edit.text.len();
    edit.set_selection(end, end);
    edit
}

#[inline(never)]
fn highlight_option_ops(
    s: &mut dyn ops::DockOps,
    f: &Form,
    tab: usize,
    i: usize,
    instant: bool,
    tx: &mut Tx,
) {
    if instant {
        tx.instant();
    }
    let d = ensure_dock_mut(s.dock_mut(), f);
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

#[inline(never)]
fn jump_to_field_ops(s: &mut dyn ops::DockOps, f: &Form, tab: usize, tx: &mut Tx) {
    ops::question_activate_kept_draft(s, f, tab);
    s.set_question_modality(f, InputModality::Keyboard);
    focus_field_end_ops(s, f, tab);
    tx.focus("q-input", false);
}

/// Escapes `q-input` back to listbox/Dismiss while keeping draft (`packages/app/src/session/requests/session-question-dock-classic.tsx:891-900`).
#[inline(never)]
fn leave_composer_field_ops(s: &mut dyn ops::DockOps, f: &Form, tab: usize, tx: &mut Tx) {
    blur_typing_in(s.dock_mut(), f, tab);
    let n = row_count(&f.fields[tab]);
    if n == 0 {
        s.set_question_modality(f, InputModality::Keyboard);
        tx.focus("q-dismiss", true);
    } else {
        let rest = ops::question_land_composer_resting(s, f, tab, n);
        s.set_question_modality(f, InputModality::Keyboard);
        reveal_option(&f.id, tab, rest, tx);
    }
}

#[inline(never)]
fn submit_list_answer_ops(
    s: &mut dyn ops::DockOps,
    bound: &std::rc::Rc<BoundRequest>,
    f: &Form,
    tab: usize,
    tx: &mut Tx,
) {
    let has_typed = s.dock().custom_on(&f.key(tab)) && has_typed_text_dock(s.dock(), f, tab, true);
    let focused = effective_focus(tx);
    let editing_here = editing_key_dock(s.dock(), &f.id, &f.fields[tab].key) || focused == Some("q-input");
    let in_list = focused
        .is_some_and(|k| k.starts_with("q-options-") || k.starts_with("q-opt-"))
        || (focused.is_none() && !has_typed);
    if in_list
        && let Some(i) = active_option_ops(s, f, tab, row_count(&f.fields[tab]), editing_here)
        && !f.multi(tab)
        && let Some(value) = option_value_dock(f, tab, i)
    {
        let already_picked = s.dock().picks.get(&f.key(tab)).is_some_and(|p| p.contains(&value));
        ops::question_select(s, f, tab, i);
        if !already_picked {
            ops::question_confirm_single(s, f, std::rc::Rc::clone(bound), tab, value, tx);
            return;
        }
    }
    ops::question_next(s, f, tx);
}

/// Composer focus landing on arrival/tab switch (`session-question-dock-classic.tsx:274-284,337-343,392`).
#[inline]
pub(super) fn land<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    land_ops(s, f, tab, tx);
}

#[inline(never)]
pub(super) fn land_ops(s: &mut dyn ops::DockOps, f: &Form, tab: usize, tx: &mut Tx) {
    let n = row_count(&f.fields[tab]);
    if has_custom(&f.fields[tab])
        && (n == 0 || (s.dock().custom_on(&f.key(tab)) && has_typed_text_dock(s.dock(), f, tab, false)))
    {
        step(&mut ensure_dock_mut(s.dock_mut(), f).state, Event::ActiveOption(None));
        ops::question_enter_field(s, f, tab);
        tx.focus_when_shown("q-input", false);
    } else if n > 0 {
        let rest = ops::question_land_composer_resting(s, f, tab, n);
        reveal_option(&f.id, tab, rest, tx);
    }
}

fn advance_next(s: &mut dyn ops::DockOps, _bound: &std::rc::Rc<BoundRequest>, f: &Form, _tab: usize, tx: &mut Tx) {
    ops::question_next(s, f, tx);
}

#[inline]
fn typed_key_with<S: DockHost>(s: &mut S, bound: &std::rc::Rc<BoundRequest>, f: Form, ev: &KeyEvent, tx: &mut Tx) -> bool {
    typed_key_with_ops(s, bound, f, ev, tx)
}

/// Composer custom-field keys (`session-question-dock-classic.tsx:880-942`).
#[inline(never)]
fn typed_key_with_ops(s: &mut dyn ops::DockOps, bound: &std::rc::Rc<BoundRequest>, f: Form, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let (tab, _) = place_dock(s.dock(), &f);
    ops::question_cancel_confirm(s, tx);
    if s.dock_busy(&f.id) {
        return is_busy_key(ev, tx);
    }
    if ev.key == Key::Escape {
        leave_composer_field_ops(s, &f, tab, tx);
        return true;
    }
    if ops::question_step_back_or_advance(s, bound, &f, tab, ev, advance_next, tx) {
        return true;
    }
    if opencode_ui::popover::nav_step_tx(ev, false, tx) == Some(-1) {
        let n = row_count(&f.fields[tab]);
        let collapsed = n > 0
            && s.dock()
                .typed
                .get(&f.key(tab))
                .is_none_or(|t| !t.is_composing() && t.anchor == t.focus);
        if collapsed && tx.input_at_visual_edge("q-input", true) == Some(true) {
            s.dock().note_interacted(&f.id);
            stop_typing_in(s.dock_mut(), &f, tab);
            highlight_option_ops(s, &f, tab, n - 1, false, tx);
            return true;
        }
    }
    if ev.mods.cmd || ev.mods.ctrl {
        return s.dock_shortcut(ev, tx);
    }
    ops::question_handle_typed_enter(s, &f, tab, ev, tx)
}

fn reveal_option(form_id: &str, tab: usize, i: usize, tx: &mut Tx) {
    tx.focus(format!("q-options-{tab}"), false);
    tx.scroll_into_view_in(format!("q-scroll-{form_id}-{tab}"), format!("q-opt-{i}"));
}

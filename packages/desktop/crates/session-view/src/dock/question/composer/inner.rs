//! Non-generic chrome, option-list layout, and keyboard classification helpers outlined from
//! [`super`].

use rune::{Anim, Color, Curve, Easing, El, Key, KeyEvent, Spring, col, row, text};

use super::super::shared::{
    OptionContent, QUESTION, attach_option_content, details_scroll, prompt_text,
};
use super::super::{Enter, Problem, digit_option, enter, focus_in_options, submit_keys};
use super::FOOTER_H;
use crate::dock::{Variant, button};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};

#[inline(never)]
pub(super) fn prompt_has_markdown(minimized: bool, text_of: &str) -> bool {
    // Open prompts with Markdown render formatted; folded clamps to 2 lines (`session-question-dock-classic.tsx:1060`, `opencode#68559`).
    !minimized
        && (text_of.contains('\n')
            || text_of.contains('`')
            || text_of.contains("**")
            || text_of.contains("- "))
}

#[inline(never)]
pub(super) fn build_details(
    p: &Pal,
    tab: usize,
    max: Option<f32>,
    text_of: &str,
    minimized: bool,
    markdown_el: Option<El>,
    problem: Option<Problem>,
) -> El {
    let question = markdown_el.unwrap_or_else(|| prompt_text(p, text_of, minimized.then_some(2)));
    let prob = problem.map(|err| problem_alert(p, err));
    details_scroll(
        tab,
        max,
        col().w_full().shrink().min_h(0.0).pt(6.0).gap(4.0),
        col().w_full().gap(4.0).child(question).children(prob),
    )
}

pub(super) struct OptionsListParams<'a> {
    pub(super) tab: usize,
    pub(super) text_of: &'a str,
    pub(super) list: &'a [(String, String, String)],
    pub(super) picks: &'a [String],
    pub(super) multi: bool,
    pub(super) reduced: bool,
    pub(super) live: bool,
    pub(super) active: Option<usize>,
    pub(super) header_tint: bool,
}

#[inline(never)]
pub(super) fn build_options_list(
    p: &Pal,
    params: OptionsListParams<'_>,
    wire_list: &dyn Fn(El) -> El,
    wire_option: &dyn Fn(El, usize) -> El,
) -> El {
    let n = params.list.len();
    let mut list_el = col()
        .key(format!("q-options-{}", params.tab))
        .w_full()
        .gap(1.0)
        .role("listbox")
        .label(params.text_of.to_owned())
        .multiselectable(params.multi)
        .focusable(params.live)
        .landmark_entry()
        .no_focus_ring();
    if let Some(idx) = params.active {
        list_el = list_el.active_descendant(format!("q-opt-{idx}"));
    }
    let mut answers = wire_list(list_el);
    for (i, (value, label, desc)) in params.list.iter().enumerate() {
        let picked = params.picks.contains(value);
        let prev_picked = i > 0 && params.picks.contains(&params.list[i - 1].0);
        let next_picked = i + 1 < n && params.picks.contains(&params.list[i + 1].0);
        // Hovered header steps back unpicked active highlight (`question-answer-composer.css:403-412`, `opencode#68559`).
        let is_active = params.active == Some(i) && !(params.header_tint && !picked);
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
                multi: params.multi,
                idx: i,
                label,
                desc,
                picked,
                instant: params.reduced,
                unpicked: Some(p.layer1),
                gap: 2.0,
            },
        );
        let row_el = row_el.position_in_set(i + 1, n);
        let row_el = if params.live {
            // Listbox `q-options-{tab}` is the single Tab stop (`session-question-dock-classic.tsx:81`); single-choice clicks advance after the 120 ms confirmation beat (`opencode#68047`).
            wire_option(row_el.focusable(false), i)
        } else {
            row_el.disabled(true).focusable(false)
        };
        answers = answers.child(row_el);
    }
    answers
}

#[inline(never)]
pub(super) fn body_card_layout(
    minimized: bool,
    allow_custom: bool,
    first_has_desc: bool,
    max: Option<f32>,
) -> ([f32; 4], f32, Option<f32>) {
    let footer_h = if !minimized && allow_custom {
        rune::memo::layout_with("question-footer", |r| (r[3].round() + 8.0).max(FOOTER_H))
            .unwrap_or(FOOTER_H)
    } else {
        FOOTER_H
    };
    let pad = [
        if minimized { 12.0 } else { 10.0 },
        12.0,
        if minimized { 12.0 } else { 6.0 },
        16.0,
    ];
    let gap = if minimized {
        0.0
    } else if first_has_desc {
        4.0
    } else {
        2.0
    };
    let max_h = max.map(|m| {
        if minimized {
            m
        } else {
            (m - footer_h).max(0.0)
        }
    });
    (pad, gap, max_h)
}

#[inline(never)]
pub(super) fn problem_alert(p: &Pal, err: Problem) -> El {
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
pub(super) fn custom_mark_face(
    p: &Pal,
    custom_chosen: bool,
    mark_shown: bool,
    reduced: bool,
) -> El {
    let ease = mark_ease(reduced);
    let btn = row()
        .key("question-custom-mark")
        .role("checkbox")
        .checked(custom_chosen)
        .label_static(opencode_i18n::t!("rune.browser.prompt.value"))
        .ml(if mark_shown { 8.0 } else { 0.0 })
        .size(if mark_shown { 16.0 } else { 0.0 }, 28.0)
        .opacity(if mark_shown { 1.0 } else { 0.0 })
        .center()
        .self_start()
        .frame_motion(ease)
        .opacity_motion(ease)
        .focus_default(p)
        .preserve_focus_on_press(true)
        .child(super::super::shared::mark(
            p,
            custom_chosen,
            reduced,
            Some(p.layer1),
        ));
    if mark_shown { btn } else { btn.clip_soft(0.0) }
}

#[inline(never)]
pub(super) fn input_wrap_el(input: El, has_custom_mark: bool, mark_shown: bool, reduced: bool) -> El {
    let input_pl = if !has_custom_mark {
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
pub(super) fn advance_button_face(p: &Pal, last: bool, external: bool, live: bool) -> El {
    let advance_label = if external {
        opencode_i18n::t!("ui.common.continue")
    } else if last {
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
            .help_keys(submit_keys())
            .help_above()
    } else {
        b
    }
}

#[inline(never)]
pub(super) fn composer_footer_frame(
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
        let foot = base_footer
            .padding(8.0)
            .gap(4.0)
            .items_end()
            .radius(crate::composer::RADIUS)
            .children(custom_mark)
            .child(input_wrap)
            .child(actions_el);
        if opencode_ui::glass::is_active() {
            opencode_ui::glass::apply(foot, opencode_ui::glass::GlassTier::Composer)
        } else {
            foot.fill(if p.dark { p.layer1 } else { p.bg_base }).elevate(p.raised)
        }
    } else {
        let actions_el = if opencode_ui::glass::is_active() {
            opencode_ui::glass::apply(actions_el.radius(6.0), opencode_ui::glass::GlassTier::Pill)
        } else {
            actions_el
        };
        base_footer.justify_end().child(actions_el)
    }
}

#[inline(never)]
fn option_nav_target(
    key: &Key,
    nav_step: Option<i64>,
    active: Option<usize>,
    n: usize,
    allow_custom: bool,
) -> Option<Option<usize>> {
    match nav_step {
        Some(step) if step > 0 => match active {
            None => Some(Some(0)),
            Some(i) if i + 1 >= n && allow_custom => Some(None),
            Some(i) if i + 1 >= n => Some(Some(0)),
            Some(i) => Some(Some(i + 1)),
        },
        Some(_) => Some(Some(active.filter(|&i| i > 0).map_or(n - 1, |i| i - 1))),
        None => match key {
            Key::Home => Some(Some(0)),
            Key::End => Some(Some(n - 1)),
            _ => None,
        },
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
        (true, true) => opencode_ui::glass::row_fill_picked_active(p),
        (true, false) => p.layer2,
        (false, true) => if opencode_ui::glass::is_active() { p.hover } else { p.layer1 },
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

#[derive(Clone, Copy)]
pub(super) enum OptionKeyAction {
    Pass,
    Consume,
    JumpToField,
    Highlight(usize),
    Submit,
    TypeIntoCustom,
    Pick { index: usize, is_digit: bool },
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn classify_option_key(
    ev: &KeyEvent,
    nav_step: Option<i64>,
    focused: Option<&str>,
    key_repeat: bool,
    n: usize,
    allow_custom: bool,
    active: Option<usize>,
    has_typed: &dyn Fn() -> bool,
) -> OptionKeyAction {
    if n == 0 && allow_custom && ev.key == Key::Down && !ev.mods.shift && !ev.mods.ctrl {
        return OptionKeyAction::JumpToField;
    }
    if !focus_in_options(focused) {
        return OptionKeyAction::Pass;
    }
    let forward_jump = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        ev.key == Key::Left
    } else {
        ev.key == Key::Right
    };
    if nav_step.is_none()
        && allow_custom
        && !ev.mods.shift
        && (forward_jump || (ev.key == Key::Tab && (focused.is_none() || n == 0 || !has_typed())))
    {
        return OptionKeyAction::JumpToField;
    }
    if n > 0
        && let Some(target) = option_nav_target(&ev.key, nav_step, active, n, allow_custom)
    {
        return match target {
            Some(to) => OptionKeyAction::Highlight(to),
            None => OptionKeyAction::JumpToField,
        };
    }
    if nav_step.is_some() {
        return OptionKeyAction::Pass;
    }
    let enter_kind = enter(ev);
    if enter_kind == Some(Enter::Submit) {
        return OptionKeyAction::Submit;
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
        return OptionKeyAction::TypeIntoCustom;
    }
    let digit = digit_option(ev);
    if digit == Some(n) && allow_custom {
        return if key_repeat {
            OptionKeyAction::Consume
        } else {
            OptionKeyAction::JumpToField
        };
    }
    let is_digit = digit.is_some();
    let pick_idx =
        if matches!(&ev.key, Key::Text(t) if t == " ") || enter_kind == Some(Enter::Select) {
            active
        } else {
            digit
        };
    let Some(index) = pick_idx.filter(|&i| i < n) else {
        return OptionKeyAction::Pass;
    };
    if key_repeat {
        OptionKeyAction::Consume
    } else {
        OptionKeyAction::Pick { index, is_digit }
    }
}

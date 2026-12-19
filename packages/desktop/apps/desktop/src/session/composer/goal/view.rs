//! Rendering for the `/goal` overflow guard: its warning strip, separate Rewrite action, the
//! full-input rewrite animation, and the send-without-goal confirmation dialog.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_SMALL};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Easing, LoopSpec, TextStyle, Transition, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;
use session_view::composer::composer_fill;

use crate::App;

use super::{GOAL_GUARD, MAX_OBJECTIVE, State};

fn action_font() -> TextStyle {
    TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04).features("\"tnum\"")
}

fn counts(count: usize) -> (String, String, String) {
    let limit = opencode_i18n::integer(MAX_OBJECTIVE as i64);
    let total = opencode_i18n::integer(count as i64);
    let over = opencode_i18n::integer(count.saturating_sub(MAX_OBJECTIVE) as i64);
    (limit, total, over)
}

/// The warning strip above the editor, showing the limit and the draft's character count.
pub(crate) fn notice(s: &App, p: &Pal) -> Option<El> {
    let count = match &s.kernel.slots.get(&GOAL_GUARD).state {
        State::Overflow { count } | State::Confirming { count } | State::Rewriting { count, .. } => *count,
        State::Idle => return None,
    };
    let (limit, total, over) = counts(count);
    let message = t!("rune.goal.overLimit", limit = limit.as_str(), over = over.as_str());
    let counter = t!("rune.goal.count", count = total.as_str(), limit = limit.as_str());
    let label = t!("rune.goal.overLimitLabel", limit = limit.as_str(), over = over.as_str(), count = total.as_str());
    let ink = p.v2.warning.fg;
    Some(
        row()
            .key("goal-overflow-notice")
            .role("status")
            .label(label)
            .w_full()
            .min_h(34.0)
            .px(12.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .fill(p.v2.warning.bg)
            .border_sides([0.0, 0.0, 0.5, 0.0], p.v2.warning.border)
            .child(icon(&ic::OUTLINE_HEXAGONAL_WARNING, 14.0).color(p.v2.warning.icon).shrink())
            .child(
                text(message)
                    .font(UI)
                    .color(ink)
                    .truncate_fade()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(text(counter).font(UI_SMALL.features("\"tnum\"")).color(ink).shrink()),
    )
}

/// The separate Rewrite toolbar button shown while the goal overflows.
pub(crate) fn actions(s: &App, p: &Pal) -> Vec<El> {
    let state = &s.kernel.slots.get(&GOAL_GUARD).state;
    if matches!(state, State::Idle) {
        return Vec::new();
    }
    let rewriting = matches!(state, State::Rewriting { .. });
    let label = t!("rune.goal.rewrite");
    let ink = p.v2.warning.fg;
    let action = row()
        .key("goal-rewrite")
        .role("button")
        .label_static(label)
        .h(28.0)
        .px(8.0)
        .radius(6.0)
        .center_y()
        .gap(4.0)
        .mr(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .help(t!("rune.goal.rewriteHelp"))
        .help_above()
        .child(icon(&ic::REFRESH, 14.0).color(ink))
        .child(text(label).font(action_font()).color(ink));
    let action = if rewriting {
        opencode_ui::widgets::not_allowed(action.disabled(true).focusable(false).opacity(0.5), true)
    } else {
        action.on_press(|s: &mut App, tx: &mut Tx| super::start_rewrite(s, tx))
    };
    vec![action]
}

/// Width the overflow actions add to the composer toolbar, so pickers fold before Send clips.
pub(crate) fn toolbar_width(s: &App) -> f32 {
    if super::phase(s).is_none() {
        return 0.0;
    }
    let font = action_font();
    let measure = |label: &str| rune::text::measure(label, &[], font, None).0;
    let rewrite = 8.0 + 14.0 + 4.0 + measure(t!("rune.goal.rewrite")) + 8.0 + 6.0;
    let send = 10.0 + measure(t!("rune.goal.sendWithout")) + 5.0 + 16.0 + 10.0 - 28.0;
    rewrite + send
}

/// The full-input animation covering the editor while the server rewrites the goal.
pub(crate) fn overlay(s: &App, p: &Pal) -> Option<El> {
    if !matches!(s.kernel.slots.get(&GOAL_GUARD).state, State::Rewriting { .. }) {
        return None;
    }
    let (limit, _, _) = counts(0);
    let title = t!("rune.goal.rewriting").to_owned();
    let hint = t!("rune.goal.rewritingHint", limit = limit.as_str());
    let reduced = session_view::TimelineHost::reduced_motion(s)
        || session_view::TimelineHost::software_decorative_reduced(s);
    let ink = p.v2.warning.fg;
    let base = composer_fill(p);
    let glow = base.mix(p.v2.warning.bg, 0.16);
    let slide = LoopSpec::slide(3.6, [-1.0, 0.0], [2.4, 0.0])
        .easing(Easing::cubic(0.4, 0.0, 0.6, 1.0))
        .fps(rune::AnimRate::DEFAULT_ICON_FPS);
    let bar_slide = LoopSpec::slide(1.8, [-1.0, 0.0], [3.2, 0.0])
        .easing(Easing::cubic(0.4, 0.0, 0.6, 1.0))
        .fps(rune::AnimRate::DEFAULT_ICON_FPS);
    let sheen = (!reduced).then(|| {
        el()
            .key("goal-rewrite-sheen")
            .absolute(0.0, 0.0)
            .w_frac(0.55)
            .h_full()
            .linear_gradient(
                0.0,
                [
                    (0.0, ink.alpha(0.0)),
                    (0.5, ink.alpha(0.07)),
                    (1.0, ink.alpha(0.0)),
                ],
            )
            .a11y_hidden()
            .transition(Transition::none())
            .instant_changes()
            .looping(slide)
    });
    let title_font = TextStyle::new(13.0, 530.0).lh(18.0).tracking(-0.04);
    let spinner = icon(&ic::REFRESH, 15.0).color(ink);
    let spinner = if reduced {
        spinner
    } else {
        spinner.looping(LoopSpec::rotation(2.4).fps(rune::AnimRate::DEFAULT_ICON_FPS))
    };
    let progress = (!reduced).then(|| {
        let track = row()
            .key("goal-rewrite-track")
            .pin(Some(0.0), None, Some(0.0), Some(0.0))
            .h(2.0)
            .fill(p.border_muted.alpha(0.28))
            .clip_rounded(1.0)
            .a11y_hidden();
        track.child(
            el()
                .key("goal-rewrite-bar")
                .w_frac(0.32)
                .h_full()
                .fill(ink.alpha(0.62))
                .looping(bar_slide),
        )
    });
    let content = col()
        .key("goal-rewrite-content")
        .grow(1.0)
        .center()
        .gap(6.0)
        .child(
            row()
                .key("goal-rewrite-title")
                .gap(8.0)
                .center_y()
                .child(spinner)
                .child(text(title.clone()).font(title_font).color(p.text)),
        )
        .child(text(hint.clone()).font(UI_SMALL).color(p.muted));
    Some(
        col()
            .key("goal-rewrite-overlay")
            .role("status")
            .label(format!("{title}. {hint}"))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .linear_gradient(
                std::f32::consts::FRAC_PI_2,
                [
                    (0.0, base),
                    (0.52, glow),
                    (1.0, base),
                ],
            )
            .clip_soft(0.0)
            .hit()
            .transition(Transition::opacity())
            .enter_in_instant()
            .children(sheen)
            .child(content)
            .children(progress),
    )
}

fn confirm_card(s: &App, p: &Pal) -> Option<El> {
    let State::Confirming { count } = s.kernel.slots.get(&GOAL_GUARD).state else {
        return None;
    };
    let (limit, total, _) = counts(count);
    let title = t!("rune.goal.confirm.title").to_owned();
    let body = t!("rune.goal.confirm.body", count = total.as_str(), limit = limit.as_str());
    let k = crate::palette::kit(p);
    let edit = button(t!("common.edit"), ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| super::confirm_edit(s, tx))
        .build(&k)
        .key("goal-confirm-edit");
    let send = button(t!("rune.goal.sendWithout"), ButtonVariant::Contrast)
        .on_press(|s: &mut App, tx: &mut Tx| super::confirm_send(s, tx))
        .build(&k)
        .key("goal-confirm-send")
        .autofocus();
    Some(
        dialog_card(p, DialogKind::Form)
            .key("goal-overflow-card")
            .role("alertdialog")
            .label(title.clone())
            .clip_soft(0.0)
            .modal_tx(true, |s: &mut App, tx: &mut Tx| super::confirm_edit(s, tx))
            .child(
                col()
                    .key("goal-overflow-header")
                    .w_full()
                    .padding(16.0)
                    .gap(6.0)
                    .child(
                        row()
                            .key("goal-overflow-title-row")
                            .gap(8.0)
                            .center_y()
                            .child(icon(&ic::OUTLINE_HEXAGONAL_WARNING, 16.0).color(p.v2.warning.icon).shrink())
                            .child(
                                text(title)
                                    .font(opencode_ui::dialog::TITLE)
                                    .color(p.text)
                                    .wrap()
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0),
                            ),
                    )
                    .child(text(body).font(BODY).color(p.muted).wrap().w_full()),
            )
            .child(
                row()
                    .key("goal-overflow-footer")
                    .w_full()
                    .padding(16.0)
                    .gap(8.0)
                    .child(spacer())
                    .child(edit)
                    .child(send),
            ),
    )
}

/// The centered Enter confirmation: send the objective as a regular prompt, or keep editing.
pub(crate) fn confirm(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(card) = confirm_card(s, p) else { return Vec::new() };
    sized_modal(
        "goal-overflow-dialog",
        p,
        DialogSize::Normal,
        Fit::Content,
        dialog_window(cx, s.effective_zoom()),
        card,
    )
}

/// Storybook still of the confirmation over its composer (the standalone stage has no overlay
/// dispatcher, so it centres the same card itself).
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) fn confirm_stage(s: &App, p: &Pal) -> Vec<El> {
    let Some(card) = confirm_card(s, p) else { return Vec::new() };
    let [win_w, win_h] = rune::memo::layout_size("zoom").unwrap_or([1280.0, 820.0]);
    let bleed = 24.0;
    let scrim = el()
        .key("goal-confirm-story-scrim")
        .pin(Some(-bleed), Some(-bleed), Some(-bleed), Some(-bleed))
        .fill(p.scrim);
    let layer = col()
        .key("goal-confirm-story-layer")
        .pin(Some(-bleed), Some(-bleed), Some(-bleed), Some(-bleed))
        .center()
        .child(opencode_ui::widgets::sized(card, DialogSize::Normal, Fit::Content, [win_w, win_h]));
    vec![scrim, layer]
}

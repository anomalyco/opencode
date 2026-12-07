//! Composer-mode question header and fold controls (`session-question-dock-classic.tsx`
//! `minimize`/`restore`/`foldFromHeader`, `question-answer-composer.css:283-412`, `opencode#68559`):
//! clicking the header folds and unfolds the card, hovering tints the header while stepping back
//! the active answer highlight, open single-question docks reveal a fold chevron on hover (and
//! multi-question docks swap it in on keyboard focus only), and folded docks show a Restore button
//! beside Dismiss while progress dashes still switch questions without unfolding.

use std::f32::consts::PI;

use rune::{Anim, Curve, Easing, El, Tx, col, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::classic::{FOLD, progress};
use super::*;
use crate::focus::FocusExt;
use crate::palette::Pal;

fn tint_ease() -> Anim {
    Anim::new(Curve::tween(0.12, Easing::EASE_OUT))
}

/// Whether the composer-mode header currently reads as hovered (away from dashes and Dismiss),
/// tinting the header and stepping back the keyboard-highlighted answer row.
pub(super) fn header_tint<S: DockHost>(s: &S, live: bool) -> bool {
    let d = s.dock();
    live && d.header_hovered && !d.header_actions_hovered
}

/// Folds the composer-mode question dock down to its header and moves focus to the Restore button
/// (`session-question-dock-classic.tsx:813-827`, `opencode#68559`).
pub(super) fn minimize<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx) {
    if busy(s, f) || s.dock().minimized {
        return;
    }
    let (tab, _) = place(s, f);
    stop_typing(s, f, tab);
    let keyboard = s.dock().keyboard;
    let d = dock(s, f);
    d.minimized = true;
    d.header_hovered = false;
    d.header_actions_hovered = false;
    d.fold_focused = false;
    tx.animated();
    tx.motion_curve(FOLD);
    tx.follow_edge();
    tx.focus("q-minimize", keyboard);
}

/// Unfolds the composer-mode question dock and lands focus back on the answers or custom field
/// (`session-question-dock-classic.tsx:829-835`, `opencode#68559`).
pub(super) fn restore<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx) {
    if busy(s, f) || !s.dock().minimized {
        return;
    }
    let (tab, _) = place(s, f);
    let d = dock(s, f);
    d.minimized = false;
    d.header_hovered = false;
    d.header_actions_hovered = false;
    d.fold_focused = false;
    tx.animated();
    tx.motion_curve(FOLD);
    tx.follow_edge();
    super::composer::land(s, f, tab, tx);
}

/// Clicking the header away from its actions folds and unfolds the question unless the user is
/// selecting question text (`foldFromHeader`, `session-question-dock-classic.tsx:841-853`).
fn fold_from_header<S: DockHost>(s: &mut S, tx: &mut Tx) {
    if tx.text_selection().is_some() {
        return;
    }
    let Some(f) = asking(s) else { return };
    dock(s, &f).keyboard = false;
    if s.dock().minimized {
        restore(s, &f, tx);
    } else {
        minimize(s, &f, tx);
    }
}

fn dismiss_button<S: DockHost>(p: &Pal, live: bool, track_action_hover: bool) -> El {
    let dismiss_label = opencode_i18n::t!("ui.common.dismiss");
    let btn = el()
        .key("q-dismiss")
        .role("button")
        .label(dismiss_label)
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .child(icon(&ic::CLOSE, 16.0).color(p.icon_muted));
    if !live {
        return btn.opacity(0.5).disabled(true).focusable(false);
    }
    let btn = btn
        .focus_default(p)
        .help(dismiss_label)
        .help_keys([opencode_i18n::t!("common.key.esc")])
        .help_above()
        .hover(p.hover)
        .press(p.pressed)
        .on_press_tx(|s: &mut S, tx: &mut Tx| {
            if let Some(f) = asking(s) {
                dismiss(s, &f, tx);
            }
        });
    if track_action_hover {
        btn.on_hover_change(|s: &mut S, inside: bool, tx: &mut Tx| {
            tx.instant();
            if let Some(f) = asking(s) {
                dock(s, &f).header_actions_hovered = inside;
            }
        })
    } else {
        btn
    }
}

/// Open fold button (`question-fold-toggle`): 24x24 muted chevron; visible on header hover when
/// there are no progress dashes, and on keyboard focus everywhere (`question-answer-composer.css:320-355`).
fn open_fold_button<S: DockHost>(p: &Pal, live: bool, shown: bool) -> El {
    let label = opencode_i18n::t!("session.question.minimize");
    let btn = el()
        .key("q-minimize")
        .role("button")
        .label(label)
        .expanded(true)
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .opacity(if shown { 1.0 } else { 0.0 })
        .opacity_motion(tint_ease())
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted));
    if !live {
        return btn.disabled(true).focusable(false);
    }
    btn.focus_default(p)
        .on_focus_change(|s: &mut S, focused: bool, tx: &mut Tx| {
            tx.instant();
            if let Some(f) = asking(s) {
                dock(s, &f).fold_focused = focused && tx.focus_visible();
            }
        })
        .on_press_tx(|s: &mut S, tx: &mut Tx| {
            let Some(f) = asking(s) else { return };
            dock(s, &f).keyboard = tx.focus_visible();
            minimize(s, &f, tx);
        })
}

/// Folded restore button beside Dismiss (`session-question-dock-classic.tsx:1019-1035`): visible
/// ghost icon button with an inverted chevron and "Restore question" tooltip.
fn restore_button<S: DockHost>(p: &Pal, live: bool) -> El {
    let label = opencode_i18n::t!("session.question.restore");
    let btn = el()
        .key("q-minimize")
        .role("button")
        .label(label)
        .expanded(false)
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted).rotate(PI));
    if !live {
        return btn.opacity(0.5).disabled(true).focusable(false);
    }
    btn.focus_default(p)
        .help(label)
        .help_above()
        .hover(p.hover)
        .press(p.pressed)
        .on_press_tx(|s: &mut S, tx: &mut Tx| {
            let Some(f) = asking(s) else { return };
            dock(s, &f).keyboard = tx.focus_visible();
            restore(s, &f, tx);
        })
}

pub(super) fn header<S: DockHost>(s: &S, p: &Pal, f: &Form, tab: usize, details: El, minimized: bool, live: bool) -> El {
    let total = f.fields.len();
    let tint = header_tint(s, live);
    let fold_focused = s.dock().fold_focused;
    let single_open = !minimized && total == 1;

    let mut actions = row().key("q-header-actions").mr(-3.0).gap(8.0).center_y().hit();
    if minimized {
        actions = actions
            .children((total > 1).then(|| progress(s, p, f, tab, live)))
            .child(restore_button::<S>(p, live))
            .child(dismiss_button::<S>(p, live, false));
    } else if total > 1 {
        let mut fold_overlay = row()
            .key("q-fold-overlay")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .justify_end()
            .center_y()
            .child(open_fold_button::<S>(p, live, fold_focused));
        if fold_focused {
            fold_overlay = fold_overlay.raise();
        }
        // Progress sits after the hidden fold button so dashes catch all pointer hovers/clicks;
        // keyboard focus on `q-minimize` raises the chevron and hides the dashes.
        let swap = el()
            .key("q-fold-swap")
            .min_h(24.0)
            .child(fold_overlay)
            .child(progress(s, p, f, tab, live).opacity(if fold_focused { 0.0 } else { 1.0 }));
        actions = actions.child(swap).child(dismiss_button::<S>(p, live, false));
    } else {
        actions = actions
            .child(open_fold_button::<S>(p, live, tint || fold_focused))
            .child(dismiss_button::<S>(p, live, true));
    }
    if live && !single_open {
        actions = actions.on_hover_change(|s: &mut S, inside: bool, tx: &mut Tx| {
            tx.instant();
            if let Some(f) = asking(s) {
                dock(s, &f).header_actions_hovered = inside;
            }
        });
    }

    // No `w_full`: letting the parent column stretch across `ml(-10) mr(-6)` widens the tint
    // box to match CSS `inset-inline: -10px -6px` while keeping text and actions aligned.
    let v_pad = if minimized { 4.0 } else { 2.0 };
    let header_row = row()
        .key("q-header")
        .ml(-10.0)
        .mr(-6.0)
        .pl(10.0)
        .pr(6.0)
        .my(-v_pad)
        .py(v_pad)
        .gap(12.0)
        .items_start()
        .child(
            el().key("q-header-tint")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radius(8.0)
                .fill(p.layer1)
                .opacity(if tint { 1.0 } else { 0.0 })
                .opacity_motion(tint_ease()),
        )
        .child(col().key("q-details-wrap").grow(1.0).shrink().min_w(0.0).child(details))
        .child(actions);

    if live {
        header_row
            .on_hover_change(|s: &mut S, inside: bool, tx: &mut Tx| {
                tx.instant();
                if let Some(f) = asking(s) {
                    let d = dock(s, &f);
                    d.header_hovered = inside;
                    if !inside {
                        d.header_actions_hovered = false;
                    }
                }
            })
            .on_press_tx(fold_from_header::<S>)
            .focusable(false)
            .no_focus_ring()
    } else {
        header_row
    }
}

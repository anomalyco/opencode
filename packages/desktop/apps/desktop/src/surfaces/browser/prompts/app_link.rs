//! Native Rune UI for the 500 ms guarded app-scheme link review bar matching official
//! `origin/dev` `b9a60d9d` (`packages/gui-plugins/src/browser/{refusal-bar.tsx,notice-actions.ts}`):
//!
//! - Drawn natively by the host above the built-in browser panel (`plugin_host/ui/panels.rs`),
//!   with `.on_press` wired directly to `App::confirm_app_link_review` (never hover, never
//!   scripted, never reachable from plugins or MCP tools).
//! - Live `fits()` check (`refusal-bar.tsx:18-61`): compares the wrapped target text rect against
//!   the `max_h(80.0)` target viewport box (`on_drawn_layout_tx`); whenever any part of the URL is
//!   clipped (or the 60 s token TTL expires), the action downgrades to Copy-only.
//! - 500 ms activation delay (`refusal-bar.tsx:63`) starts ONLY once the bar is visible and
//!   stationary in the focused window (and restarts if `fits()` transitions).

use browser_policy::{AppSchemeAction, AppSchemeSource};
use opencode_i18n::t;
use rune::time::Instant;
use rune::{Direction, El, Family, TextStyle, Tx, col, icon, row, text};
use rune_kit::{ButtonVariant, ControlSize};
use rune_theme_opencode::icons as ic;

use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::UI_SMALL;

use super::super::host::BrowserSurfaceHost;
use super::super::links::{
    confirm_app_link_review, dismiss_app_link_review, note_app_link_pointer,
    observe_app_link_review_layout, observe_app_link_target_box, observe_app_link_target_text,
};
use super::super::openers::{browser_panel_shows, browser_tab_owner};

const MONO_SMALL: TextStyle = TextStyle::new(12.0, 400.0).family(Family::Mono).lh(16.0);
/// Matches official `refusal-bar.tsx:92` `max-h-20` (80 px = 5 lines at 16 px line height).
const TARGET_MAX_H: f32 = 80.0;

/// Renders the active app-link review bar for browser tab `tab_id` when the window is focused and
/// the tab is owned by the active session.
pub fn app_link_review_bar<H: BrowserSurfaceHost + 'static>(s: &H, p: &Pal, tab_id: u64) -> Option<El> {
    if s.window_blurred() || !browser_tab_owner(s, tab_id).is_some_and(|(srv, owner)| browser_panel_shows(s, srv, owner)) {
        return None;
    }
    let review = s.browser().active_app_reviews.borrow().get(&tab_id)?.clone();
    let k = &kit(p);
    let origin = match review.source {
        AppSchemeSource::Conversation => t!("plugin.browser.notice.conversation"),
        AppSchemeSource::Page => t!("plugin.browser.notice.page"),
    };
    let effective_open = matches!(review.action, AppSchemeAction::Open | AppSchemeAction::Mail)
        && review.target_fits
        && Instant::now() < review.expires_at;
    let action_label = if effective_open {
        t!("common.open")
    } else {
        t!("rune.browser.menu.copyLink")
    };

    let win_rect = rune::memo::layout_with("zoom", |r| r);
    let confirm_token = review.token.clone();
    let confirm_down_token = review.token.clone();
    let action_btn = opencode_ui::widgets::button(action_label, ButtonVariant::Neutral)
        .control_size(ControlSize::Regular)
        .on_press(move |app: &mut H, tx: &mut Tx| {
            confirm_app_link_review(app, &confirm_token, tx);
        })
        .build(k)
        .on_drag(move |app: &mut H, d: &mut rune::Drag, tx: &mut Tx| {
            note_app_link_pointer(app, &confirm_down_token, true, d.phase, d.cancelled(), tx);
        })
        .key("browser-refusal-action");

    let dismiss_token = review.token.clone();
    let dismiss_down_token = review.token.clone();
    let dismiss_btn = row()
        .key("browser-refusal-dismiss")
        .role("button")
        .label(t!("common.close"))
        .focusable(true)
        .w(24.0)
        .h(24.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .on_drag(move |app: &mut H, d: &mut rune::Drag, tx: &mut Tx| {
            note_app_link_pointer(app, &dismiss_down_token, false, d.phase, d.cancelled(), tx);
        })
        .on_press(move |app: &mut H, tx: &mut Tx| {
            dismiss_app_link_review(app, &dismiss_token, tx);
        })
        .child(icon(&ic::CLOSE, 14.0).color(p.icon_muted));

    let header = col()
        .role("status")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(text(origin).font(UI_SMALL).color(p.text).wrap())
        .child(text(t!("plugin.browser.refused.scheme")).font(UI_SMALL).color(p.text).wrap());

    let top = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(header)
        .child(action_btn)
        .child(dismiss_btn);

    let text_token = review.token.clone();
    let target_text = text(review.url.clone())
        .key("browser-refusal-target-text")
        .dir(Direction::Ltr)
        .font(MONO_SMALL)
        .color(p.muted)
        .wrap_anywhere()
        .on_drawn_layout_tx(move |app: &mut H, rect, tx| {
            observe_app_link_target_text(app, &text_token, rect, tx);
        });

    let box_token = review.token.clone();
    let target_box = col()
        .key("browser-refusal-target")
        .w_full()
        .max_h(TARGET_MAX_H)
        .on_drawn_layout_tx(move |app: &mut H, rect, tx| {
            observe_app_link_target_box(app, &box_token, rect, win_rect, tx);
        })
        .child(opencode_ui::scroller::scroller("browser-refusal-target-scroll").build::<H>(
            p,
            col().w_full().max_h(TARGET_MAX_H),
            target_text,
        ));

    let content = col()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(4.0)
        .fill(p.layer1)
        .child(top)
        .child(target_box);

    let layout_token = review.token;
    Some(
        col()
            .key("browser-refusal")
            .w_full()
            .on_drawn_layout_tx(move |app: &mut H, rect, tx| {
                observe_app_link_review_layout(app, &layout_token, rect, tx);
            })
            .child(content)
            .child(col().w_full().h(1.0).fill(p.border_muted)),
    )
}

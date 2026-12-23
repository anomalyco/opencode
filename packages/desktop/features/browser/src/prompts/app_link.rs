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
use rune::{Direction, El, Family, TextStyle, col, icon, row, text};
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

mod ops {
    use opencode_ui::palette::Pal;
    use rune::{El, Tx, col};
    use rune_kit::{ButtonVariant, ControlSize};

    use super::{
        BrowserSurfaceHost, TARGET_MAX_H, confirm_app_link_review, dismiss_app_link_review,
        note_app_link_pointer, observe_app_link_review_layout, observe_app_link_target_box,
        observe_app_link_target_text,
    };

    pub(super) trait AppLinkOps: 'static {
        fn action_btn(&self, k: &rune_kit::Kit, label: &str, token: String) -> El;
        fn wire_dismiss(&self, btn: El, token: String) -> El;
        fn wire_target_text(&self, txt: El, token: String) -> El;
        fn wire_target_box(&self, box_el: El, token: String, win_rect: Option<[f32; 4]>) -> El;
        fn target_scroller(&self, p: &Pal, content: El) -> El;
        fn wire_review_layout(&self, root: El, token: String) -> El;
    }

    const _: Option<&dyn AppLinkOps> = None;

    impl<H: BrowserSurfaceHost + 'static> AppLinkOps for H {
        fn action_btn(&self, k: &rune_kit::Kit, label: &str, token: String) -> El {
            let down_token = token.clone();
            opencode_ui::widgets::button(label, ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .on_press(move |app: &mut H, tx: &mut Tx| {
                    confirm_app_link_review(app, &token, tx);
                })
                .build(k)
                .on_drag(move |app: &mut H, d: &mut rune::Drag, tx: &mut Tx| {
                    note_app_link_pointer(app, &down_token, true, d.phase, d.cancelled(), tx);
                })
                .key("browser-refusal-action")
        }
        fn wire_dismiss(&self, btn: El, token: String) -> El {
            let down_token = token.clone();
            btn.on_drag(move |app: &mut H, d: &mut rune::Drag, tx: &mut Tx| {
                note_app_link_pointer(app, &down_token, false, d.phase, d.cancelled(), tx);
            })
            .on_press(move |app: &mut H, tx: &mut Tx| {
                dismiss_app_link_review(app, &token, tx);
            })
        }
        fn wire_target_text(&self, txt: El, token: String) -> El {
            txt.on_drawn_layout_tx(move |app: &mut H, rect, tx| {
                observe_app_link_target_text(app, &token, rect, tx);
            })
        }
        fn wire_target_box(&self, box_el: El, token: String, win_rect: Option<[f32; 4]>) -> El {
            box_el.on_drawn_layout_tx(move |app: &mut H, rect, tx| {
                observe_app_link_target_box(app, &token, rect, win_rect, tx);
            })
        }
        fn target_scroller(&self, p: &Pal, content: El) -> El {
            opencode_ui::scroller::scroller("browser-refusal-target-scroll").build::<H>(
                p,
                col().w_full().max_h(TARGET_MAX_H),
                content,
            )
        }
        fn wire_review_layout(&self, root: El, token: String) -> El {
            root.on_drawn_layout_tx(move |app: &mut H, rect, tx| {
                observe_app_link_review_layout(app, &token, rect, tx);
            })
        }
    }
}

/// Renders the active app-link review bar for browser tab `tab_id` when the window is focused and
/// the tab is owned by the active session.
#[inline]
pub fn app_link_review_bar<H: BrowserSurfaceHost + 'static>(s: &H, p: &Pal, tab_id: u64) -> Option<El> {
    app_link_review_bar_inner(s, s, p, tab_id)
}

#[inline(never)]
fn app_link_review_bar_inner(s: &dyn BrowserSurfaceHost, ops: &dyn ops::AppLinkOps, p: &Pal, tab_id: u64) -> Option<El> {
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
    let action_btn = ops.action_btn(k, action_label, review.token.clone());

    let dismiss_btn = ops
        .wire_dismiss(
            row()
                .key("browser-refusal-dismiss")
                .role("button")
                .label(t!("common.close"))
                .focusable(true)
                .w(24.0)
                .h(24.0)
                .center()
                .radius(4.0)
                .hover(p.hover),
            review.token.clone(),
        )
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

    let target_text = ops.wire_target_text(
        text(review.url.clone())
            .key("browser-refusal-target-text")
            .dir(Direction::Ltr)
            .font(MONO_SMALL)
            .color(p.muted)
            .wrap_anywhere(),
        review.token.clone(),
    );

    let target_box = ops
        .wire_target_box(
            col().key("browser-refusal-target").w_full().max_h(TARGET_MAX_H),
            review.token.clone(),
            win_rect,
        )
        .child(ops.target_scroller(p, target_text));

    let content = col()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(4.0)
        .fill(p.layer1)
        .child(top)
        .child(target_box);

    Some(
        ops.wire_review_layout(col().key("browser-refusal").w_full(), review.token)
            .child(content)
            .child(col().w_full().h(1.0).fill(p.border_muted)),
    )
}

//! View rendering for the OpenCode Go usage-limit & subscription-standing composer tray.

use opencode_i18n::t;
use opencode_kit::model::{GoActionKind, GoProduct, GoWindow};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_MED, dock_w};
use rune::{El, LocalTime, Span, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::composer::submit_surface;
use session_view::turn_errors::{date_time, month_day, short_time};

use crate::pickers::PickerHost as _;
use crate::App;

use super::{Event, GO_LIMIT, GoNext, GoNextKind, LapsedBody, State, choose_go, dispatch, free_model_key, has_free_model};

/// How far the tray tucks under the composer card (`-mb-3`, `go-limit-tray.tsx:219`).
const TUCK: f32 = 12.0;
/// `min-w-[min(100%,18rem)]` (`go-limit-tray.tsx:227`): 18 rem = 288 pt on desktop widths.
const WRAP_MIN_W: f32 = 288.0;

fn switch_to_free(s: &mut App, tx: &mut Tx) {
    let Some(key) = free_model_key(s) else { return };
    s.apply_selection_for(crate::pickers::Kind::Model, &key);
    dispatch(s, Event::Dismiss);
    tx.instant();
}

fn format_reset(reset_at: Option<i64>, now_ms: i64) -> Option<String> {
    let at = reset_at?;
    let (t, today) = (LocalTime::at(at), LocalTime::at(now_ms));
    let same_day = (t.year, t.month, t.day) == (today.year, today.month, today.day)
        && at - now_ms < 86_400_000;
    let formatted = if same_day { short_time(t) } else { date_time(t) };
    Some(t!("session.goLimit.reset", time = formatted))
}

fn window_label(window: GoWindow) -> &'static str {
    match window {
        GoWindow::FiveHour => t!("session.goLimit.window.fiveHour"),
        GoWindow::Weekly => t!("session.goLimit.window.weekly"),
        GoWindow::Monthly => t!("session.goLimit.window.monthly"),
    }
}

fn action_label(kind: GoActionKind, product: GoProduct) -> String {
    let product = product.plan_name();
    match kind {
        GoActionKind::Renew => t!("session.goAction.renew", product = product),
        GoActionKind::Pay => t!("session.goAction.pay").to_owned(),
        GoActionKind::UpdatePayment => t!("session.goAction.updatePayment").to_owned(),
        GoActionKind::Resume => t!("session.goAction.resume", product = product),
        GoActionKind::ExtraUsage => t!("session.goAction.extraUsage").to_owned(),
        GoActionKind::Upgrade => t!("session.goAction.upgrade").to_owned(),
        GoActionKind::AddBalance => t!("session.goAction.addBalance").to_owned(),
    }
}

fn next_title_and_body(next: &GoNext) -> (String, Option<String>) {
    // Titles name OpenCode, as the TUI's notices do; action labels keep short `Go` / `Go Plus` / `Go Teams`.
    let plan = next.product.opencode_name();
    match next.kind {
        GoNextKind::EmptyBalance { go_balance, admin_only } => {
            let title = if go_balance {
                t!("session.goBalance.goTitle")
            } else {
                t!("session.goBalance.title")
            }
            .to_owned();
            let mut parts = Vec::with_capacity(2);
            if go_balance {
                parts.push(t!("session.goBalance.empty"));
            }
            if admin_only {
                parts.push(t!("session.goBalance.ownerOrAdmin"));
            }
            let body = (!parts.is_empty()).then(|| parts.join(" "));
            (title, body)
        }
        GoNextKind::Limit { window, admin_only } => {
            let title = match window {
                Some(w) => t!("session.goLimit.titleWindow", product = plan, name = window_label(w)),
                None => t!("session.goLimit.title").to_owned(),
            };
            let body = admin_only.then(|| t!("session.goLimit.ownerOrAdmin").to_owned());
            (title, body)
        }
        GoNextKind::AccessEnded => (
            t!("session.goAccess.ended", product = plan),
            Some(t!("session.goAccess.unchanged").to_owned()),
        ),
        GoNextKind::AccessLapsed { body_kind } => {
            let body = match body_kind {
                LapsedBody::Pay => Some(t!("session.goAccess.lapsedPay").to_owned()),
                LapsedBody::UpdatePayment => Some(t!("session.goAccess.lapsedUpdatePayment").to_owned()),
                LapsedBody::None => None,
            };
            (t!("session.goAccess.lapsed", product = plan), body)
        }
        GoNextKind::AccessPaused { resumes_at } => match resumes_at {
            Some(at) => (
                t!("session.goAccess.paused", product = plan, date = month_day(LocalTime::at(at))),
                Some(t!("session.goAccess.pausedBody").to_owned()),
            ),
            None => (t!("session.goAccess.pausedUndated", product = plan), None),
        },
        GoNextKind::GoActive => (
            t!("session.goActive.title").to_owned(),
            Some(t!("session.goActive.body").to_owned()),
        ),
    }
}

fn small_button(p: &Pal, key: String, label: String, contrast: bool) -> El {
    let base = row()
        .key(key)
        .role("button")
        .label(label.clone())
        .h(24.0)
        .px(if contrast { 8.0 } else { 6.0 })
        .center()
        .radius(4.0);
    let (styled, color) = if contrast {
        (submit_surface(base, p, true), p.q.submit_text)
    } else {
        (base.hover(p.hover).press(p.pressed), p.faint)
    };
    styled.focus_inset(p).child(text(label).font(UI_MED.features("\"tnum\"")).color(color))
}

/// Renders `SessionGoLimitTray` (`go-limit-tray.tsx:274-345`) when active for `session_id`.
pub(crate) fn tray(s: &App, p: &Pal, session_id: &str) -> Option<El> {
    let State::Shown(shown) = &s.kernel.slots.get(&GO_LIMIT).state else { return None };
    let server = match &*s.route {
        crate::Route::Session { server, id } if id == session_id => server,
        _ => crate::servers::runtime::active(s),
    };
    if !shown.matches_session(server, session_id) {
        return None;
    }
    let current = &shown.limit;
    let go_active = current.is_go_active();
    let has_free = !go_active && has_free_model(s);
    let reset = format_reset(current.reset_at, s.now_minute_ms());

    let link_btn = |key: String, label: String, url: String, contrast: bool| {
        small_button(p, key, label, contrast).on_press(move |_: &mut App, tx: &mut Tx| {
            crate::open_in::open_external(tx, &url);
        })
    };
    let mut action_els: Vec<El> = Vec::new();
    if go_active {
        action_els.push(
            small_button(p, "session-go-active-choose".to_owned(), t!("session.goActive.choose").to_owned(), true)
                .on_press(choose_go),
        );
    } else {
        let has_recovery = match &current.next {
            Some(next) => !next.actions.is_empty(),
            None => true,
        };
        match &current.next {
            Some(next) => {
                for (index, action) in next.actions.iter().enumerate() {
                    let label = action_label(action.kind, next.product);
                    action_els.push(link_btn(format!("session-go-next-{index}"), label, action.url.clone(), index == 0));
                }
            }
            None => {
                action_els.push(link_btn("session-go-limit-extra-usage".to_owned(), t!("session.goAction.extraUsage").to_owned(), current.link.clone(), true));
            }
        }
        if has_free {
            let label = t!("session.goLimit.switchFree").to_owned();
            action_els.push(
                small_button(p, "session-go-limit-free".to_owned(), label, !has_recovery).on_press(switch_to_free),
            );
        }
    }
    let dismiss = row()
        .key("session-go-limit-dismiss")
        .role("button")
        .label_static(t!("common.dismiss"))
        .size(24.0, 24.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(|s: &mut App, tx: &mut Tx| {
            dispatch(s, Event::Dismiss);
            tx.instant();
        })
        .child(icon(&ic::CLOSE, 14.0).color(p.icon_muted));
    action_els.push(dismiss);

    let mut actions = row().key("session-go-limit-actions").center_y().gap(4.0).children(action_els);
    if current.next.is_some() {
        actions = actions.flex_wrap().justify_end();
    }

    let base = row()
        .key("session-go-limit-tray")
        .role("status")
        .w_full()
        .max_w(dock_w())
        .pl(12.0)
        .pr(6.0)
        .pt(6.0)
        .radius(10.0);
    let frame = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base.mb(6.0).pb(6.0), opencode_ui::glass::GlassTier::Composer)
    } else {
        base.mb(-TUCK)
            .pb(TUCK + 6.0)
            .fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border))
    }
    .center_y();

    let el = match &current.next {
        Some(next) => {
            let (title, body) = next_title_and_body(next);
            let mut detail_parts = Vec::with_capacity(2);
            if let Some(reset) = reset {
                detail_parts.push(reset);
            }
            if let Some(body) = body {
                detail_parts.push(body);
            }
            let detail = (!detail_parts.is_empty()).then(|| detail_parts.join(" "));
            let message = col()
                .key("session-go-limit-message")
                .grow(1.0)
                .shrink()
                .min_w(WRAP_MIN_W.min((opencode_ui::style::content_w() - 18.0).max(0.0)))
                .child(text(title.clone()).key("title").font(UI_MED.features("\"tnum\"")).color(p.text).wrap().w_full())
                .children(detail.as_ref().map(|d| {
                    text(d.clone()).key("body").font(UI.features("\"tnum\"")).color(p.muted).wrap().w_full()
                }));
            let a11y = match detail {
                Some(d) => format!("{title} {d}"),
                None => title,
            };
            frame
                .label(a11y)
                .flex_wrap()
                .gaps(4.0, 10.0)
                .justify_end()
                .child(message)
                .child(actions)
        }
        None => {
            let title = match current.name.as_deref().filter(|n| !n.is_empty()) {
                Some(name) => t!("session.goLimit.titleNamed", name = name),
                None => t!("session.goLimit.title").to_owned(),
            };
            let full = match reset {
                Some(reset) => format!("{title} {reset}"),
                None => title.clone(),
            };
            let message = text(full.clone())
                .key("session-go-limit-message")
                .font(UI.features("\"tnum\""))
                .color(p.muted)
                .spans(vec![Span::new(0, title.len()).weight(530.0).color(p.text)])
                .truncate_fade()
                .grow(1.0)
                .shrink()
                .min_w(0.0);
            frame.label(full).gap(10.0).child(message).child(actions)
        }
    };
    Some(el)
}

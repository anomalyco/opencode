//! Free limit reached panel (`packages/app/src/session/composer/free-limit-panel.tsx`,
//! `anomalyco/opencode#63531`).
//!
//! A `provider.free-limit` refusal from any session shows this panel over the composer until
//! dismissed, the next send, or a paid provider is connected. OpenCode Console jitters a free-tier
//! refusal's `retry-after` on purpose, so it is no reset time: the panel names none, persists
//! nothing and never locks the composer.

use opencode_ui::focus::FocusExt;

use opencode_i18n::t;
use opencode_kernel::{AppOverlays, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::style::{UI, UI_MED, dock_w};
use opencode_ui::widgets::{
    BODY, DialogKind, DialogSize, Fit, OPENCODE_LOGO, button, dialog_card, dialog_window, sized_modal,
};
use rune::{Cx, El, Key, KeyEvent, Tx, col, el, hairline, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;
use serde_json::Value;
use session_view::composer::{RADIUS, composer_fill, submit_surface};

use crate::connect::ConnectHost as _;
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

const GO_URL: &str = "https://opencode.ai/go?utm_source=opencode-desktop&utm_medium=app&utm_campaign=free-limit";
const GO_DIALOG_OVERLAY_ID: &str = "free_limit.go_dialog";
/// `MAX_RETRY_AFTER_MS` (`usage-exceeded-dialogs.tsx:21`): 45 days.
const MAX_RETRY_AFTER_MS: i64 = 45 * 86_400_000;

pub(crate) static FREE_LIMIT: Slot<FreeLimit> = Slot::new();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GoDialog {
    #[default]
    Closed,
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoDialogEvent {
    Open,
    Close,
    Continue { connected: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoDialogEffect {
    None,
    Opened,
    Closed,
    OpenCheckout { sign_in: bool },
}

fn step_go_dialog(state: &mut GoDialog, event: GoDialogEvent) -> GoDialogEffect {
    match (*state, event) {
        (GoDialog::Closed, GoDialogEvent::Open) => {
            *state = GoDialog::Open;
            GoDialogEffect::Opened
        }
        (GoDialog::Open, GoDialogEvent::Close) => {
            *state = GoDialog::Closed;
            GoDialogEffect::Closed
        }
        (GoDialog::Open, GoDialogEvent::Continue { connected }) => {
            *state = GoDialog::Closed;
            GoDialogEffect::OpenCheckout { sign_in: !connected }
        }
        (GoDialog::Open, GoDialogEvent::Open)
        | (GoDialog::Closed, GoDialogEvent::Close | GoDialogEvent::Continue { .. }) => GoDialogEffect::None,
    }
}

#[derive(Debug, Default)]
pub struct FreeLimit {
    /// Servers where a `provider.free-limit` refusal is currently shown.
    hit: Vec<ServerKey>,
    /// OpenCode Go explanation dialog shown before opening checkout.
    dialog: GoDialog,
}

impl FreeLimit {
    fn has(&self, server: &ServerKey) -> bool {
        self.hit.iter().any(|k| same_peer_key(k, server))
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) fn any(&self) -> bool {
        !self.hit.is_empty()
    }
}

/// When a Go usage limit resets (`usage-exceeded-dialogs.tsx:26-41`), or `None` when
/// `retry_after_ms` is missing or out of `[0, 45 days]`.
pub fn limit_reset_at(created_ms: i64, retry_after_ms: Option<i64>) -> Option<i64> {
    let delay = retry_after_ms?;
    if created_ms <= 0 || !(0..=MAX_RETRY_AFTER_MS).contains(&delay) {
        return None;
    }
    created_ms.checked_add(delay)
}

/// Records a `provider.free-limit` step failure from any session (`free-limit-panel.tsx:28-34`).
pub(crate) fn on_step_failed(s: &mut App, data: &Value) -> bool {
    if data["error"]["type"].as_str() != Some("provider.free-limit") {
        return false;
    }
    let server = s.checkout.active_untracked();
    if s.kernel.slots.untracked(&FREE_LIMIT).has(server) {
        return false;
    }
    let server = server.clone();
    s.kernel.slots.get_mut(&FREE_LIMIT).hit.push(server);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::location_missing::split::lazy::maybe_schedule_background_load(s);
    true
}

/// Hides the panel once the user sends again.
pub(crate) fn on_send(s: &mut App) {
    let server = s.checkout.active_untracked().clone();
    forget_server(s, &server);
}

/// Dismisses the panel for the active session's server until a new refusal arrives.
pub(crate) fn dismiss(s: &mut App) {
    let server = match &*s.route {
        Route::Session { server, .. } => server.clone(),
        _ => s.checkout.active_untracked().clone(),
    };
    forget_server(s, &server);
}

/// Clears any recorded free-limit refusal for `server` (or an aliased peer).
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
    if !app.kernel.slots.try_untracked(&FREE_LIMIT).is_some_and(|f| f.has(server)) {
        return;
    }
    let hit = &mut app.kernel.slots.get_mut(&FREE_LIMIT).hit;
    hit.retain(|k| !same_peer_key(k, server));
    if hit.is_empty() {
        *hit = Vec::new();
    }
}

/// Whether the panel shows over a session's composer (`region.tsx:613-620`).
pub(crate) fn shown(s: &App) -> bool {
    let Route::Session { server, .. } = &*s.route else {
        return false;
    };
    let active = !s.dock_shown()
        && s.kernel.slots.get(&FREE_LIMIT).has(server)
        && !s.composer_ext.pickers.has_paid_provider();
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if active {
        crate::location_missing::split::lazy::ensure_free_limit_loading(s);
    }
    active
}

/// `SessionFreeLimitPanel` (`free-limit-panel.tsx:93-132`), shown over the composer while `shown`.
pub(crate) fn panel(p: &Pal) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (crate::location_missing::split::eager_module().free_limit_panel)(p)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::location_missing::split::lazy::render_free_limit_panel(p)
}

pub(crate) fn panel_ready(p: &Pal) -> El {
    let subscribe_label = t!("rune.session.freeLimit.subscribe");
    let connect_label = t!("session.freeLimit.connect");

    let connect = row()
        .key("session-free-limit-connect")
        .role("button")
        .label_static(connect_label)
        .h(28.0)
        .px(11.0)
        .center()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(|s: &mut App, tx: &mut Tx| s.open_connect(None, false, tx))
        .child(text(connect_label).font(UI_MED.features("\"tnum\"")).color(p.text));

    let subscribe = submit_surface(
        row()
            .key("session-free-limit-subscribe")
            .role("button")
            .label_static(subscribe_label)
            .h(28.0)
            .px(11.0)
            .center()
            .radius(6.0),
        p,
        true,
    )
    .on_press(|s: &mut App, tx: &mut Tx| dispatch_go_dialog(s, GoDialogEvent::Open, tx))
    .child(text(subscribe_label).font(UI_MED.features("\"tnum\"")).color(p.q.submit_text));

    let dismiss = row()
        .key("session-free-limit-dismiss")
        .role("button")
        .label_static(t!("common.dismiss"))
        .size(24.0, 24.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(|s: &mut App, tx: &mut Tx| {
            dismiss(s);
            tx.instant();
        })
        .child(icon(&ic::CLOSE, 14.0).color(p.icon_muted));

    let card = col()
        .key("session-free-limit")
        .role("status")
        .w_full()
        .max_w(460.0)
        .min_w(0.0)
        .shrink()
        .corners([RADIUS; 4]);
    let card = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(card, opencode_ui::glass::GlassTier::Composer)
    } else {
        card.box_shadow(Pal::ring_out(p.bg_base))
            .fill(composer_fill(p))
            .elevate(p.raised)
    };
    let card = card
        .padding(8.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(2.0)
                        .pl(6.0)
                        .pt(4.0)
                        .child(text(t!("session.freeLimit.title")).font(UI_MED).color(p.text))
                        .child(text(t!("session.freeLimit.noReset")).font(UI.features("\"tnum\"")).color(p.muted).wrap()),
                )
                .child(dismiss),
        )
        .child(row().w_full().justify_end().center_y().gap(6.0).child(connect).child(subscribe));

    row().w_full().max_w(dock_w()).justify_end().child(card)
}

fn dialog_open(s: &App) -> bool {
    s.kernel.slots.get(&FREE_LIMIT).dialog == GoDialog::Open
}

fn opencode_connected(s: &App) -> bool {
    let dir = match &*s.route {
        Route::Session { id, .. } => {
            s.session_untracked(id).map(|sess| sess.directory.as_str()).filter(|d| !d.is_empty())
        }
        _ => Some(s.draft_dir()).filter(|d| !d.is_empty()),
    };
    s.integrations(dir)
        .and_then(|list| list.iter().find(|i| i.id == "opencode"))
        .and_then(|i| i.accounts().first().copied())
        .is_some_and(|c| c.status.is_none())
}

fn dispatch_go_dialog(s: &mut App, event: GoDialogEvent, tx: &mut Tx) {
    let effect = step_go_dialog(&mut s.kernel.slots.get_mut(&FREE_LIMIT).dialog, event);
    match effect {
        GoDialogEffect::None => {}
        GoDialogEffect::Opened => {
            let return_focus = tx.focused().map(str::to_owned);
            AppOverlays::on_overlay_opened(s, GO_DIALOG_OVERLAY_ID, return_focus);
            tx.animated();
        }
        GoDialogEffect::Closed => {
            AppOverlays::on_overlay_closed(s, GO_DIALOG_OVERLAY_ID);
            tx.animated();
        }
        GoDialogEffect::OpenCheckout { sign_in } => {
            AppOverlays::on_overlay_closed(s, GO_DIALOG_OVERLAY_ID);
            // Only the native build that owns the opencode:// scheme should offer a return to Desktop.
            let url = if s.console_desktop_return() { format!("{GO_URL}&from=desktop") } else { GO_URL.to_owned() };
            crate::open_in::open_external(tx, &url);
            if sign_in {
                s.open_connect(Some("opencode"), false, tx);
            }
            tx.animated();
        }
    }
}

fn go_dialog_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape && dialog_open(s) {
        dispatch_go_dialog(s, GoDialogEvent::Close, tx);
        return true;
    }
    false
}

fn go_dialog_point(p: &Pal, line: &'static str) -> El {
    row()
        .w_full()
        .gap(10.0)
        .child(el().size(16.0, 20.0).center().child(icon(&ic::CHECK, 14.0).color(p.icon_muted)))
        .child(text(line).font(BODY).color(p.text).wrap().grow(1.0).shrink().min_w(0.0))
}

/// Concise OpenCode Go explanation shown before sending the user to `opencode.ai/go`.
fn go_dialog(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    if !dialog_open(s) {
        return Vec::new();
    }
    let connected = opencode_connected(s);
    let title = t!("usage.section.go");
    let account_line = if connected {
        t!("rune.session.freeLimit.dialog.accountConnected")
    } else {
        t!("rune.session.freeLimit.dialog.accountSignedOut")
    };
    let k = &kit(p);
    let close = dialog_close_button(p, "go-dialog-close")
        .on_press(|s: &mut App, tx: &mut Tx| dispatch_go_dialog(s, GoDialogEvent::Close, tx));
    let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch_go_dialog(s, GoDialogEvent::Close, tx))
        .build(k)
        .key("go-dialog-cancel");
    let continue_btn = button(t!("rune.session.freeLimit.dialog.continue"), ButtonVariant::Submit)
        .on_press(|s: &mut App, tx: &mut Tx| {
            let connected = opencode_connected(s);
            dispatch_go_dialog(s, GoDialogEvent::Continue { connected }, tx);
        })
        .build(k)
        .key("go-dialog-continue")
        .autofocus();

    let header = row()
        .key("go-dialog-header")
        .w_full()
        .px(20.0)
        .pt(18.0)
        .pb(12.0)
        .gap(8.0)
        .center_y()
        .child(icon(&OPENCODE_LOGO, 16.0).color(p.text))
        .child(text(title).font(TITLE).color(p.text).grow(1.0).shrink().min_w(0.0))
        .child(close);

    let points = col()
        .key("go-dialog-points")
        .w_full()
        .gap(8.0)
        .child(go_dialog_point(p, t!("rune.session.freeLimit.dialog.limits")))
        .child(go_dialog_point(p, t!("rune.session.freeLimit.dialog.browser")))
        .child(go_dialog_point(p, account_line));

    let body = col()
        .key("go-dialog-body")
        .w_full()
        .px(20.0)
        .pb(20.0)
        .gap(14.0)
        .child(text(t!("rune.session.freeLimit.dialog.lead")).font(BODY).color(p.muted).wrap().w_full())
        .child(points);

    let footer = row()
        .key("go-dialog-footer")
        .w_full()
        .px(20.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .child(spacer())
        .child(cancel)
        .child(continue_btn);

    let card = dialog_card(p, DialogKind::Form)
        .key("go-dialog-card")
        .label_static(title)
        .clip_soft(0.0)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| dispatch_go_dialog(s, GoDialogEvent::Close, tx))
        .child(header)
        .child(body)
        .child(hairline(p.border).w_full())
        .child(footer);

    sized_modal("go-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

/// Kernel feature registration for the Free Limit Reached panel and OpenCode Go dialog.
pub struct FreeLimitFeature;

impl Feature<App> for FreeLimitFeature {
    fn id(&self) -> &'static str {
        "feature.free_limit"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&FREE_LIMIT);
        builder.register_overlay(
            OverlayRegistration::<App>::new(GO_DIALOG_OVERLAY_ID)
                .with_is_open(dialog_open)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    go_dialog(s, p, cx)
                })
                .with_key(go_dialog_key)
                .with_dismiss(|s, tx| dispatch_go_dialog(s, GoDialogEvent::Close, tx)),
        );
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("composer_undo.waker", super::undo::split::setup_waker);
            builder.add_close("composer_undo.close", super::undo::split::on_close);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn seed_free_limit_scene(s: &mut App) {
    crate::scenes::open_scene(s);
    // Keep only a free OpenCode model so `has_paid_provider()` stays false in the scene.
    s.composer_ext.pickers.catalog.set_provider_order(vec!["opencode".into()]);
    s.composer_ext.pickers.catalog.set_models(vec![
        crate::pickers::Model::new("opencode", "big-pickle", "OpenCode", "Big Pickle")
            .with_free(true)
            .with_tools(true),
    ]);
    let server = s.checkout.active_untracked().clone();
    let slot = s.kernel.slots.get_mut(&FREE_LIMIT);
    if !slot.has(&server) {
        slot.hit.push(server);
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("free-limit", seed_free_limit_scene),
    ("free-limit-go-dialog", |s| {
        seed_free_limit_scene(s);
        let effect = step_go_dialog(&mut s.kernel.slots.get_mut(&FREE_LIMIT).dialog, GoDialogEvent::Open);
        if effect == GoDialogEffect::Opened {
            AppOverlays::on_overlay_opened(s, GO_DIALOG_OVERLAY_ID, None);
        }
    }),
]);

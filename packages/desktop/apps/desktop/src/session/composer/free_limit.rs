//! Free limit reached panel (`packages/app/src/session/composer/free-limit-panel.tsx`,
//! `anomalyco/opencode#63531`).
//!
//! A `provider.free-limit` refusal from any session shows this panel over the composer until
//! dismissed, the next send, or a paid provider is connected. OpenCode Console jitters a free-tier
//! refusal's `retry-after` on purpose, so it is no reset time: the panel names none, persists
//! nothing and never locks the composer.

use opencode_ui::focus::FocusExt;

use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::{UI, UI_MED, dock_w};
use rune::{El, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;
use session_view::composer::{RADIUS, composer_fill, submit_surface};

use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

const GO_URL: &str = "https://opencode.ai/go?utm_source=opencode-desktop&utm_medium=app&utm_campaign=free-limit";
/// `MAX_RETRY_AFTER_MS` (`usage-exceeded-dialogs.tsx:21`): 45 days.
const MAX_RETRY_AFTER_MS: i64 = 45 * 86_400_000;

pub(crate) static FREE_LIMIT: Slot<FreeLimit> = Slot::new();

#[derive(Debug, Default)]
pub struct FreeLimit {
    /// Servers where a `provider.free-limit` refusal is currently shown.
    hit: Vec<ServerKey>,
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
    .on_press(|s: &mut App, tx: &mut Tx| {
        crate::open_in::open_external(tx, GO_URL);
        s.open_connect(Some("opencode"), false, tx);
    })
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

/// Kernel feature registration for the Free Limit Reached panel.
pub struct FreeLimitFeature;

impl Feature<App> for FreeLimitFeature {
    fn id(&self) -> &'static str {
        "feature.free_limit"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&FREE_LIMIT);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("composer_undo.waker", super::undo::split::setup_waker);
            builder.add_close("composer_undo.close", super::undo::split::on_close);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("free-limit", |s| {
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
    }),
]);

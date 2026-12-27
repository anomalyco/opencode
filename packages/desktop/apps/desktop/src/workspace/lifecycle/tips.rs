//! Desktop host adapter for `opencode-feature-tips` (`features/tips`).

// `deny` instead of `forbid`: `disclosure_split`, `html_split`, `media_split`, `table_split`, and
// `tool_details_split` expand `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod disclosure_split;
#[cfg(target_arch = "wasm32")]
mod html_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod media_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod table_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod tool_details_split;

pub use opencode_feature_tips::*;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use rune::Tx;

use crate::App;

static TIPS: Slot<Tips> = Slot::new();

#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(app: &App) -> usize {
    app.kernel.slots.try_untracked(&TIPS).map_or(0, Tips::estimated_bytes)
}

impl TipsHost for App {
    fn tips(&self) -> &Tips {
        self.kernel.slots.get(&TIPS)
    }

    fn tips_untracked(&self) -> &Tips {
        self.kernel.slots.untracked(&TIPS)
    }

    fn tips_mut(&mut self) -> &mut Tips {
        self.kernel.slots.get_mut(&TIPS)
    }

    fn is_connected(&self) -> bool {
        !crate::reconnect::down(self)
    }

    fn is_window_open(&self) -> bool {
        !self.plugins.window_blurred.get() && self.toast.stack.page() == rune_kit::ToastPage::Shown
    }

    fn is_touch_device(&self) -> bool {
        session_view::style::hover_none()
    }

    fn route_key(&self) -> TipRoute {
        let version = rune::Tracked::version(&self.route);
        self.kernel
            .slots
            .untracked(&TIPS)
            .cached_route(version, || {
                TipRoute::from_hash(rune::Tracked::untracked(&self.route))
            })
    }

    fn browse_installed(&self) -> Option<bool> {
        self.mcp_servers("").map(|list| list.iter().any(|m| m.name == "browse"))
    }

    fn sync_mcp(&mut self) {
        App::sync_mcp(self, "");
    }

    fn read_json(&self, ns: &str, key: &str) -> Option<serde_json::Value> {
        crate::storage::json(ns, key)
    }

    fn write_json(&self, ns: &str, key: &str, val: &serde_json::Value) {
        crate::storage::set_json(ns, key, val);
    }

    fn show_tip_toast(&mut self, tip: Tip) -> u64 {
        crate::status_toast::tip(self, tip)
    }

    fn dismiss_toast(&mut self, id: u64) {
        crate::status_toast::dismiss_id(self, id);
    }
}

/// Kernel feature registration for paced one-time tips.
pub struct TipsFeature;

impl Feature<App> for TipsFeature {
    fn id(&self) -> &'static str {
        "feature.tips"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&TIPS);
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        builder.add_setup("workspace_html.eager", |_, _| html_split::install_eager());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            table_split::register(builder);
            builder.add_setup("attachment_media.waker", media_split::setup_waker);
            builder.add_close("attachment_media.close", media_split::on_close);
            builder.add_setup("disclosure_motion.waker", disclosure_split::setup_waker);
            builder.add_close("disclosure_motion.close", disclosure_split::on_close);
            builder.add_setup("popup_menus.waker", crate::popup::split::setup_waker);
            builder.add_setup("tool_details.waker", tool_details_split::setup_waker);
            builder.add_close("tool_details.close", tool_details_split::on_close);
            builder.add_setup("workspace_html.waker", html_split::setup_waker);
            builder.add_close("workspace_html.close", html_split::on_close);
        }
        // Known: reads `reconnect::down` via `is_connected()`.
        builder
            .schedule(crate::tick::stage::REACT_STATUS, "tips.poll", |s, _, tx| poll_system(s, tx))
            .after("reconnect.poll");
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn poll_system(s: &mut App, tx: &mut Tx) -> bool {
    poll(s, tx) | table_split::poll(s, tx)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn poll_system(s: &mut App, tx: &mut Tx) -> bool {
    poll(s, tx)
}

#[cfg(not(target_arch = "wasm32"))]
fn force_scene(s: &mut App, tip: Tip) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    let _ = opencode_feature_tips::force(s, tip);
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("tip-browse", |s| force_scene(s, Tip::Browse)),
    ("tip-hex", |s| force_scene(s, Tip::Hex)),
    ("tip-mobile", |s| force_scene(s, Tip::Mobile)),
]);

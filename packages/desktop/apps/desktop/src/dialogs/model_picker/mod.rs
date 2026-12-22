//! Desktop host boundary for `opencode_pickers` overlays and stories.
//!
//! Toolbar triggers (`opencode_pickers::view::triggers` and `presets::view::trigger`) stay
//! synchronous in `main.wasm`; the open overlay layer (`view::layer`), flyout hover polling
//! (`hover::poll`), and open-picker entrypoints sit behind `#[rune::split("pickers_overlay")]`
//! in [`split`]; the secondary Manage models modal sits behind `#[rune::split("picker_manage")]`
//! in `manage_split`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod manage_split;
pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod preset_story;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story;

use opencode_kernel::{KernelBuilder, OverlayRegistration};

use crate::App;

/// Split-aware model-picker hover facade (no-op until `pickers_overlay` loads on split web).
pub mod hover {
    use rune::Tx;

    use crate::App;

    /// Advances the model picker's effort-flyout hover machine when `pickers_overlay` is ready.
    pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
        super::split::poll_hover(s, now, tx)
    }
}

/// Registers the `"overlay.pickers"` overlay above `"narrow.sheet"` on `SURFACE_POPOVER`.
pub(crate) fn register_overlay(b: &mut KernelBuilder<App>) {
    let reg = OverlayRegistration::<App>::new(split::OVERLAY_ID)
        .with_render(crate::overlays::layer::SURFACE_POPOVER, split::render_layer)
        .with_is_open(split::is_overlay_open)
        .above("narrow.sheet");
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let reg = reg.with_key(split::overlay_key).with_dismiss(split::dismiss_overlay);
    b.register_overlay(reg);
}

/// Registers the `pickers_overlay` split slot, setup waker, and hover/split poll systems.
pub(crate) fn register_systems(b: &mut KernelBuilder<App>) {
    b.register_slot(&split::PICKERS_SPLIT);
    b.add_setup("model_picker.split_waker", |s, w| {
        rune::split::set_stale_build_waker(w.clone());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        manage_split::setup_waker(s, w.clone());
        s.kernel.slots.get_or_default_mut_untracked(&split::PICKERS_SPLIT).set_waker(w);
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        manage_split::install_eager();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        split::init_eager(s);
    });
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    b.add_close("model_picker.manage_close", manage_split::on_close);
    b.schedule(crate::tick::stage::DERIVE_TIMELINE, "model_picker.hover", hover::poll);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    b.schedule(crate::tick::stage::INGEST_LOCAL, "model_picker.split", |s, _, tx| {
        split::poll(s, tx) | manage_split::poll_if_pending(s, tx)
    });
}

//! Shared OpenCode UI design-system foundation: palettes and themes (`palette`, `themes`),
//! typography and layout style tokens (`style`), dialog sizing (`dialog`), the keyboard focus
//! ring (`focus`), scroll containers (`scroller`), rolling odometers (`odometer`), bottom sheets (`sheet`), popovers (`popover`),
//! provider marks (`provider_mark`), shortcut keymap (`keymap`), reusable controls (`widgets`),
//! file/review panel chrome (`panel_chrome`), popup/context menus (`popup`), and toast
//! notifications (`toast`) for Rune apps (`apps/desktop`, `apps/web`, `features/*`, and other
//! embedder apps).

#![forbid(unsafe_code)]

pub mod dialog;
pub mod drum;
pub mod find_bar;
pub mod focus;
pub mod go_meter;
pub mod inline;
pub mod keycap;
pub mod keymap;
pub mod model_paint;
pub mod odometer;
pub mod palette;
pub mod panel_chrome;
pub mod popover;
pub mod popup;
pub mod portal;
pub mod prompt_history;
pub mod readability;
pub mod provider_mark;
pub mod roll;
pub mod scroller;
pub mod secret_bar;
pub mod sheet;
pub mod style;
pub mod tab;
pub mod terminal_font;
pub mod theme_swatch;
pub mod themes;
pub mod toast;
pub mod tooltip;
pub mod video_overlay;
pub mod widgets;

/// Sends a large old buffer to a single background drop worker (`rune::task::serve`), so the UI
/// thread neither frees proportional-size state nor calls `CreateThread` during a swap, and
/// `wasm32` defers large drops past the active input-handler batch.
pub fn drop_off_ui<T: Send + 'static>(value: T) {
    drop_boxed_off_ui(Box::new(value));
}

fn drop_boxed_off_ui(value: Box<dyn Send>) {
    static DROP_TX: std::sync::OnceLock<Option<std::sync::mpsc::Sender<Box<dyn Send>>>> =
        std::sync::OnceLock::new();
    let tx = DROP_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn Send>>();
        rune::task::serve("bg-drop", rx, |boxed| {
            drop(boxed);
            std::ops::ControlFlow::Continue(())
        })
        .ok()?;
        Some(tx)
    });
    if let Some(tx) = tx {
        drop(tx.send(value));
    }
}

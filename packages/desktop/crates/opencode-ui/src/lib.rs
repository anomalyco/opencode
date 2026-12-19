//! Shared OpenCode UI design-system foundation: palettes and themes (`palette`, `themes`),
//! typography and layout style tokens (`style`), dialog sizing (`dialog`), the keyboard focus
//! ring (`focus`), scroll containers (`scroller`), rolling odometers (`odometer`), single-line names (`one_line`), bottom sheets (`sheet`), popovers (`popover`),
//! provider marks (`provider_mark`), shortcut keymap (`keymap`), reusable controls (`widgets`),
//! file/review panel chrome (`panel_chrome`), popup/context menus (`popup`), and toast
//! notifications (`toast`) for Rune apps (`apps/desktop`, `apps/web`, `features/*`, and other
//! embedder apps).

#![forbid(unsafe_code)]

pub mod compact_comment;
pub mod dialog;
pub mod drum;
mod field_selection;
pub use field_selection::{SystemAccentGuard, enter_system_accent};
pub mod find_bar;
pub mod focus;
pub mod go_meter;
pub mod inline;
pub mod keycap;
pub mod keymap;
mod markdown_tokens;
pub mod metrics_cache;
pub mod model_paint;
pub mod odometer;
pub mod one_line;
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
pub mod virtual_key;
pub mod widgets;

/// Sends a large old buffer to a serial background drop queue (`rune::task::queue`), borrowing
/// a shared task-pool worker only while freeing so the UI thread neither frees proportional-size
/// state nor calls `CreateThread` during a swap, holding zero idle OS threads at rest, and
/// `wasm32` defers large drops past the active input-handler batch.
pub fn drop_off_ui<T: Send + 'static>(value: T) {
    drop_boxed_off_ui(Box::new(value));
}

#[cfg(not(target_arch = "wasm32"))]
fn drop_queue() -> &'static rune::task::Queue<Box<dyn Send>> {
    static QUEUE: std::sync::OnceLock<rune::task::Queue<Box<dyn Send>>> = std::sync::OnceLock::new();
    QUEUE.get_or_init(|| {
        rune::task::queue("bg-drop", |boxed: Box<dyn Send>| {
            drop(boxed);
            std::ops::ControlFlow::Continue(())
        })
    })
}

/// On `wasm32`, `rune::task::Queue` wraps `!Sync` `mpsc::Sender`, so guard the static in a `Mutex`.
#[cfg(target_arch = "wasm32")]
fn drop_queue() -> &'static std::sync::Mutex<rune::task::Queue<Box<dyn Send>>> {
    static QUEUE: std::sync::OnceLock<std::sync::Mutex<rune::task::Queue<Box<dyn Send>>>> =
        std::sync::OnceLock::new();
    QUEUE.get_or_init(|| {
        std::sync::Mutex::new(rune::task::queue("bg-drop", |boxed: Box<dyn Send>| {
            drop(boxed);
            std::ops::ControlFlow::Continue(())
        }))
    })
}

fn drop_boxed_off_ui(value: Box<dyn Send>) {
    #[cfg(not(target_arch = "wasm32"))]
    drop(drop_queue().send(value));
    #[cfg(target_arch = "wasm32")]
    if let Ok(tx) = drop_queue().lock() {
        drop(tx.send(value));
    }
}

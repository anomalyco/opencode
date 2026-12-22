pub mod add_menu;
#[cfg(not(target_arch = "wasm32"))]
pub mod app_menu;
#[cfg(not(target_arch = "wasm32"))]
pub mod menubar;
#[cfg(target_arch = "wasm32")]
pub mod menubar {
    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub(crate) const fn estimated_bytes() -> usize {
        0
    }

    #[inline]
    pub(crate) const fn is_active() -> bool {
        false
    }

    #[inline]
    pub fn install(app: rune::App<crate::App>) -> rune::App<crate::App> {
        app
    }

    #[inline]
    pub fn refresh_in(_app: Option<&crate::App>) {}

    #[inline]
    pub fn refresh() {}
}
pub mod popover;
pub mod popup;

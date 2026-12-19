//! The app's fonts (`packages/app/src/index.css`, `opencode#64797`): Inter (variable) for UI,
//! and OpenMono Regular (weights below 600), Bold (600 and up), and Italic eagerly at launch;
//! Nerd Fonts icons (`OpenMono-Icons.ttf`, 2.03 MiB) defer via `App::lazy_pua_fonts` until a PUA
//! glyph is shaped; optional raw OTF `CommitMono` cuts (1.05 MiB) register on demand via
//! zero-copy `Tx::add_static_font` only when selected. Packaged macOS builds (`bundle_assets`)
//! `mmap` eager and lazy PUA files from the bundle at launch (with PUA pages unfaulted and
//! unparsed until first PUA glyph) and open/`mmap` `CommitMono` files only when selected;
//! browsers embed zero font bytes (`FONTS = &[]`), fetch WOFF2 `EAGER_FONT_URLS` before Frame 0
//! (preloaded in `apps/web/index.html` in parallel with `app_bg.wasm`), and fetch WOFF2
//! `LATE_FONTS` / `TERMINAL_FONTS` (plus on-demand CommitMono OTF cuts) after Frame 1 or on
//! demand (`scripts/web.ps1`).

macro_rules! define_fonts {
    (
        eager: [$($e:literal),+],
        eager_web: [$($w:literal),+],
        italic: [$($i:literal),+],
        italic_web: [$($iw:literal),+],
        terminal: [$($t:literal),+],
        terminal_web: [$($tw:literal),+],
        commit: [$($c:literal),+]
    ) => {
        #[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
        static FONTS: &[&[u8]] = &[
            $(include_bytes!(concat!("../assets/fonts/", $e)),)+
            $(include_bytes!(concat!("../assets/fonts/", $i)),)+
        ];
        #[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
        static LAZY_PUA_FONTS: &[&[u8]] = &[$(include_bytes!(concat!("../assets/fonts/", $t)),)+];
        #[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
        static COMMIT_FONTS: &[&[u8]] = &[$(include_bytes!(concat!("../assets/fonts/", $c)),)+];
        #[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
        const FONT_FILES: &[&str] = &[$($e,)+ $($i,)+];
        #[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
        const LAZY_PUA_FONT_FILES: &[&str] = &[$($t,)+];
        #[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
        const COMMIT_FONT_FILES: &[&str] = &[$($c,)+];
        #[cfg(target_arch = "wasm32")]
        static FONTS: &[&[u8]] = &[];
        #[cfg(target_arch = "wasm32")]
        pub(crate) const EAGER_FONT_URLS: &[&str] = &[$(concat!("fonts/", $w),)+];
        #[cfg(target_arch = "wasm32")]
        pub(crate) const LATE_FONTS: &[&str] = &[$(concat!("fonts/", $iw),)+ $(concat!("fonts/", $c),)+];
        #[cfg(target_arch = "wasm32")]
        pub(crate) const TERMINAL_FONTS: &[&str] = &[$(concat!("fonts/", $tw),)+];
    };
}
define_fonts!(
    eager: ["InterVariable.ttf", "OpenMono-Regular.ttf", "OpenMono-Bold.ttf"],
    eager_web: ["InterVariable.woff2", "OpenMono-Regular.woff2", "OpenMono-Bold.woff2"],
    italic: ["OpenMono-Italic.ttf"],
    italic_web: ["OpenMono-Italic.woff2"],
    terminal: ["OpenMono-Icons.ttf"],
    terminal_web: ["OpenMono-Icons.woff2"],
    commit: ["CommitMono-400-Regular.otf", "CommitMono-700-Regular.otf", "CommitMono-400-Italic.otf", "CommitMono-700-Italic.otf"]
);
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
fn map_font_files(files: &[&str]) -> Box<[&'static [u8]]> {
    files
        .iter()
        .filter_map(|file| crate::bundle::map(&format!("fonts/{file}")))
        .collect()
}
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
pub(crate) fn fonts() -> &'static [&'static [u8]] {
    static MAPPED: std::sync::OnceLock<Box<[&'static [u8]]>> = std::sync::OnceLock::new();
    MAPPED.get_or_init(|| map_font_files(FONT_FILES))
}
#[cfg(any(target_arch = "wasm32", not(bundle_assets)))]
pub(crate) fn fonts() -> &'static [&'static [u8]] {
    FONTS
}
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
pub(crate) fn lazy_pua_fonts() -> &'static [&'static [u8]] {
    static MAPPED: std::sync::OnceLock<Box<[&'static [u8]]>> = std::sync::OnceLock::new();
    MAPPED.get_or_init(|| map_font_files(LAZY_PUA_FONT_FILES))
}
#[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
pub(crate) fn lazy_pua_fonts() -> &'static [&'static [u8]] {
    LAZY_PUA_FONTS
}
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
pub(crate) fn commit_mono_fonts() -> &'static [&'static [u8]] {
    static MAPPED: std::sync::OnceLock<Box<[&'static [u8]]>> = std::sync::OnceLock::new();
    MAPPED.get_or_init(|| map_font_files(COMMIT_FONT_FILES))
}
#[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
pub(crate) fn commit_mono_fonts() -> &'static [&'static [u8]] {
    COMMIT_FONTS
}

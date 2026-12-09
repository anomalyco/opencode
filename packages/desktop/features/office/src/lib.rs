//! Word, Excel and PowerPoint previews for the Microsoft Office plugin, driven through the
//! `Office` service and the `ui.officePages` and `ui.officeSheet` nodes. BetterOffice and Vello
//! live in the standalone lazy-downloaded `opencode-office-engine` sidecar (`engine/`), so the
//! desktop binary carries none of their code or fonts; rendered RGBA8 bitmaps upload straight to
//! WGPU textures in `compositor.rs`.

#[cfg(target_arch = "wasm32")]
extern crate ureq_web as ureq;

mod cjk;
mod compositor;
pub mod engine;
pub mod gpu_lane;
pub mod pages;
pub mod registry;
pub mod sheet;
pub mod status;

use std::path::PathBuf;
use std::sync::Mutex;

pub use compositor::OfficeCompositor;
pub use office_protocol::Kind;
pub use registry::{Bitmap, BitmapPixels, SheetFrame};

/// Maximum Office document size the sidecar protocol accepts (`256 MiB`, matching official
/// `packages/app/src/workspaces/files/artifact.ts` `MAX_MEDIA_BYTES`).
pub const MAX_BYTES: usize = office_protocol::MAX_BIN_BYTES;

/// Host hooks the Office viewer needs from its embedding Rune app.
pub trait OfficeHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    /// Checks for desktop app updates (for example, when the published office engine requires a
    /// newer desktop build).
    fn check_for_updates(&mut self) {}
}

/// Process-wide configuration set by the host app at startup.
#[derive(Clone, Copy)]
pub struct OfficeEnv {
    /// Returns the base cache directory under which optional CJK font packs live (`office-fonts/`).
    pub cache_dir: fn() -> Option<PathBuf>,
    /// Optional wall-clock milliseconds since Unix epoch; falls back to `rune::time::SystemTime::now()`.
    pub wall_ms: Option<fn() -> i64>,
}

enum CacheDir {
    Unset,
    Fn(fn() -> Option<PathBuf>),
    Fixed(PathBuf),
}

struct EnvState {
    cache_dir: CacheDir,
    wall_ms: Option<fn() -> i64>,
}

static ENV: Mutex<EnvState> = Mutex::new(EnvState { cache_dir: CacheDir::Unset, wall_ms: None });

/// Configures the Office feature's cache directory resolver and optional wall-clock source.
pub fn configure(env: OfficeEnv) {
    let mut state = ENV.lock().unwrap_or_else(|e| e.into_inner());
    state.cache_dir = CacheDir::Fn(env.cache_dir);
    state.wall_ms = env.wall_ms;
}

/// Sets a fixed base cache directory for optional CJK font packs (`<dir>/office-fonts`).
pub fn set_cache_dir(dir: PathBuf) {
    let mut state = ENV.lock().unwrap_or_else(|e| e.into_inner());
    state.cache_dir = CacheDir::Fixed(dir);
}

pub(crate) fn cache_dir() -> Option<PathBuf> {
    let state = ENV.lock().unwrap_or_else(|e| e.into_inner());
    match &state.cache_dir {
        CacheDir::Unset => None,
        CacheDir::Fn(f) => f(),
        CacheDir::Fixed(p) => Some(p.clone()),
    }
}

#[allow(clippy::disallowed_methods)]
pub(crate) fn wall_ms() -> i64 {
    let clock = ENV.lock().unwrap_or_else(|e| e.into_inner()).wall_ms;
    if let Some(f) = clock {
        return f();
    }
    rune::time::SystemTime::now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Shuts down the office-engine sidecar cleanly when the app quits.
pub fn quit() {
    engine::quit();
}

/// Evicts off-page bitmaps (RGBA8 host buffers and imported GPU textures) from all open Office
/// documents while keeping each document's active page instant; returns total bytes released.
pub fn on_rest() -> usize {
    registry::on_rest()
}

/// Returns approximate CPU heap bytes retained by open Office documents: `(doc_bytes, rgba_bitmap_bytes)`.
/// GPU-imported shared frames contribute `0` to `rgba_bitmap_bytes`.
pub fn memory_bytes() -> (usize, usize) {
    registry::memory_bytes()
}

/// Takes the sidecar's and CJK font fetch's news, and runs any grid UI effects; true when a view
/// should draw again.
pub fn poll(app: &mut dyn OfficeHost, tx: &mut rune::Tx) -> bool {
    let changed = registry::poll() | cjk::poll();
    let effects = registry::take_ui();
    let has_ui = !effects.is_empty();
    for effect in effects {
        sheet::run(app, effect, tx);
    }
    changed || has_ui
}

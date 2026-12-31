//! Where this app keeps its files, resolved once from the environment through `rune::dirs`.
//!
//! | What | macOS | Windows |
//! | --- | --- | --- |
//! | The app's database (`opencode.sqlite`: settings, windows, tabs, drafts, prompt history) | `~/Library/Application Support/rune-opencode` | `%APPDATA%\rune-opencode` |
//! | Caches (Office fonts, updates) | `~/Library/Caches/rune-opencode` | `%LOCALAPPDATA%\rune-opencode\Cache` |
//! | Motion log, historical `perf/` logs | `~/Library/Logs/opencode-rune` (`opencode-rune.stable`, `.beta`, `.pr-<N>`, `.debug` on those channels) | `%LOCALAPPDATA%\rune-opencode\Logs` |
//! | Update downloads and records | `~/Library/Caches/<team bundle id>/Updates` | `%LOCALAPPDATA%\rune-opencode\Cache\Updates` |
//! | Browser engine: installed versions, browser profiles (shared with every app with a browser pane) | `~/Library/Application Support/co.anomaly.opencode` | `%LOCALAPPDATA%\co.anomaly.opencode` |
//!
//! Linux follows XDG. The folder names differ from OpenCode Desktop's (`ai.opencode.desktop*`),
//! so the two apps never share files. `RUNE_DIRS_ROOT=<root>` moves every folder this app writes
//! under `<root>` for an isolated run.
//!
//! A debug build keeps its own folders, `rune-opencode.debug` in place of `rune-opencode`, unless
//! `RUNE_DIRS_ROOT` places them: a development or harness run never reads or writes the profile a
//! release build keeps, as OpenCode Desktop's unpackaged runs keep `ai.opencode.desktop.dev`
//! apart from the release's (`packages/desktop/src/main/constants.ts`, `APP_ID`). A pull
//! request's build (`anomaly.opencode-rune.pr.<N>`) keeps `rune-opencode.pr-<N>`, as each of
//! OpenCode Desktop's channels has its own `userData`: installing, running or uninstalling one
//! never touches another's profile (a `RUNE_DIRS_ROOT` run, apart already, keeps `rune-opencode`
//! under its root). Stable and beta builds keep `rune-opencode.stable` and `rune-opencode.beta`
//! (apps of their own beside dev's, as OpenCode Desktop's Dev, Beta and production apps are);
//! dev keeps `rune-opencode`. The browser engine's folder stays shared.

use std::borrow::Cow;
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
use rune::dirs::AppDirs;

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
const APP_ID: &str = "rune-opencode";
#[cfg(not(target_arch = "wasm32"))]
const DEBUG_APP_ID: &str = "rune-opencode.debug";

/// The app's folders, for code that removes them (`install`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn app() -> Option<&'static AppDirs> {
    static DIRS: OnceLock<Option<AppDirs>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let dirs = AppDirs::new(APP_ID)?;
        // A `RUNE_DIRS_ROOT` run is apart already, and the harness seeds `rune-opencode` there.
        if dirs.is_rooted() {
            return Some(dirs);
        }
        AppDirs::new(if cfg!(debug_assertions) { DEBUG_APP_ID } else { release_id() })
    })
    .as_ref()
}

/// A release build's folders' name: `rune-opencode`, or a pull request's build's own
/// `rune-opencode.pr-<N>` (its bundle id, `anomaly.opencode-rune.pr.<N>`, is set at build time).
#[cfg(not(target_arch = "wasm32"))]
fn release_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(pr_id)
}

#[cfg(not(target_arch = "wasm32"))]
fn pr_id() -> String {
    let pr = option_env!("OPENCODE_RUNE_BUNDLE_ID").and_then(|id| {
        id.strip_prefix("ai.opencode.desktop.pr.")
            .or_else(|| id.strip_prefix("anomaly.opencode-rune.pr."))
    });
    match pr {
        Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => format!("{APP_ID}.pr-{n}"),
        // Stable and beta are apps of their own beside dev's (`win_install::side_by_side`), each
        // with its own `userData` as OpenCode Desktop's channels have; dev keeps `rune-opencode`.
        _ => match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some(c @ ("stable" | "beta")) => format!("{APP_ID}.{c}"),
            _ => APP_ID.to_owned(),
        },
    }
}

/// Whether `RUNE_DIRS_ROOT` put every folder this app writes under one scratch root.
#[cfg(not(target_arch = "wasm32"))]
pub fn rooted() -> bool {
    app().is_some_and(AppDirs::is_rooted)
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn rooted() -> bool { false }

/// The app's database (`opencode.sqlite`) and the files it imported from, retired beside it.
#[cfg(not(target_arch = "wasm32"))]
pub fn data() -> Option<PathBuf> {
    Some(app()?.data().to_owned())
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn data() -> Option<PathBuf> { None }

/// User configuration: `plugins-override/` (the same folder as `data` on macOS and Windows).
#[cfg(not(target_arch = "wasm32"))]
pub fn config() -> Option<PathBuf> {
    Some(app()?.config().to_owned())
}

/// Rebuildable caches; safe to delete.
#[cfg(not(target_arch = "wasm32"))]
pub fn cache() -> Option<PathBuf> {
    Some(app()?.cache().to_owned())
}
#[cfg(all(target_arch = "wasm32", feature = "office"))]
#[inline]
pub fn cache() -> Option<PathBuf> { None }

/// The log folder: the motion log (and any historical `perf/` logs), what Export logs packs.
/// macOS keeps the folder it always had on dev (and under `RUNE_DIRS_ROOT`); each other channel's
/// app id (`stable`, `beta`, `pr-<N>`, `debug`) names its own beside it, so two running channels
/// never share one `motion.jsonl`.
#[cfg(not(target_arch = "wasm32"))]
pub fn logs() -> Option<PathBuf> {
    let app = app()?;
    #[cfg(target_os = "macos")]
    let logs = app.sibling(&format!("opencode-rune{}", app.id().strip_prefix(APP_ID).unwrap_or_default())).logs().to_owned();
    #[cfg(not(target_os = "macos"))]
    let logs = app.logs().to_owned();
    Some(logs)
}

/// The motion log (`motion.jsonl`).
#[cfg(not(target_arch = "wasm32"))]
pub fn motion_log() -> Option<PathBuf> {
    Some(logs()?.join("motion.jsonl"))
}

/// Where the updater downloads a release and keeps its records: the team bundle's caches on
/// macOS (`ai.opencode.desktop` on stable, `ai.opencode.desktop.dev` on dev, beta its own), the
/// app's cache folder elsewhere.
#[cfg(not(target_arch = "wasm32"))]
pub fn updates() -> Option<PathBuf> {
    let app = app()?;
    #[cfg(target_os = "macos")]
    let cache = {
        let bundle = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some("beta") => "anomaly.opencode-rune.beta",
            _ => opencode_feature_updater::mac::TEAM_BUNDLE_ID,
        };
        app.sibling(bundle).cache().join("Updates")
    };
    #[cfg(not(target_os = "macos"))]
    let cache = app.cache().join("Updates");
    Some(cache)
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn updates() -> Option<PathBuf> { None }

/// OpenCode Desktop's Electron `userData` folders in deterministic channel priority order
/// (`packages/desktop/src/main/identity.ts:12-31`):
/// - `stable` release: strictly production (`ai.opencode.desktop`) — never cross-imports beta/dev.
/// - `beta` release: strictly Beta (`ai.opencode.desktop.beta`).
/// - `dev` / PR / debug / `RUNE_DIRS_ROOT`: Dev first (`ai.opencode.desktop.dev`), falling back
///   to production (`ai.opencode.desktop`) only when Dev is confirmed absent (also matches
///   `perf/launch.bench.ts`, which places its fixture under `config/ai.opencode.desktop`).
#[cfg(not(target_arch = "wasm32"))]
pub fn official() -> Vec<PathBuf> {
    let Some(app) = app() else { return Vec::new() };
    let names: &[&str] = if app.is_rooted() || cfg!(debug_assertions) {
        &["ai.opencode.desktop.dev", "ai.opencode.desktop"]
    } else {
        match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some("stable") => &["ai.opencode.desktop"],
            Some("beta") => &["ai.opencode.desktop.beta"],
            _ => &["ai.opencode.desktop.dev", "ai.opencode.desktop"],
        }
    };
    names.iter().map(|n| app.sibling(n).config().to_owned()).collect()
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn official() -> Vec<PathBuf> { Vec::new() }

/// The browser and office engines' folders (installed versions, profiles, sockets), shared
/// with every Rune app: beside this app's, so `RUNE_DIRS_ROOT` moves them too.
#[cfg(not(target_arch = "wasm32"))]
pub fn engine() -> Option<AppDirs> {
    Some(app()?.sibling("co.anomaly.opencode"))
}

/// The folder the Hex dictation app writes its endpoint file to.
#[cfg(not(target_arch = "wasm32"))]
pub fn hex_support() -> Option<PathBuf> {
    Some(app()?.sibling("hex").data().to_owned())
}

/// Where Export saves a session or debug logs.
/// On Windows, honors the user's Downloads known folder (including OneDrive or custom drive
/// redirection) unless `RUNE_DIRS_ROOT` roots all folders under a scratch directory.
#[cfg(not(target_arch = "wasm32"))]
pub fn downloads() -> Option<PathBuf> {
    let app = app()?;
    #[cfg(target_os = "windows")]
    if !app.is_rooted()
        && let Some(dir) = win_install::downloads()
    {
        return Some(dir);
    }
    Some(app.downloads()?.to_owned())
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn downloads() -> Option<PathBuf> { None }

/// The user's home folder as text (`USERPROFILE` on Windows), or empty when there is none.
#[cfg(not(target_arch = "wasm32"))]
pub fn home() -> String {
    app().and_then(AppDirs::home).map(|h| h.to_string_lossy().into_owned()).unwrap_or_default()
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn home() -> String { String::new() }

impl App {
    /// `dir` on `server` with that server's home folder shown as `~`: this machine's (the
    /// fixture's, in a fixture run) for the app's own server, another's as it reported it
    /// (`servers::health::home`), else the folder as it is (`previewPath`, `tab-nav.tsx:146-155`).
    pub(crate) fn tilde(&self, server: &opencode_kit::servers::ServerKey, dir: &str) -> String {
        self.server_home(server).map_or_else(|| dir.to_owned(), |home| opencode_kit::path::tilde(dir, &home))
    }

    /// The home folder of the server the turn works against, once known and while Settings ›
    /// Experimental › Home folder is on.
    pub(crate) fn home_folder(&self) -> Option<Cow<'_, str>> {
        self.home_folder_on(crate::servers::runtime::active(self))
    }

    /// `server`'s home folder, once known and while Settings › Experimental › Home folder is on.
    pub(crate) fn home_folder_on(&self, server: &opencode_kit::servers::ServerKey) -> Option<Cow<'_, str>> {
        self.settings.home_folder().then(|| self.server_home(server)).flatten()
    }

    fn server_home(&self, server: &opencode_kit::servers::ServerKey) -> Option<Cow<'_, str>> {
        if crate::servers::runtime::is_local_sidecar(server) {
            return (!self.home.is_empty()).then(|| Cow::Borrowed(self.home.as_str()));
        }
        crate::servers::health::home(server).map(Cow::Owned)
    }
}

//! Open a file or folder in an external editor or terminal, reveal it in the file manager, or
//! open an external URL, as Desktop's file panel does (`gui-plugins/src/file/open-in-app.tsx`,
//! `desktop/src/main/files`).
//!
//! Each platform lists only installed apps (checked once, off the UI thread), with the file manager
//! first (Finder, File Explorer, File Manager). The choice is kept across launches and defaults to
//! the file manager, as Desktop's does. Nothing shows unless the server shares this machine's
//! files.

#![cfg_attr(not(target_os = "windows"), forbid(unsafe_code))]

pub mod drag;
mod icons;
#[cfg(target_os = "linux")]
pub mod linux;
mod pin;
#[cfg(target_os = "windows")]
pub mod windows;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) use pin::pin_key;
pub use pin::{
    cached_pinned_local_root_status, pinned_local_root, pinned_local_root_status, pinned_open_in_root,
};

use rune::{DragItem, Image, Latest, Tx, Waker};
use serde::Serialize;
use serde_json::{Value, json};

pub const FINDER: &str = "finder";
pub const STORAGE_NS: &str = "plugin.file";
pub const STORAGE_KEY: &str = "openInApp";

pub struct OpenApp {
    pub id: &'static str,
    pub label: opencode_i18n::Key,
    /// Desktop's mark for it (`AppIcon`'s id).
    pub icon: &'static str,
    /// What the platform finds and opens it by: a bundle ID on macOS, a command elsewhere.
    pub open_with: &'static str,
}

const fn app(id: &'static str, label: opencode_i18n::Key, icon: &'static str, open_with: &'static str) -> OpenApp {
    OpenApp { id, label, icon, open_with }
}

/// Desktop's macOS list, in its order.
#[cfg(target_os = "macos")]
pub const APPS: &[OpenApp] = &[
    app("vscode", opencode_i18n::key!("plugin.file.open.app.vscode"), "vscode", "com.microsoft.VSCode"),
    app("cursor", opencode_i18n::key!("plugin.file.open.app.cursor"), "cursor", "com.todesktop.230313mzl4w4u92"),
    app("zed", opencode_i18n::key!("plugin.file.open.app.zed"), "zed", "dev.zed.Zed"),
    app("textmate", opencode_i18n::key!("plugin.file.open.app.textmate"), "textmate", "com.macromates.TextMate"),
    app("antigravity", opencode_i18n::key!("plugin.file.open.app.antigravity"), "antigravity", "com.google.antigravity"),
    app("terminal", opencode_i18n::key!("plugin.file.open.app.terminal"), "terminal", "com.apple.Terminal"),
    app("iterm2", opencode_i18n::key!("plugin.file.open.app.iterm2"), "iterm2", "com.googlecode.iterm2"),
    app("ghostty", opencode_i18n::key!("plugin.file.open.app.ghostty"), "ghostty", "com.mitchellh.ghostty"),
    app("warp", opencode_i18n::key!("plugin.file.open.app.warp"), "warp", "dev.warp.Warp-Stable"),
    app("xcode", opencode_i18n::key!("plugin.file.open.app.xcode"), "xcode", "com.apple.dt.Xcode"),
    app("android-studio", opencode_i18n::key!("plugin.file.open.app.androidStudio"), "android-studio", "com.google.android.studio"),
    app("intellij", opencode_i18n::key!("plugin.file.open.app.intellij"), "intellij", "com.jetbrains.intellij"),
    app("pycharm", opencode_i18n::key!("plugin.file.open.app.pycharm"), "pycharm", "com.jetbrains.pycharm"),
    app("webstorm", opencode_i18n::key!("plugin.file.open.app.webstorm"), "webstorm", "com.jetbrains.WebStorm"),
    app("phpstorm", opencode_i18n::key!("plugin.file.open.app.phpstorm"), "phpstorm", "com.jetbrains.PhpStorm"),
    app("goland", opencode_i18n::key!("plugin.file.open.app.goland"), "goland", "com.jetbrains.goland"),
    app("rustrover", opencode_i18n::key!("plugin.file.open.app.rustrover"), "rustrover", "com.jetbrains.rustrover"),
    app("clion", opencode_i18n::key!("plugin.file.open.app.clion"), "clion", "com.jetbrains.CLion"),
    app("rider", opencode_i18n::key!("plugin.file.open.app.rider"), "rider", "com.jetbrains.rider"),
    app("rubymine", opencode_i18n::key!("plugin.file.open.app.rubymine"), "rubymine", "com.jetbrains.rubymine"),
    app("datagrip", opencode_i18n::key!("plugin.file.open.app.datagrip"), "datagrip", "com.jetbrains.datagrip"),
    app("dataspell", opencode_i18n::key!("plugin.file.open.app.dataspell"), "dataspell", "com.jetbrains.dataspell"),
    app("sublime-text", opencode_i18n::key!("plugin.file.open.app.sublimeText"), "sublime-text", "com.sublimetext.4"),
];

/// Desktop's Windows list (`WINDOWS_OPEN_APPS`), in its order, by the commands it opens them with.
#[cfg(target_os = "windows")]
pub const APPS: &[OpenApp] = &[
    app("vscode", opencode_i18n::key!("plugin.file.open.app.vscode"), "vscode", "code"),
    app("cursor", opencode_i18n::key!("plugin.file.open.app.cursor"), "cursor", "cursor"),
    app("zed", opencode_i18n::key!("plugin.file.open.app.zed"), "zed", "zed"),
    app("powershell", opencode_i18n::key!("plugin.file.open.app.powershell"), "powershell", "powershell"),
    app("windows-terminal", opencode_i18n::key!("plugin.file.open.app.windowsTerminal"), "windows-terminal", "wt"),
    // Not Desktop's: PowerShell 7, what Windows developers open now.
    app("pwsh", opencode_i18n::key!("rune.openIn.powershell7"), "powershell", "pwsh"),
    app("sublime-text", opencode_i18n::key!("plugin.file.open.app.sublimeText"), "sublime-text", "Sublime Text"),
];

/// Desktop's Linux list (and wasm32 fallback).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const APPS: &[OpenApp] = &[
    app("vscode", opencode_i18n::key!("plugin.file.open.app.vscode"), "vscode", "code"),
    app("cursor", opencode_i18n::key!("plugin.file.open.app.cursor"), "cursor", "cursor"),
    app("zed", opencode_i18n::key!("plugin.file.open.app.zed"), "zed", "zed"),
    app("antigravity", opencode_i18n::key!("plugin.file.open.app.antigravity"), "antigravity", "antigravity"),
    app("terminal", opencode_i18n::key!("plugin.file.open.app.terminal"), "terminal", "terminal"),
    app("ghostty", opencode_i18n::key!("plugin.file.open.app.ghostty"), "ghostty", "ghostty"),
    app("android-studio", opencode_i18n::key!("plugin.file.open.app.androidStudio"), "android-studio", "android-studio"),
    app("intellij", opencode_i18n::key!("plugin.file.open.app.intellij"), "intellij", "idea"),
    app("pycharm", opencode_i18n::key!("plugin.file.open.app.pycharm"), "pycharm", "pycharm"),
    app("webstorm", opencode_i18n::key!("plugin.file.open.app.webstorm"), "webstorm", "webstorm"),
    app("phpstorm", opencode_i18n::key!("plugin.file.open.app.phpstorm"), "phpstorm", "phpstorm"),
    app("goland", opencode_i18n::key!("plugin.file.open.app.goland"), "goland", "goland"),
    app("rustrover", opencode_i18n::key!("plugin.file.open.app.rustrover"), "rustrover", "rustrover"),
    app("clion", opencode_i18n::key!("plugin.file.open.app.clion"), "clion", "clion"),
    app("rider", opencode_i18n::key!("plugin.file.open.app.rider"), "rider", "rider"),
    app("rubymine", opencode_i18n::key!("plugin.file.open.app.rubymine"), "rubymine", "rubymine"),
    app("datagrip", opencode_i18n::key!("plugin.file.open.app.datagrip"), "datagrip", "datagrip"),
    app("dataspell", opencode_i18n::key!("plugin.file.open.app.dataspell"), "dataspell", "dataspell"),
    app("sublime-text", opencode_i18n::key!("plugin.file.open.app.sublimeText"), "sublime-text", "subl"),
];

/// The file manager's name and mark, as the host's project menus name it (`fileManagerApp`).
#[cfg(target_os = "macos")]
const FILE_MANAGER: (opencode_i18n::Key, &str) = (opencode_i18n::key!("plugin.file.open.finder"), "finder");
#[cfg(target_os = "windows")]
const FILE_MANAGER: (opencode_i18n::Key, &str) = (opencode_i18n::key!("plugin.file.open.fileExplorer"), "file-explorer");
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const FILE_MANAGER: (opencode_i18n::Key, &str) = (opencode_i18n::key!("plugin.file.open.fileManager"), "finder");

/// Localized display label for app `id`, falling back to the platform file manager.
pub fn label_of(id: &str) -> &'static str {
    opencode_i18n::I18N.text(APPS.iter().find(|a| a.id == id).map_or(FILE_MANAGER.0, |a| a.label))
}

/// App icon identifier for app `id`, falling back to the platform file manager.
pub fn icon_of(id: &str) -> &'static str {
    APPS.iter().find(|a| a.id == id).map_or(FILE_MANAGER.1, |a| a.icon)
}

/// Localized display label for this platform's file manager.
pub fn file_manager_label() -> &'static str {
    opencode_i18n::I18N.text(FILE_MANAGER.0)
}

/// Result of background installed-app detection: installed `OpenApp::open_with` keys plus any
/// resolved platform bundle paths (keyed by `OpenApp::icon`, including [`FINDER`]) for native
/// icon rasterization.
#[derive(Clone, Debug, Default)]
pub struct Detected {
    pub apps: Vec<&'static str>,
    pub bundle_paths: HashMap<&'static str, PathBuf>,
}

/// What launches and detects apps. The real one is the platform's; fixtures swap in [`Fixed`].
pub trait Launcher: Send + Sync + 'static {
    /// The apps among `apps` (by `OpenApp::open_with`) that are installed.
    fn installed(&self, apps: &[&'static str]) -> Vec<&'static str>;
    /// Detects installed apps and, where available (macOS), their on-disk `.app` bundle paths
    /// (including [`FINDER`]) in a single pass for native icon rasterization.
    fn detect_apps(&self, apps: &[&'static str]) -> Detected {
        Detected { apps: self.installed(apps), bundle_paths: HashMap::new() }
    }
    /// Opens `path` in the app found by `app`, or in its default app (a folder in the file manager).
    /// With `root`, an editor opens that folder as its project and focuses `path` inside it.
    fn open(&self, path: &str, root: Option<&str>, app: Option<&str>) -> Result<(), String>;
    /// Shows `path` selected in the file manager.
    fn reveal(&self, path: &str) -> Result<(), String>;
}

/// macOS (and non-Windows/non-Linux fallback): apps by bundle ID through `NSWorkspace`, opened
/// with `open`.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
#[derive(Default)]
pub struct Mac;

#[cfg(not(any(target_os = "windows", target_os = "linux", target_arch = "wasm32")))]
pub(crate) fn run(cmd: &mut std::process::Command) -> Result<String, String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
impl Launcher for Mac {
    fn installed(&self, bundles: &[&'static str]) -> Vec<&'static str> {
        self.detect_apps(bundles).apps
    }

    fn detect_apps(&self, bundles: &[&'static str]) -> Detected {
        #[cfg(target_os = "macos")]
        {
            icons::detect_macos(bundles)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = bundles;
            Detected::default()
        }
    }

    fn open(&self, path: &str, root: Option<&str>, bundle: Option<&str>) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let verified = browser_policy::verify_local_path(path).map_err(|e| e.to_string())?;
            let root = verified_root(root, &verified.path);
            // Never pass a path to bare `/usr/bin/open -- <path>` on macOS (which launches `.app`
            // and other bundles/packages); Finder-only requests always use safe reveal (`-R --`).
            let Some(b) = bundle else {
                return self.reveal(&verified.path);
            };
            if !APPS.iter().any(|a| a.open_with == b) {
                return Err("Unknown external application".into());
            }
            if record_open(&verified.path, root.as_deref(), b) {
                return Ok(());
            }
            if rune::is_headless() {
                return Ok(());
            }
            #[cfg(target_os = "macos")]
            {
                run(std::process::Command::new("/usr/bin/open").args(["-b", b, "--"]).args(root.as_deref()).arg(&verified.path)).map(|_| ())
            }
            #[cfg(not(target_os = "macos"))]
            {
                run(std::process::Command::new(b).arg("--").args(root.as_deref()).arg(&verified.path)).map(|_| ())
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, root, bundle);
            Err("Opening local applications is not supported in the browser".into())
        }
    }

    fn reveal(&self, path: &str) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let verified = browser_policy::verify_local_path(path).map_err(|e| e.to_string())?;
            if harness_log::record("reveal", &[("path", &verified.path)]) {
                return Ok(());
            }
            if rune::is_headless() {
                return Ok(());
            }
            harness_log::reveal(&verified.path).map(|_| ()).map_err(|e| e.to_string())
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = path;
            Err("Revealing local files is not supported in the browser".into())
        }
    }
}

/// Editors that open a folder as their project and a file inside it in the same window
/// (`zed <folder> <file>`, `code <folder> <file>`), so a file opens with its project's file tree.
fn opens_project(app: &str) -> bool {
    matches!(app, "vscode" | "cursor" | "zed")
}

/// `root` verified as a local folder holding the verified `path`, for [`Launcher::open`]; any
/// other `root` is dropped and `path` opens on its own.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn verified_root(root: Option<&str>, path: &str) -> Option<String> {
    let root = browser_policy::verify_local_path(root?).ok()?;
    (root.is_dir && root.path != path && Path::new(path).starts_with(&root.path)).then_some(root.path)
}

/// Records an editor launch in the harness log; `true` when recorded instead of launched.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn record_open(path: &str, root: Option<&str>, app: &str) -> bool {
    match root {
        Some(root) => harness_log::record("openIn", &[("path", path), ("root", root), ("app", app)]),
        None => harness_log::record("openIn", &[("path", path), ("app", app)]),
    }
}

/// The platform's default launcher.
#[cfg(target_os = "windows")]
pub type SystemLauncher = windows::Win;
/// The platform's default launcher.
#[cfg(target_os = "linux")]
pub type SystemLauncher = linux::Linux;
/// The platform's default launcher.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub type SystemLauncher = Mac;

/// A fixture's stand-in: a fixed set of app IDs, and opening/revealing does nothing.
pub struct Fixed(pub Vec<&'static str>);

impl Launcher for Fixed {
    fn installed(&self, apps: &[&'static str]) -> Vec<&'static str> {
        apps.iter().copied().filter(|b| self.0.iter().any(|a| APPS.iter().any(|x| x.id == *a && x.open_with == *b))).collect()
    }
    fn open(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<(), String> { Ok(()) }
    fn reveal(&self, _: &str) -> Result<(), String> { Ok(()) }
}

/// Explicit state of background installed-app detection.
enum Installed {
    /// Unknown until the check answers, which starts the first time `options` is asked.
    Unknown { wanted: Cell<bool> },
    /// Detection completed; holds installed app IDs in platform order.
    Known(Vec<&'static str>),
}

/// Explicit state of an in-flight external app launch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LaunchState {
    #[default]
    Idle,
    Launching,
}

/// Pending background results collected without mutating `OpenIn`.
struct Arrived {
    detect: bool,
    found: Option<Detected>,
    done: Option<Result<(), String>>,
}

/// Per-window external app detector and launcher state.
pub struct OpenIn {
    launcher: Arc<dyn Launcher>,
    found: Latest<Detected>,
    done: Latest<Result<(), String>>,
    waker: Option<Waker>,
    installed: Installed,
    bundle_paths: HashMap<&'static str, PathBuf>,
    native_icons: RefCell<icons::NativeIconStore>,
    chosen: Option<String>,
    launch: LaunchState,
    dragged: drag::DragTracker,
}

/// What the first check in this process found, for every window after it.
static FOUND: Mutex<Option<Detected>> = Mutex::new(None);

impl Default for OpenIn {
    fn default() -> Self {
        Self::with(Arc::new(SystemLauncher::default()))
    }
}

fn installed_app_ids(found: &[&'static str]) -> Vec<&'static str> {
    APPS.iter().filter(|a| found.contains(&a.open_with)).map(|a| a.id).collect()
}

impl OpenIn {
    pub fn with(launcher: Arc<dyn Launcher>) -> Self {
        Self {
            launcher,
            found: Latest::default(),
            done: Latest::default(),
            waker: None,
            installed: Installed::Unknown { wanted: Cell::new(false) },
            bundle_paths: HashMap::new(),
            native_icons: RefCell::new(icons::NativeIconStore::default()),
            chosen: None,
            launch: LaunchState::Idle,
            dragged: drag::DragTracker::default(),
        }
    }

    pub fn is_dragged_path(&self, path: &Path) -> bool { self.dragged.is_active(path) }
    pub fn take_dragged_rel(&self, path: &Path) -> Option<String> { self.dragged.take(path) }
    /// Convenience constructor for a fixture launcher with fixed installed app IDs.
    pub fn fixed(apps: Vec<&'static str>) -> Self { Self::with(Arc::new(Fixed(apps))) }

    pub fn set_waker(&mut self, waker: Waker) {
        self.found.set_waker(waker.clone());
        self.done.set_waker(waker.clone());
        self.waker = Some(waker.clone());
        self.native_icons.get_mut().set_waker(waker);
    }

    /// Native OS icon handle for app mark `icon_id` (e.g. macOS Finder, Terminal, TextMate,
    /// Warp, Xcode), rasterized off-thread via `rune::ImageCache::app_icon_scaled`.
    pub fn native_icon(&self, icon_id: &str, scale: f32) -> Option<Image> {
        if let Installed::Unknown { wanted } = &self.installed
            && !wanted.replace(true)
            && let Some(w) = &self.waker
        {
            w();
        }
        let path = self
            .bundle_paths
            .get(icon_id)
            .map(PathBuf::as_path)
            .or_else(|| icons::default_bundle_path(icon_id))?;
        self.native_icons.borrow_mut().get_or_load(path, scale, &self.waker)
    }

    /// Looks for installed apps in the background, once per process (a later window takes the first
    /// answer); until it answers the remembered choice stands.
    pub fn detect(&mut self) {
        let cached = FOUND.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(found) = cached {
            self.installed = Installed::Known(installed_app_ids(&found.apps));
            self.bundle_paths = found.bundle_paths;
            return;
        }
        let launcher = self.launcher.clone();
        self.found.request((), move |()| {
            let apps: Vec<&'static str> = APPS.iter().map(|a| a.open_with).collect();
            launcher.detect_apps(&apps)
        });
    }

    /// What came in since the last poll, read without writing anything: `None` when nothing did.
    fn arrived(&self) -> Option<Arrived> {
        let detect = match &self.installed {
            Installed::Unknown { wanted } => wanted.take(),
            Installed::Known(_) => false,
        };
        let (found, done) = (self.found.take(), self.done.take());
        (detect || found.is_some() || done.is_some()).then_some(Arrived { detect, found, done })
    }

    fn apply_arrived(&mut self, arrived: Arrived) -> (bool, Option<String>) {
        let mut changed = false;
        if arrived.detect {
            self.detect();
            changed |= matches!(self.installed, Installed::Known(_));
        }
        if let Some(found) = arrived.found {
            *FOUND.lock().unwrap_or_else(|e| e.into_inner()) = Some(found.clone());
            self.installed = Installed::Known(installed_app_ids(&found.apps));
            self.bundle_paths = found.bundle_paths;
            changed = true;
        }
        let mut err = None;
        if let Some(r) = arrived.done {
            self.launch = LaunchState::Idle;
            changed = true;
            err = r.err();
        }
        (changed, err)
    }

    fn request_detect(&self) {
        if let Installed::Unknown { wanted } = &self.installed {
            wanted.set(true);
        }
    }

    fn extra_app_ids(&self) -> impl Iterator<Item = &'static str> {
        let (known, pending) = match &self.installed {
            Installed::Known(ids) => (ids.as_slice(), None),
            // Before the check answers, the remembered choice stands: it was installed when chosen.
            Installed::Unknown { .. } => (
                &[][..],
                self.chosen.as_deref().and_then(|c| APPS.iter().find(|a| a.id == c)).map(|a| a.id),
            ),
        };
        known.iter().copied().chain(pending)
    }

    fn listed_pairs(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        std::iter::once((FINDER, file_manager_label()))
            .chain(self.extra_app_ids().map(|id| (id, label_of(id))))
    }

    fn is_listed(&self, id: &str) -> bool {
        id == FINDER || self.extra_app_ids().any(|known| known == id)
    }

    /// The file manager first, then what's installed: asking starts the check the first time.
    pub fn options(&self) -> Vec<(&'static str, &'static str)> {
        self.request_detect();
        self.listed()
    }

    /// `options` without starting the check, for what only shows the current choice.
    pub fn listed(&self) -> Vec<(&'static str, &'static str)> {
        self.listed_pairs().collect()
    }

    pub fn current(&self) -> &str {
        self.chosen.as_deref().filter(|&c| self.is_listed(c)).unwrap_or(FINDER)
    }
    pub fn current_label(&self) -> &'static str { label_of(self.current()) }
    /// The file manager's localized label (the first listed option), for "Reveal in …".
    pub fn finder_label(&self) -> &'static str { file_manager_label() }
    pub fn set_chosen(&mut self, id: Option<String>) { self.chosen = id; }
    pub fn busy(&self) -> bool { self.launch == LaunchState::Launching }

    /// Reveals an absolute local fixed-drive `path` in the system file manager (selecting the
    /// item; never executes or opens it with its default application, and refuses UNC/device paths
    /// before touching the filesystem).
    pub fn reveal_local(&mut self, path: String) {
        if browser_policy::safe_local_reveal_path(&path).is_none() {
            return;
        }
        self.launch("", path, None, true);
    }

    /// Launches `app` on `path` in the background (or reveals `path` in the file manager); an
    /// editor that opens projects opens `root` around it.
    pub fn launch(&mut self, app: &str, path: String, root: Option<String>, reveal: bool) {
        if browser_policy::is_unc_or_device_path(&path) {
            return;
        }
        if self.launch == LaunchState::Launching {
            return;
        }
        self.launch = LaunchState::Launching;
        let launcher = self.launcher.clone();
        let open_with = APPS.iter().find(|a| a.id == app).map(|a| a.open_with);
        self.done.request((), move |()| match open_with {
            None if reveal => launcher.reveal(&path),
            None => launcher.open(&path, None, None),
            Some(b) => launcher.open(&path, root.as_deref(), Some(b)),
        });
    }
}

/// One app choice for an "Open in" menu or picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MenuOption {
    pub id: &'static str,
    /// Action identifier (`"app:<id>"`) understood by [`pick`].
    pub item_id: String,
    pub label: &'static str,
    /// App icon identifier for `rune_theme_opencode::app_icons::named`.
    pub icon: &'static str,
    pub checked: bool,
}

/// Object-safe host boundary for the Open in feature.
pub trait OpenInHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    fn open_in(&self) -> &OpenIn;
    fn open_in_mut(&mut self) -> &mut OpenIn;
    /// Whether the active server shares this machine's filesystem (local live server or fixture).
    fn is_local_server(&self) -> bool;
    /// The active session's working directory, if a session is open.
    fn active_session_directory(&self) -> Option<&str>;
    /// The active session's pinned physical local directory (resolved once up front when the
    /// workspace was opened through a local symlink/junction alias), or `None` if refused.
    fn active_session_physical_directory(&self) -> Option<String> {
        self.active_session_directory().map(str::to_owned)
    }
    /// Reads a JSON preference from host storage (`STORAGE_NS`, `STORAGE_KEY`).
    fn read_json(&self, ns: &str, key: &str) -> Option<Value>;
    /// Writes a JSON preference to host storage.
    fn write_json(&self, ns: &str, key: &str, val: &Value);
}

/// Opens `url` in the system browser/mail client ONLY when it passes the explicit OS scheme
/// allow-list (`browser_policy::is_safe_os_external_url`: credential-free `http:`/`https:`, or
/// attachment-free `mailto:`). In debug builds and headless driver runs it appends to
/// `HARNESS_OPEN_EXTERNAL_LOG` instead when that is set.
pub fn open_external(tx: &mut Tx, url: &str) -> bool {
    let trimmed = url.trim();
    if !browser_policy::is_safe_os_external_url(trimmed) {
        return false;
    }
    harness_log::open_url(tx, trimmed)
}

/// Launches a user-confirmed app-scheme URL (`slack:`, `figma:`, `obsidian:`, `mailto:`, etc.)
/// strictly after the user pressed Open on the 500 ms guarded native review bar (128-bit CSPRNG
/// single-use review token with 60 s TTL and `fits()` full-visibility verified by the host). Only
/// strict RFC 3986 URIs in `browser_policy`'s `APPS` + page-only `PAGE_ONLY` table are accepted.
pub fn open_confirmed_app_url(tx: &mut Tx, url: &str, source: browser_policy::AppSchemeSource) -> bool {
    let trimmed = url.trim();
    if trimmed != url
        || !browser_policy::is_strict_rfc3986_uri(trimmed)
        || !browser_policy::is_confirmed_app_scheme_url(trimmed, source)
    {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if harness_log::record("openConfirmedApp", &[("url", trimmed)]) {
        return true;
    }
    if trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("mailto:")) {
        return harness_log::open_url(tx, trimmed);
    }
    if rune::is_headless() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        return windows::open_app_uri(trimmed);
    }
    #[cfg(target_os = "macos")]
    {
        return std::process::Command::new("/usr/bin/open")
            .args(["--", trimmed])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return std::process::Command::new("xdg-open")
            .arg(trimmed)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok();
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = tx;
        false
    }
}

/// Strips a trailing ` (os error N)` suffix and normalizes known transport error wording.
pub fn plain_error(raw: &str) -> String {
    let e = raw.trim();
    let e = match e.rfind(" (os error ") {
        Some(i) if e.ends_with(')') => &e[..i],
        _ => e,
    };
    opencode_kit::plain_error::plain_error(e)
}

/// Opening in external editors/terminals works on macOS, Windows, and Linux where the server shares
/// this machine's files.
pub fn can_open(host: &dyn OpenInHost) -> bool {
    cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")) && host.is_local_server()
}
/// Revealing a local file in the OS file manager works on every native desktop OS (Windows, macOS, Linux).
pub fn can_reveal(host: &dyn OpenInHost) -> bool { cfg!(not(target_arch = "wasm32")) && host.is_local_server() }

/// Loads the last picked app (`plugin.file` / `openInApp`) from host storage.
pub fn load(host: &mut dyn OpenInHost) {
    let saved = host.read_json(STORAGE_NS, STORAGE_KEY).and_then(|v| v.as_str().map(str::to_owned));
    host.open_in_mut().set_chosen(saved);
}

/// Starts background installed-app detection for `host`.
pub fn detect(host: &mut dyn OpenInHost) { host.open_in_mut().detect(); }

/// Resolves `rel` inside the active session's pinned physical working directory.
pub fn resolve_path(host: &dyn OpenInHost, rel: &str) -> Option<String> {
    let dir = host.active_session_physical_directory()?;
    Some(if dir.is_empty() { rel.to_owned() } else if rel.is_empty() { dir } else { format!("{}/{rel}", dir.trim_end_matches(['/', '\\'])) })
}

fn verify_and_launch(host: &mut dyn OpenInHost, app: &str, path: &str, force_reveal: bool) {
    let verified = match browser_policy::verify_local_path(path) {
        Ok(v) => v,
        Err(e) => {
            host.toast_fail(opencode_i18n::t!("rune.openIn.failed").to_owned(), plain_error(&e.to_string()));
            return;
        }
    };
    // Desktop's toolbar opens its panel's folder in the file manager; a file (or macOS bundle)
    // shows selected in its folder instead of opening in its default app.
    let reveal = force_reveal || !verified.is_dir || browser_policy::is_macos_bundle(&verified.path);
    // A file opens inside the session's folder, so the editor shows its project, not a lone file.
    let root = (!verified.is_dir && opens_project(app)).then(|| host.active_session_physical_directory()).flatten();
    host.open_in_mut().launch(app, verified.path, root, reveal && app == FINDER);
}

/// Opens `rel` in `app` (the file manager reveals it) and optionally remembers the choice.
pub fn open_app(host: &mut dyn OpenInHost, app: &str, rel: &str, remember: bool) { open_app_as(host, app, rel, remember, true); }

/// Like [`open_app`]; with `reveal` false the file manager opens a folder `rel` rather than
/// showing it selected in its parent, as toolbar split buttons and menus do.
pub fn open_app_as(host: &mut dyn OpenInHost, app: &str, rel: &str, remember: bool, reveal: bool) {
    let Some(path) = resolve_path(host, rel) else { return };
    if remember {
        host.open_in_mut().set_chosen(Some(app.to_owned()));
        if host.persists() { host.write_json(STORAGE_NS, STORAGE_KEY, &json!(app)); }
    }
    verify_and_launch(host, app, &path, reveal);
}

/// Opens `rel` in the currently remembered app when no launch is already running.
pub fn open_current(host: &mut dyn OpenInHost, rel: &str, remember: bool, reveal: bool) {
    if host.open_in().busy() { return; }
    let app = host.open_in().current().to_owned();
    open_app_as(host, &app, rel, remember, reveal);
}

/// `Workspace:OpenIn`: opens `path` (absolute, or inside the open session's folder) in `app`,
/// where the server shares this machine's files; a file shows selected in the file manager.
pub fn open_at(host: &mut dyn OpenInHost, app: &str, path: &str) {
    if !can_open(host) {
        return;
    }
    let open_in = host.open_in();
    open_in.request_detect();
    if !open_in.is_listed(app) || browser_policy::is_unc_or_device_path(path) {
        return;
    }
    let Some(path) = (if opencode_kit::path::is_absolute(path) { Some(path.to_owned()) } else { resolve_path(host, path) }) else {
        return;
    };
    verify_and_launch(host, app, &path, false);
}

/// Polls finished detection and launch work, reporting any launch error through `host.toast_fail`.
pub fn poll(host: &mut dyn OpenInHost) -> bool {
    // Every poll comes here: the state is written only when something arrived.
    let Some(arrived) = host.open_in().arrived() else { return false };
    let (changed, err) = host.open_in_mut().apply_arrived(arrived);
    if let Some(e) = err {
        host.toast_fail(opencode_i18n::t!("rune.openIn.failed").to_owned(), plain_error(&e));
    }
    changed
}

/// Installed `(id, label)` pairs when opening is available on this host, else empty.
pub fn apps(host: &dyn OpenInHost) -> Vec<(&'static str, &'static str)> {
    if can_open(host) { host.open_in().options() } else { Vec::new() }
}

/// Menu choices (`app:<id>`) for the host's installed apps when opening is available, marking the
/// current app when `with_current`.
pub fn menu_options(host: &dyn OpenInHost, with_current: bool) -> Vec<MenuOption> {
    if !can_open(host) {
        return Vec::new();
    }
    let open_in = host.open_in();
    let cur = open_in.current();
    open_in.request_detect();
    open_in
        .listed_pairs()
        .map(|(id, label)| MenuOption {
            id,
            item_id: format!("app:{id}"),
            label,
            icon: icon_of(id),
            checked: with_current && id == cur,
        })
        .collect()
}

/// The file manager's name (the first app), for "Reveal in …".
pub fn finder_label(host: &dyn OpenInHost) -> &'static str {
    host.open_in().finder_label()
}

/// Handles a menu selection (`"copy"` or `"app:<id>"`) for `rel`.
pub fn pick(host: &mut dyn OpenInHost, rel: &str, id: &str, reveal: bool, tx: &mut Tx) {
    if id == "copy" {
        // Join on the server's reported directory without touching local disk so remote and WSL
        // sessions (including mirrored loopback) copy cleanly; `resolve_path` stays local-only.
        if let Some(p) = host
            .active_session_directory()
            .map(|dir| opencode_kit::path::join(dir, rel))
            .filter(|p| !p.is_empty())
        {
            tx.copy(p.clone());
            host.toast_succeed(opencode_i18n::t!("common.copied").to_owned(), p);
        }
        return;
    }
    if let Some(app) = id.strip_prefix("app:") {
        open_app_as(host, app, rel, true, reveal);
    }
}

/// Builds a file drag payload for `rel` when the verified local file exists on disk.
pub fn drag_item(host: &dyn OpenInHost, rel: &str) -> Option<DragItem> {
    let raw = can_open(host).then(|| resolve_path(host, rel)).flatten()?;
    let verified = browser_policy::verify_local_path(&raw).ok()?;
    host.open_in().dragged.record(&verified.path, rel);
    Some(DragItem::new().file(verified.path).within_app())
}

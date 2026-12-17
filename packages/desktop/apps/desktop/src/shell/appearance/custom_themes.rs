//! Discovery and live reloading of user and project custom `desktop-theme.json` files on native
//! Desktop (`~/.config/opencode/themes/*.json` or `$OPENCODE_CONFIG_DIR/themes/*.json`, plus
//! `<active_project>/.opencode/themes/*.json`, with project themes overriding user themes by id).
//!
//! State lives per window in [`CUSTOM_THEMES`] (`opencode_kernel::StateSlots`, zero `App` fields)
//! behind an explicit [`State`] machine (`Unloaded` -> `Scanning` -> `Ready`). On `wasm32` this
//! module is a compile-clean no-op with zero filesystem or clock access.

#![forbid(unsafe_code)]

use opencode_kernel::Slot;
use rune::Tx;

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::State;

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(crate) struct State;

/// Per-window custom-theme discovery state machine slot (untracked mut so steady-state polls never
/// invalidate reactive view regions when the active project directory is unchanged).
pub(crate) static CUSTOM_THEMES: Slot<State> = Slot::new_untracked_mut();

/// Synchronously warms custom themes from the user config directory (and `--directory`, if given)
/// before `warm_launch_theme` activates the saved theme on startup.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn warm_initial() {
    native::warm_initial();
}

/// Ensures custom themes are hydrated synchronously on startup before `apply_appearance` paints
/// Frame 1 (reusing `warm_initial` when it already scanned the same project directory).
pub(crate) fn ensure_initial_loaded(app: &mut App) {
    #[cfg(not(target_arch = "wasm32"))]
    native::ensure_initial_loaded(app);
    #[cfg(target_arch = "wasm32")]
    let _ = app;
}

/// Synchronously rescans user and active-project custom themes before opening an immediate popup
/// theme menu (`App::open_theme_menu`).
pub(crate) fn rescan_sync(app: &mut App, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    native::rescan_sync(app, tx);
    #[cfg(target_arch = "wasm32")]
    let _ = (app, tx);
}

/// Schedules an asynchronous rescan of user and active-project custom theme directories (e.g. when
/// navigating to Settings › Appearance or opening the Theme Picker popover).
pub(crate) fn request_rescan(app: &mut App) {
    #[cfg(not(target_arch = "wasm32"))]
    native::request_rescan(app);
    #[cfg(target_arch = "wasm32")]
    let _ = app;
}

/// Polls in-flight custom theme scans and triggers a background rescan whenever the active local
/// project directory changes. Returns `true` when the registered custom theme catalog changed.
pub(crate) fn poll(app: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::poll(app, tx)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, tx);
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError, mpsc};

    use opencode_ui::themes::ThemeEntry;
    use rune::Tx;
    use serde_json::{Map, Value};

    use super::CUSTOM_THEMES;
    use crate::App;

    /// Upper bound on a single custom theme JSON file to guard against accidental huge files.
    const MAX_THEME_FILE_BYTES: u64 = 512 * 1024;

    /// One-shot launch warm token written by `warm_initial` and consumed via `.take()` in
    /// `ensure_initial_loaded` (and cleared by `rescan_sync` / `Effect::Apply`) so startup skips
    /// a duplicate scan for the same directory without going stale across project switches.
    static WARMED_LAUNCH_DIR: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

    pub(crate) struct ScanResult {
        scan_id: u64,
        project_dir: Option<PathBuf>,
        entries: Vec<ThemeEntry>,
    }

    struct SpawnJob {
        scan_id: u64,
        project_dir: Option<PathBuf>,
        tx: mpsc::Sender<ScanResult>,
    }

    pub(crate) enum PendingScan {
        None,
        Queued { project_dir: Option<PathBuf> },
    }

    #[derive(Default)]
    pub(crate) enum State {
        #[default]
        Unloaded,
        Scanning {
            scan_id: u64,
            project_dir: Option<PathBuf>,
            rx: mpsc::Receiver<ScanResult>,
            pending: PendingScan,
        },
        Ready {
            project_dir: Option<PathBuf>,
            last_scan_id: u64,
        },
    }

    enum Event {
        Hydrated {
            project_dir: Option<PathBuf>,
        },
        ProjectObserved {
            project_dir: Option<PathBuf>,
        },
        RescanRequested {
            project_dir: Option<PathBuf>,
        },
        ScanFinished {
            scan_id: u64,
            project_dir: Option<PathBuf>,
            entries: Vec<ThemeEntry>,
        },
        ScanAborted {
            scan_id: u64,
        },
    }

    enum Effect {
        None,
        Spawn(SpawnJob),
        Apply {
            entries: Vec<ThemeEntry>,
            follow_up: Option<SpawnJob>,
        },
    }

    fn begin_scan(scan_id: u64, project_dir: Option<PathBuf>) -> (State, SpawnJob) {
        let (tx, rx) = mpsc::channel();
        let next = State::Scanning {
            scan_id,
            project_dir: project_dir.clone(),
            rx,
            pending: PendingScan::None,
        };
        (next, SpawnJob { scan_id, project_dir, tx })
    }

    fn step(state: &mut State, event: Event) -> Effect {
        match (std::mem::take(state), event) {
            (State::Unloaded, Event::Hydrated { project_dir }) => {
                *state = State::Ready { project_dir, last_scan_id: 0 };
                Effect::None
            }
            (State::Ready { last_scan_id, .. }, Event::Hydrated { project_dir }) => {
                *state = State::Ready { project_dir, last_scan_id };
                Effect::None
            }
            (State::Scanning { scan_id, .. }, Event::Hydrated { project_dir }) => {
                *state = State::Ready { project_dir, last_scan_id: scan_id };
                Effect::None
            }
            (State::Unloaded, Event::ProjectObserved { project_dir } | Event::RescanRequested { project_dir }) => {
                let (next, job) = begin_scan(1, project_dir);
                *state = next;
                Effect::Spawn(job)
            }
            (State::Ready { project_dir: current, last_scan_id }, Event::ProjectObserved { project_dir }) => {
                if current == project_dir {
                    *state = State::Ready { project_dir: current, last_scan_id };
                    Effect::None
                } else {
                    let (next, job) = begin_scan(last_scan_id + 1, project_dir);
                    *state = next;
                    Effect::Spawn(job)
                }
            }
            (State::Ready { last_scan_id, .. }, Event::RescanRequested { project_dir }) => {
                let (next, job) = begin_scan(last_scan_id + 1, project_dir);
                *state = next;
                Effect::Spawn(job)
            }
            (State::Scanning { scan_id, project_dir: in_flight, rx, pending }, Event::ProjectObserved { project_dir }) => {
                let next_pending = match pending {
                    PendingScan::None if in_flight == project_dir => PendingScan::None,
                    _ => PendingScan::Queued { project_dir },
                };
                *state = State::Scanning { scan_id, project_dir: in_flight, rx, pending: next_pending };
                Effect::None
            }
            (State::Scanning { scan_id, project_dir: in_flight, rx, .. }, Event::RescanRequested { project_dir }) => {
                *state = State::Scanning {
                    scan_id,
                    project_dir: in_flight,
                    rx,
                    pending: PendingScan::Queued { project_dir },
                };
                Effect::None
            }
            (
                State::Scanning { scan_id: active_id, project_dir: in_flight, rx, pending },
                Event::ScanFinished { scan_id, project_dir, entries },
            ) => {
                if scan_id != active_id {
                    *state = State::Scanning { scan_id: active_id, project_dir: in_flight, rx, pending };
                    return Effect::None;
                }
                match pending {
                    PendingScan::None => {
                        *state = State::Ready { project_dir, last_scan_id: scan_id };
                        Effect::Apply { entries, follow_up: None }
                    }
                    PendingScan::Queued { project_dir: next_dir } => {
                        let (next, job) = begin_scan(scan_id + 1, next_dir);
                        *state = next;
                        Effect::Apply { entries, follow_up: Some(job) }
                    }
                }
            }
            (
                State::Scanning { scan_id: active_id, project_dir: in_flight, rx, pending },
                Event::ScanAborted { scan_id },
            ) => {
                if scan_id != active_id {
                    *state = State::Scanning { scan_id: active_id, project_dir: in_flight, rx, pending };
                    return Effect::None;
                }
                match pending {
                    PendingScan::None => {
                        *state = State::Ready { project_dir: in_flight, last_scan_id: scan_id };
                        Effect::None
                    }
                    PendingScan::Queued { project_dir: next_dir } => {
                        let (next, job) = begin_scan(scan_id + 1, next_dir);
                        *state = next;
                        Effect::Spawn(job)
                    }
                }
            }
            (prev, Event::ScanFinished { .. } | Event::ScanAborted { .. }) => {
                *state = prev;
                Effect::None
            }
        }
    }

    #[derive(serde::Deserialize)]
    struct DesktopThemeFile {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        name: Option<String>,
        light: opencode_plugin_spec::ThemeVariant,
        dark: opencode_plugin_spec::ThemeVariant,
    }

    fn variant_has_data(v: &opencode_plugin_spec::ThemeVariant) -> bool {
        v.seeds.is_some()
            || v.palette.is_some()
            || v.overrides.as_ref().is_some_and(|m| !m.is_empty())
            || v.v2_overrides.as_ref().is_some_and(|m| !m.is_empty())
    }

    fn valid_custom_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 128
            && id != opencode_ui::themes::CONTRAST
            && !id.contains(':')
            && !id.chars().any(char::is_control)
    }

    /// Resolves the global OpenCode themes folder matching CLI config discovery
    /// (`OPENCODE_CONFIG_DIR/themes`, else `<XDG_CONFIG_HOME || <home>/.config>/opencode/themes`).
    fn user_themes_dir() -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(custom).join("themes"));
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| rune::dirs::home_from(|k| std::env::var_os(k)).map(|home| home.join(".config")))?;
        Some(base.join("opencode").join("themes"))
    }

    fn parse_theme_file(path: &Path) -> Option<ThemeEntry> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_THEME_FILE_BYTES {
            return None;
        }
        let raw = std::fs::read_to_string(path).ok()?;
        let doc: DesktopThemeFile = serde_json::from_str(&raw).ok()?;
        if !variant_has_data(&doc.light) && !variant_has_data(&doc.dark) {
            return None;
        }
        let fallback_id = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let id = doc
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_id)
            .trim()
            .to_owned();
        if !valid_custom_id(&id) {
            return None;
        }
        let name = doc
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| id.clone(), str::to_owned);
        let light = opencode_plugin_runtime::theme::resolve_theme_variant(&doc.light, false);
        let dark = opencode_plugin_runtime::theme::resolve_theme_variant(&doc.dark, true);
        Some((id, name, [light, dark]))
    }

    type ThemePair = (String, [Map<String, Value>; 2]);

    fn scan_dir(dir: &Path, out: &mut BTreeMap<String, ThemePair>) {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = read_dir
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Some((id, name, tokens)) = parse_theme_file(&path) {
                out.insert(id, (name, tokens));
            }
        }
    }

    fn scan_entries(project_dir: Option<&Path>) -> Vec<ThemeEntry> {
        let mut merged = BTreeMap::new();
        if let Some(user_dir) = user_themes_dir() {
            scan_dir(&user_dir, &mut merged);
        }
        if let Some(proj) = project_dir {
            scan_dir(&proj.join(".opencode").join("themes"), &mut merged);
        }
        merged
            .into_iter()
            .map(|(id, (name, tokens))| (id, name, tokens))
            .collect()
    }

    fn active_project_dir(app: &App) -> Option<PathBuf> {
        if app.live() {
            let active = crate::servers::runtime::active(app);
            if !crate::servers::runtime::is_local_sidecar(active) {
                return None;
            }
        }
        let route = rune::Tracked::untracked(&app.route);
        let default_dir = rune::Tracked::untracked(&app.default_dir);
        let fallback = (!default_dir.is_empty()).then_some(default_dir.as_str());
        let dir = match route {
            crate::Route::Session { server, id } => app.route_session_dir(server, id).or(fallback),
            crate::Route::Draft(id) => rune::Tracked::untracked(&app.tabs)
                .iter()
                .find(|t| t.is_draft() && t.id == *id)
                .map(|t| t.directory.as_str())
                .filter(|d| !d.is_empty())
                .or(fallback),
            crate::Route::Home | crate::Route::Automations => fallback,
        };
        dir.filter(|d| !d.is_empty()).map(PathBuf::from)
    }

    fn spawn_job(app: &App, job: SpawnJob) {
        let waker = rune::Tracked::untracked(&app.waker).clone();
        rune::task::spawn("custom-themes-scan", move || {
            let entries = scan_entries(job.project_dir.as_deref());
            job.tx
                .send(ScanResult {
                    scan_id: job.scan_id,
                    project_dir: job.project_dir,
                    entries,
                })
                .ok();
            if let Some(w) = waker {
                w();
            }
        })
        .ok();
    }

    fn run_effect(app: &mut App, effect: Effect, tx: Option<&mut Tx>) -> bool {
        match effect {
            Effect::None => false,
            Effect::Spawn(job) => {
                spawn_job(app, job);
                false
            }
            Effect::Apply { entries, follow_up } => {
                let changed = opencode_ui::themes::sync_custom_themes(entries);
                *WARMED_LAUNCH_DIR.lock().unwrap_or_else(PoisonError::into_inner) = None;
                if changed {
                    crate::themes::set_active(app.effective_theme_id());
                    if let Some(tx) = tx {
                        tx.instant();
                    }
                }
                if let Some(job) = follow_up {
                    spawn_job(app, job);
                }
                changed
            }
        }
    }

    pub(super) fn warm_initial() {
        let dir = crate::arg("--directory").filter(|d| !d.is_empty()).map(PathBuf::from);
        let entries = scan_entries(dir.as_deref());
        opencode_ui::themes::sync_custom_themes(entries);
        *WARMED_LAUNCH_DIR.lock().unwrap_or_else(PoisonError::into_inner) = Some(dir);
    }

    pub(super) fn ensure_initial_loaded(app: &mut App) {
        let is_unloaded = matches!(
            app.kernel.slots.get_or_default_mut_untracked(&CUSTOM_THEMES),
            State::Unloaded
        );
        if !is_unloaded {
            return;
        }
        let project_dir = active_project_dir(app);
        let already_warmed = WARMED_LAUNCH_DIR
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .as_ref()
            == Some(&project_dir);
        if !already_warmed {
            let entries = scan_entries(project_dir.as_deref());
            if opencode_ui::themes::sync_custom_themes(entries) {
                crate::themes::set_active(app.effective_theme_id());
            }
        }
        let state = app.kernel.slots.get_or_default_mut_untracked(&CUSTOM_THEMES);
        let _ = step(state, Event::Hydrated { project_dir });
    }

    pub(super) fn rescan_sync(app: &mut App, tx: &mut Tx) {
        let project_dir = active_project_dir(app);
        let entries = scan_entries(project_dir.as_deref());
        let changed = opencode_ui::themes::sync_custom_themes(entries);
        *WARMED_LAUNCH_DIR.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if changed {
            crate::themes::set_active(app.effective_theme_id());
            tx.instant();
        }
        let state = app.kernel.slots.get_or_default_mut_untracked(&CUSTOM_THEMES);
        let _ = step(state, Event::Hydrated { project_dir });
    }

    pub(super) fn request_rescan(app: &mut App) {
        let project_dir = active_project_dir(app);
        let effect = {
            let state = app.kernel.slots.get_or_default_mut_untracked(&CUSTOM_THEMES);
            step(state, Event::RescanRequested { project_dir })
        };
        let _ = run_effect(app, effect, None);
    }

    pub(super) fn poll(app: &mut App, tx: &mut Tx) -> bool {
        let mut changed = false;
        let incoming = {
            let state = app.kernel.slots.get_or_default_mut_untracked(&CUSTOM_THEMES);
            match state {
                State::Scanning { scan_id, rx, .. } => match rx.try_recv() {
                    Ok(done) => Some(Event::ScanFinished {
                        scan_id: done.scan_id,
                        project_dir: done.project_dir,
                        entries: done.entries,
                    }),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => Some(Event::ScanAborted { scan_id: *scan_id }),
                },
                State::Unloaded | State::Ready { .. } => None,
            }
        };
        if let Some(event) = incoming {
            let effect = {
                let state = app.kernel.slots.get_or_default_mut_untracked(&CUSTOM_THEMES);
                step(state, event)
            };
            changed |= run_effect(app, effect, Some(tx));
        }
        let project_dir = active_project_dir(app);
        let effect = {
            let state = app.kernel.slots.get_or_default_mut_untracked(&CUSTOM_THEMES);
            step(state, Event::ProjectObserved { project_dir })
        };
        changed |= run_effect(app, effect, Some(tx));
        changed
    }
}

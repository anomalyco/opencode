//! First-launch default project creation and persistent onboarding state machine
//! (`packages/desktop/src/main/lifecycle/onboarding-machine.ts`, `onboarding.ts`,
//! `packages/desktop/src/renderer/onboarding/index.tsx`).

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::Slot;
use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::WakeKey;
#[cfg(not(target_arch = "wasm32"))]
use rune::machine::Effects;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::Route;

// Browser (`wasm32`) windows never launch fresh against a local sidecar or create `Documents`
// directories, so keep inert stubs here (`eligible_for_splash` stays native-only because its sole
// caller is native `shell/view/splash.rs`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn initialize_from_launch(_had_saved_windows: bool) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn eligible_for_onboarding(_s: &App) -> bool { false }

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn is_pending() -> bool { false }

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn poll(_s: &mut App, _tx: &mut Tx) -> bool { false }

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn first_launch(_s: &mut App, _tx: &mut Tx) {}

#[cfg(not(target_arch = "wasm32"))]
const SETTINGS_NS: &str = "opencode.settings";
#[cfg(not(target_arch = "wasm32"))]
const COMPLETE_KEY: &str = "firstLaunchOnboardingComplete";
/// Bounded cap for waiting on deferred/pending plugin server discovery so onboarding never stalls.
#[cfg(not(target_arch = "wasm32"))]
const PLUGIN_SOURCES_WAIT_CAP: Duration = Duration::from_millis(1_500);
/// Unique even ASCII `WakeKey` (`b"onb_src0"`, LSB `0`) for the plugin-server discovery wait cap.
#[cfg(not(target_arch = "wasm32"))]
const ONBOARD_SOURCES_WAKE_KEY: WakeKey = WakeKey::new(0x6f6e_625f_7372_6330);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SourcesWake {
    #[default]
    Unarmed,
    /// Requested in `first_launch` (whose `launch::setup` caller may discard `Tx::default()`);
    /// the next real `poll` confirms by arming the remaining cap or cancelling if settled.
    MaybeArmed,
    Armed,
}

/// Per-window armed state for [`ONBOARD_SOURCES_WAKE_KEY`] (lazy, untracked).
#[cfg(not(target_arch = "wasm32"))]
static SOURCES_WAKE_ARMED: Slot<Cell<SourcesWake>> = Slot::new_untracked_mut();

#[cfg(not(target_arch = "wasm32"))]
fn cancel_sources_wake(s: &App, tx: &mut Tx) {
    if let Some(slot) = s.kernel.slots.try_untracked(&SOURCES_WAKE_ARMED)
        && slot.replace(SourcesWake::Unarmed) != SourcesWake::Unarmed
    {
        tx.cancel_wake(ONBOARD_SOURCES_WAKE_KEY);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn arm_sources_wake(s: &mut App, delay: Duration, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&SOURCES_WAKE_ARMED).is_some_and(|slot| slot.get() == SourcesWake::Armed) {
        return;
    }
    s.kernel.slots.get_or_default_untracked(&SOURCES_WAKE_ARMED).set(SourcesWake::Armed);
    tx.wake_after_key(ONBOARD_SOURCES_WAKE_KEY, delay);
}

/// Whether a pending onboarding run is waiting for deferred/active plugin server discovery.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingWait {
    Idle,
    PluginSources { since: Instant },
    Settled,
}

/// Process-wide first-launch onboarding state machine
/// (`packages/desktop/src/main/lifecycle/onboarding-machine.ts`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    /// Startup has not yet decided whether this profile needs first-launch onboarding.
    #[default]
    Unknown,
    /// First-launch onboarding has not completed yet (`next_attempt` starts at 1).
    Pending { next_attempt: u32, wait: PendingWait },
    /// One window claimed the run and is creating the default project directory.
    Finishing { attempt: u32 },
    /// Onboarding completed (created the default project or observed existing profile state).
    Completed,
}

#[cfg(not(target_arch = "wasm32"))]
enum Event {
    Initialized { complete: bool },
    SyncedComplete,
    AwaitPluginSources { now: Instant },
    PluginSourcesReady,
    FinishRequested { directory: Option<PathBuf> },
    FinishSucceeded { attempt: u32 },
    FinishFailed { attempt: u32 },
}

#[cfg(not(target_arch = "wasm32"))]
enum Effect {
    MakeDirectory { attempt: u32, directory: PathBuf },
    PersistComplete,
}

#[cfg(not(target_arch = "wasm32"))]
const STATE_UNKNOWN: u8 = 0;
#[cfg(not(target_arch = "wasm32"))]
const STATE_PENDING: u8 = 1;
#[cfg(not(target_arch = "wasm32"))]
const STATE_COMPLETED: u8 = 2;
#[cfg(not(target_arch = "wasm32"))]
const STATE_FINISHING: u8 = 3;

/// Lock-free mirror of [`STATE`]; [`STATE_COMPLETED`] is strictly terminal once observed.
#[cfg(not(target_arch = "wasm32"))]
static ONBOARDING_STATE: AtomicU8 = AtomicU8::new(STATE_UNKNOWN);
#[cfg(not(target_arch = "wasm32"))]
static STATE: Mutex<State> = Mutex::new(State::Unknown);

#[cfg(not(target_arch = "wasm32"))]
fn mark_completed() {
    ONBOARDING_STATE.store(STATE_COMPLETED, Ordering::Release);
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_state_tag(state: State) {
    let tag = match state {
        State::Unknown => STATE_UNKNOWN,
        State::Pending { .. } => STATE_PENDING,
        State::Finishing { .. } => STATE_FINISHING,
        State::Completed => {
            mark_completed();
            return;
        }
    };
    let mut cur = ONBOARDING_STATE.load(Ordering::Relaxed);
    while cur != STATE_COMPLETED && cur != tag {
        match ONBOARDING_STATE.compare_exchange_weak(cur, tag, Ordering::Release, Ordering::Relaxed)
        {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Unknown, Event::Initialized { complete }) => {
            *state = if complete {
                State::Completed
            } else {
                State::Pending { next_attempt: 1, wait: PendingWait::Idle }
            };
            Effects::none()
        }
        (State::Unknown | State::Pending { .. }, Event::SyncedComplete) => {
            *state = State::Completed;
            Effects::none()
        }
        (State::Pending { next_attempt, wait: PendingWait::Idle }, Event::AwaitPluginSources { now }) => {
            *state = State::Pending { next_attempt, wait: PendingWait::PluginSources { since: now } };
            Effects::none()
        }
        (State::Pending { next_attempt, wait: PendingWait::PluginSources { .. } }, Event::PluginSourcesReady) => {
            *state = State::Pending { next_attempt, wait: PendingWait::Settled };
            Effects::none()
        }
        (State::Pending { .. }, Event::FinishRequested { directory: None }) => {
            *state = State::Completed;
            Effects::one(Effect::PersistComplete)
        }
        (State::Pending { next_attempt, .. }, Event::FinishRequested { directory: Some(directory) }) => {
            *state = State::Finishing { attempt: next_attempt };
            Effects::one(Effect::MakeDirectory { attempt: next_attempt, directory })
        }
        (State::Finishing { attempt }, Event::FinishSucceeded { attempt: done }) if attempt == done => {
            *state = State::Completed;
            Effects::one(Effect::PersistComplete)
        }
        (State::Finishing { attempt }, Event::FinishFailed { attempt: failed }) if attempt == failed => {
            *state = State::Pending { next_attempt: attempt.saturating_add(1), wait: PendingWait::Idle };
            Effects::none()
        }
        _ => Effects::none(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn dispatch(event: Event) -> Effects<Effect> {
    let mut guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let effects = step(&mut guard, event);
    sync_state_tag(*guard);
    effects
}

#[cfg(not(target_arch = "wasm32"))]
fn current_state() -> State {
    *STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(not(target_arch = "wasm32"))]
fn stored_complete() -> Option<bool> {
    let complete = crate::storage::json(SETTINGS_NS, COMPLETE_KEY).and_then(|v| v.as_bool());
    if complete == Some(true) {
        mark_completed();
    }
    complete
}

#[cfg(not(target_arch = "wasm32"))]
fn read_stored_from(st: &opencode_storage::Storage) -> Option<bool> {
    st.state().json::<bool>(SETTINGS_NS, COMPLETE_KEY)
}

#[cfg(not(target_arch = "wasm32"))]
fn persist_complete() {
    mark_completed();
    crate::storage::set_json(SETTINGS_NS, COMPLETE_KEY, &serde_json::Value::Bool(true));
}

/// Initializes the process-wide onboarding machine at launch from `opencode.settings` before
/// `windowIds` is written (`packages/desktop/src/main/lifecycle/onboarding.ts:24-48`).
///
/// Persists `firstLaunchOnboardingComplete = false` on a truly fresh profile once Stage B confirms
/// no Official Desktop seed is deferred, so an early close, sidecar failure, or `create_dir_all`
/// error on Launch #1 still retries onboarding on Launch #2.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn initialize_from_launch(had_saved_windows: bool) {
    if let Some(complete) = stored_complete() {
        for _ in dispatch(Event::Initialized { complete }) {}
        return;
    }
    for _ in dispatch(Event::Initialized { complete: had_saved_windows }) {}
    crate::storage::with_storage(move |st| {
        if crate::storage::seed_deferred() {
            // Leave the key unwritten while Official Desktop migration is deferred so Retry #2's
            // seed can insert `"true"` without conflicting with an earlier `"false"`.
            return;
        }
        match read_stored_from(st) {
            Some(true) => {
                for _ in dispatch(Event::SyncedComplete) {}
            }
            Some(false) => {}
            None => {
                let value = if had_saved_windows { "true" } else { "false" };
                st.state().set(SETTINGS_NS, COMPLETE_KEY, Arc::from(value));
            }
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn ensure_initialized(had_saved_windows: bool) {
    if current_state() != State::Unknown {
        return;
    }
    let complete = stored_complete().unwrap_or(had_saved_windows);
    for _ in dispatch(Event::Initialized { complete }) {}
}

#[cfg(not(target_arch = "wasm32"))]
fn drive_requested() -> bool {
    super::drive::requested()
}

/// Shared launch eligibility for first-launch onboarding: persisting main window attached to the
/// local sidecar, outside stories, Drive runs, disabled local server, and non-local `--server`.
#[cfg(not(target_arch = "wasm32"))]
fn window_eligible(s: &App) -> bool {
    s.persists()
        && !s.window.is_settings()
        && rune::Tracked::untracked(&s.fixture_run.stage).is_none()
        && !drive_requested()
        && !crate::servers::local_server_disabled()
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_if_ineligible(s: &App, tx: &mut Tx) {
    let on_empty_home = *rune::Tracked::untracked(&s.route) == Route::Home
        && rune::Tracked::untracked(&s.tabs).is_empty();
    if !on_empty_home
        || !window_eligible(s)
        || !s.checkout.keys_untracked_ref().any(crate::servers::runtime::is_local_sidecar)
    {
        cancel_sources_wake(s, tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn eligible_for_onboarding(s: &App) -> bool {
    window_eligible(s)
        && crate::servers::runtime::is_local_sidecar(crate::servers::runtime::active(s))
}

/// Real-time harness windows exercise the same first-launch splash as native windows.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn eligible_for_splash(s: &App) -> bool {
    (!crate::headless() || crate::realtime()) && eligible_for_onboarding(s)
}

/// Whether first-launch onboarding is still pending and not suppressed by a deferred Desktop seed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_pending() -> bool {
    if ONBOARDING_STATE.load(Ordering::Acquire) != STATE_PENDING
        || crate::storage::seed_deferred()
    {
        return false;
    }
    !(crate::storage::is_ready() && stored_complete() == Some(true))
}

#[cfg(not(target_arch = "wasm32"))]
fn non_empty_server_list(v: &serde_json::Value) -> bool {
    v.get("servers")
        .and_then(serde_json::Value::as_array)
        .or_else(|| v.as_array())
        .is_some_and(|list| !list.is_empty())
}

/// Non-blocking in-memory check for remembered or hydrated SSH/WSL plugin server inventories
/// before those plugin halves finish booting.
#[cfg(not(target_arch = "wasm32"))]
fn has_saved_plugin_servers() -> bool {
    crate::plugin_host::server_sources::remembers("ssh")
        || crate::plugin_host::server_sources::remembers("wsl")
        || [("plugin.ssh", "servers"), ("plugin.wsl", "servers")]
            .into_iter()
            .any(|(ns, key)| crate::storage::json(ns, key).as_ref().is_some_and(non_empty_server_list))
}

/// True while built-in server plugins are still queued in deferred post-first-frame boot or any
/// registered plugin server source has not finished its initial listing yet.
#[cfg(not(target_arch = "wasm32"))]
fn plugin_server_discovery_pending(s: &App) -> bool {
    let plugins = rune::Tracked::untracked(&s.plugins);
    plugins.is_deferred("ssh")
        || plugins.is_deferred("wsl")
        || !crate::plugin_host::server_sources::pending_sources().is_empty()
}

/// Resumes deferred first-launch evaluation once plugin server discovery settles or hits
/// [`PLUGIN_SOURCES_WAIT_CAP`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let State::Pending { wait: PendingWait::PluginSources { since }, .. } = current_state() else {
        cancel_sources_wake(s, tx);
        return false;
    };
    if !eligible_for_onboarding(s) {
        cancel_if_ineligible(s, tx);
        return false;
    }
    let on_empty_home = *rune::Tracked::untracked(&s.route) == Route::Home
        && rune::Tracked::untracked(&s.tabs).is_empty();
    let elapsed = Instant::now().saturating_duration_since(since);
    if !on_empty_home || !plugin_server_discovery_pending(s) || elapsed >= PLUGIN_SOURCES_WAIT_CAP {
        cancel_sources_wake(s, tx);
        for _ in dispatch(Event::PluginSourcesReady) {}
        first_launch(s, tx);
        return true;
    }
    arm_sources_wake(s, PLUGIN_SOURCES_WAIT_CAP.saturating_sub(elapsed), tx);
    false
}

/// A new profile's first window, on Home with no tabs and only the built-in sidecar server:
/// Desktop's first launch (`lifecycle/onboarding.ts`, `renderer/onboarding/index.tsx`) makes
/// `Documents/Default Project`, adds it as a project, and opens a new session draft there.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn first_launch(s: &mut App, tx: &mut Tx) {
    if !eligible_for_onboarding(s) {
        cancel_if_ineligible(s, tx);
        crate::view::splash::reveal_now(s, tx);
        return;
    }
    // The packet can arrive before the import report. Recheck all conditions after adoption
    // so a returning user never gets a default tab while Desktop's snapshot is unavailable.
    if !crate::storage::is_ready() {
        let deliver = s.deliverer();
        crate::storage::with_storage(move |_| deliver(Box::new(first_launch)));
        return;
    }
    super::flush_pending_beta_tabs(s, tx);
    if crate::storage::seed_deferred() {
        cancel_sources_wake(s, tx);
        crate::view::splash::reveal_now(s, tx);
        return;
    }
    if stored_complete() == Some(true) {
        cancel_sources_wake(s, tx);
        for _ in dispatch(Event::SyncedComplete) {}
        crate::view::splash::reveal_now(s, tx);
        return;
    }
    ensure_initialized(!s.window.fresh);
    let State::Pending { wait, .. } = current_state() else {
        cancel_sources_wake(s, tx);
        crate::view::splash::reveal_now(s, tx);
        return;
    };
    let only_sidecar = crate::servers::registry::list(s).iter().all(|e| e.key().is_sidecar())
        && !has_saved_plugin_servers();
    let on_empty_home = *s.route == Route::Home && s.tabs.is_empty();
    if on_empty_home && only_sidecar && plugin_server_discovery_pending(s) {
        match wait {
            PendingWait::Idle => {
                for _ in dispatch(Event::AwaitPluginSources { now: Instant::now() }) {}
                let slot = s.kernel.slots.get_or_default_untracked(&SOURCES_WAKE_ARMED);
                if slot.get() == SourcesWake::Unarmed {
                    slot.set(SourcesWake::MaybeArmed);
                }
                tx.wake_after_key(ONBOARD_SOURCES_WAKE_KEY, PLUGIN_SOURCES_WAIT_CAP);
                return;
            }
            PendingWait::PluginSources { .. } => return,
            PendingWait::Settled => {}
        }
    }
    cancel_sources_wake(s, tx);
    let should_trigger = on_empty_home && only_sidecar;
    let directory = if should_trigger {
        let Some(dir) = documents_dir().map(|d| d.join(opencode_i18n::t!("desktop.onboarding.defaultProject"))) else {
            crate::view::splash::reveal_now(s, tx);
            return;
        };
        Some(dir)
    } else {
        None
    };

    let effects = dispatch(Event::FinishRequested { directory });
    if effects.is_empty() {
        crate::view::splash::reveal_now(s, tx);
        return;
    }
    for effect in effects {
        match effect {
            Effect::PersistComplete => {
                persist_complete();
                crate::view::splash::reveal_now(s, tx);
            }
            Effect::MakeDirectory { attempt, directory } => match std::fs::create_dir_all(&directory) {
                Ok(()) => {
                    for done in dispatch(Event::FinishSucceeded { attempt }) {
                        if matches!(done, Effect::PersistComplete) {
                            persist_complete();
                        }
                    }
                    let dir = directory.to_string_lossy().into_owned();
                    let server = crate::servers::runtime::active(s).clone();
                    crate::projects::home::add(s, &server, vec![dir.clone()], tx);
                    s.new_session_in(&dir, tx);
                    if crate::auto_focus_composer(tx) {
                        s.composer.focused = true;
                    }
                    crate::view::splash::onboarding_settled(s, tx);
                }
                Err(err) => {
                    for _ in dispatch(Event::FinishFailed { attempt }) {}
                    crate::status_toast::fail(
                        s,
                        opencode_i18n::t!("common.requestFailed"),
                        err.to_string(),
                    );
                    crate::view::splash::reveal_now(s, tx);
                }
            },
        }
    }
}

/// The user's Documents folder, as Electron's `app.getPath("documents")` finds it; under the run's
/// own root when `RUNE_DIRS_ROOT` moves every folder the app writes.
#[cfg(not(target_arch = "wasm32"))]
fn documents_dir() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("RUNE_DIRS_ROOT").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(root).join("Documents"));
    }
    #[cfg(target_os = "windows")]
    return win_install::documents();
    #[cfg(not(target_os = "windows"))]
    {
        let home = rune::dirs::home()?;
        #[cfg(target_os = "linux")]
        if let Some(dir) = xdg_documents(&home) {
            return Some(dir);
        }
        Some(home.join("Documents"))
    }
}

/// `XDG_DOCUMENTS_DIR` from `user-dirs.dirs`, as GLib reads it (`"$HOME/…"`, `"${HOME}/…"`, or an
/// absolute path).
#[cfg(target_os = "linux")]
fn xdg_documents(home: &std::path::Path) -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let text = std::fs::read_to_string(config.join("user-dirs.dirs")).ok()?;
    let value = text.lines().find_map(|l| l.trim().strip_prefix("XDG_DOCUMENTS_DIR="))?.trim().trim_matches('"');
    let path = if value == "$HOME" || value == "${HOME}" {
        home.to_path_buf()
    } else if let Some(rest) = value.strip_prefix("$HOME/").or_else(|| value.strip_prefix("${HOME}/")) {
        home.join(rest.trim_start_matches('/'))
    } else {
        PathBuf::from(value)
    };
    (path.is_absolute() && path != home).then_some(path)
}

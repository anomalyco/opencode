//! OpenCode Drive's frontend (`OPENCODE_DRIVE`): the app runs headless, without a window, and
//! serves the simulation protocol's UI endpoint (`rune-drive`) so a Drive script can type, click,
//! read the element tree and capture the app's pixels, as it drives OpenCode's TUI.
//!
//! Drive passes `--server` (its isolated OpenCode) with `OPENCODE_SERVER_PASSWORD`,
//! `--directory` (its project) and `RUNE_DIRS_ROOT`, which moves every folder the app writes (its
//! database, logs and caches, `system::dirs`) under the run's artifacts, so nothing of a person's
//! profile is read or written. Onboarding doesn't run: `--server` lists Drive's server
//! (`onboarding::first_launch`); `connected` opens Drive's project instead.

use std::sync::{Mutex, OnceLock, PoisonError};

use rune::{AppSpec, Tx};

use crate::App;

/// Where a launch is in opening Drive's project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Not Drive's launch (or not started yet).
    Off,
    /// Serving Drive; the project opens once the server connects.
    Serving,
    /// The project's new session is open.
    Opened,
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Started,
    Connected,
}

/// What a transition asks the caller to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    None,
    OpenProject,
}

static PHASE: Mutex<Phase> = Mutex::new(Phase::Off);
static REQUESTED: OnceLock<bool> = OnceLock::new();

fn step(phase: &mut Phase, event: Event) -> Effect {
    match (*phase, event) {
        (Phase::Off, Event::Started) => {
            *phase = Phase::Serving;
            Effect::None
        }
        (Phase::Serving, Event::Connected) => {
            *phase = Phase::Opened;
            Effect::OpenProject
        }
        _ => Effect::None,
    }
}

fn send(event: Event) -> Effect {
    step(&mut PHASE.lock().unwrap_or_else(PoisonError::into_inner), event)
}

/// Whether this launch is Drive's: `OPENCODE_DRIVE` names a drive manifest.
pub fn requested() -> bool {
    *REQUESTED.get_or_init(|| {
        std::env::var_os("OPENCODE_DRIVE").is_some_and(|name| !name.is_empty())
    })
}

/// Runs the app under Drive until Drive ends the process.
pub fn run() {
    let manifest = match rune_drive::Manifest::from_env() {
        Some(Ok(manifest)) => manifest,
        Some(Err(error)) => fail(&error),
        None => fail("OPENCODE_DRIVE is not set"),
    };
    let drive = rune_drive::Drive::start(manifest, env!("CARGO_PKG_VERSION").to_owned())
        .unwrap_or_else(|error| fail(&format!("the drive endpoint: {error}")));
    send(Event::Started);
    // The server's first reads wait for `ready`, after the first frame, as a window's do.
    super::defer();
    let spec = AppSpec { families: crate::appearance::launch_families(), ..crate::spec(App::new) };
    rune::text::register_lazy_pua_fonts(crate::lazy_pua_fonts());
    let m = drive.manifest().clone();
    let text = rune::text::TextSystem::for_window(spec.fonts, spec.families);
    let mut rt = rune::Runtime::with_text((spec.init)(), spec.view, m.size, rune::Env::new(m.dark, m.scale), text);
    rt.set_virtual_row_cold_budget(crate::NATIVE_VIRTUAL_ROW_COLD_BUDGET.0, crate::NATIVE_VIRTUAL_ROW_COLD_BUDGET.1);
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    let waker = drive.waker();
    rt.set_live_waker(waker.clone());
    rt.use_clipboard(&rune::clipboard::memory());
    if let Some(setup) = spec.setup {
        let state = &mut rt.state;
        rune::text::lend(&mut rt.text, || setup(state, waker));
    }
    eprintln!("rune-drive: serving {}", drive.url());
    // A window's turns run in `servers::runtime`'s scope (`rune_app`'s `turn_scope`): the page's
    // server's copy of the session data is checked out for the turn and goes back after it.
    let scope = rune_drive::TurnScope { enter: crate::servers::runtime::enter, leave: crate::servers::runtime::leave };
    drive.run(rt, scope, |rt| {
        rt.update_if(|s, tx| {
            s.hydrate_deferred_launch();
            crate::storage::presented();
            super::ready(s, tx)
        });
    });
}

/// Connected to Drive's server: a new session in Drive's project (`--directory`), its composer
/// focused, as Desktop's first launch opens its default project (`onboarding`).
pub(super) fn connected(s: &mut App, tx: &mut Tx) {
    if send(Event::Connected) != Effect::OpenProject {
        return;
    }
    let Some(dir) = crate::arg("--directory") else { return };
    let server = crate::servers::runtime::active(s).clone();
    crate::projects::home::add(s, &server, vec![dir.clone()], tx);
    s.new_session_in(&dir, tx);
    s.composer.focused = true;
}

#[cold]
#[inline(never)]
fn fail(message: &str) -> ! {
    eprintln!("rune-drive: {message}");
    std::process::exit(1)
}

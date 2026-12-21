//! `Layout:OpenProject(serverKey, title)` (Desktop's `layout.project`, `ProjectRequestState` in
//! `runtime/plugin/host-layout-machine.ts`): desktop wiring over
//! `opencode_plugin_runtime::machines::ProjectRequest`.

pub use opencode_plugin_runtime::machines::{
    ProjectRequest as State, ProjectRequestEffect as Effect, ProjectRequestEvent as Event,
    step_project_request as step,
};
use rune::{Tracked, Tx, WakeKey};

use crate::App;

/// Unique even ASCII `WakeKey` (`b"proj_rqp"`, LSB `0`) for waiting `layout.project` expiry timers.
const PROJECT_REQ_WAKE_KEY: WakeKey = WakeKey::new(0x7072_6f6a_5f72_7170);

/// Per-window deadline currently armed under `PROJECT_REQ_WAKE_KEY`, kept in a lazy untracked
/// kernel slot so idle windows allocate nothing and `App` stays unchanged.
static ARMED_WAKE: opencode_kernel::Slot<Option<f64>> = opencode_kernel::Slot::new_untracked_mut();

fn waiting_due(app: &App) -> Option<f64> {
    match &Tracked::untracked(&app.plugins).project {
        State::Waiting { due, .. } => Some(*due),
        State::Idle => None,
    }
}

fn sync_wake(app: &mut App, now: f64, due: Option<f64>, tx: &mut Tx) {
    if now.is_finite()
        && let Some(at) = due.filter(|d| d.is_finite())
    {
        let clock = tx.clock();
        if app.kernel.slots.try_untracked(&ARMED_WAKE).copied().flatten().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
            return;
        }
        *app.kernel.slots.get_or_default_mut_untracked(&ARMED_WAKE) = Some(at);
        tx.wake_at_key(PROJECT_REQ_WAKE_KEY, at);
        return;
    }
    if app.kernel.slots.try_get_mut_untracked(&ARMED_WAKE).and_then(Option::take).is_some() {
        tx.cancel_wake(PROJECT_REQ_WAKE_KEY);
    }
}

/// The server key a plugin names: `local` is the app's own.
fn server_key(key: &str) -> opencode_kit::servers::ServerKey {
    if key == opencode_kit::servers::ServerScope::LOCAL { opencode_kit::servers::ServerKey::sidecar() } else { opencode_kit::servers::ServerKey::new(key) }
}

fn listed(key: &str) -> bool {
    let key = server_key(key);
    crate::servers::runtime::listed().iter().any(|l| l.key == key)
}

/// `layout.project(server, title)`.
pub fn request(app: &mut App, server: String, title: String, tx: &mut Tx) {
    let listed = listed(&server);
    let now = *app.clock;
    let host = &mut *app.plugins;
    let effects = step(&mut host.project, &mut host.project_attempt, Event::Request { server, title, listed, now });
    run(app, now, effects, tx);
}

/// `poll`: a waiting request's server was listed, or its time ran out.
pub fn poll(app: &mut App, tx: &mut Tx) {
    // Every poll comes here: the host is written only for a request waiting on its server.
    let Some(waiting) = waiting_due(app) else {
        if app.kernel.slots.try_untracked(&ARMED_WAKE).is_some_and(Option::is_some) {
            let now = *app.clock;
            sync_wake(app, now, None, tx);
        }
        return;
    };
    let now = *app.clock;
    let event = match &Tracked::untracked(&app.plugins).project {
        State::Waiting { server, .. } if listed(server) => Some(Event::Listed { server: server.clone() }),
        State::Waiting { attempt, due, .. } if now >= *due => Some(Event::Expire { attempt: *attempt }),
        _ => None,
    };
    let Some(event) = event else {
        sync_wake(app, now, Some(waiting), tx);
        return;
    };
    let host = &mut *app.plugins;
    let effects = step(&mut host.project, &mut host.project_attempt, event);
    run(app, now, effects, tx);
}

fn run(app: &mut App, now: f64, effects: Vec<Effect>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            Effect::ScheduleExpire(due) => {
                let earliest = [waiting_due(app), Some(due)]
                    .into_iter()
                    .flatten()
                    .filter(|d| d.is_finite())
                    .reduce(f64::min);
                sync_wake(app, now, earliest, tx);
            }
            Effect::OpenPicker { server, title } => {
                let due = waiting_due(app);
                sync_wake(app, now, due, tx);
                open_picker(app, &server_key(&server), title, tx);
            }
        }
    }
    let due = waiting_due(app);
    sync_wake(app, now, due, tx);
}

/// `useDirectoryPicker` (`projects::remote_picker`): this machine's folder dialog for a server
/// that shares its files, the server's own folder browser for another; the folder picked opens
/// as a project there, with a draft in it (`projects.add`, `tabs.newDraft`).
fn open_picker(app: &mut App, key: &opencode_kit::servers::ServerKey, title: String, tx: &mut Tx) {
    let title = if title.is_empty() { opencode_i18n::t!("command.project.open").to_owned() } else { title };
    let server = key.clone();
    crate::projects::remote_picker::pick_with(app, key, title, tx, move |h, dir, tx| {
        tx.instant();
        h.close_settings();
        h.switch_server(&server);
        crate::projects::open_project_dir(h, &dir, false, tx);
        h.open_draft_in(&server, &dir, tx);
        tx.settle();
    });
}

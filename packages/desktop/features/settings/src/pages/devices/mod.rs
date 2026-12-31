//! Settings › Devices: per-server paired workers, clients, and older devices (`GET /api/experimental/device`).

pub mod dialog;
pub mod machine;
pub mod qr;
pub mod requests;
pub mod view;
pub mod wire;

use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
use machine::{Effect, Event};

pub use dialog::dialog;
pub use machine::State;
pub use view::view;

pub fn load(host: &mut dyn SettingsHost) {
    let server = host.settings_pages().server.key.clone();
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::LoadRequested { server });
    run_effects_no_tx(host, effects);
}

pub fn leave(host: &mut dyn SettingsHost) {
    let was_open = !matches!(host.settings_pages().devices.pair, machine::PairPhase::Idle);
    let server = host.settings_pages().server.key.clone();
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::LeftPage { server });
    if was_open {
        host.on_overlay_closed(crate::DEVICE_PAIR_OVERLAY_ID);
    }
    run_effects_no_tx(host, effects);
}

pub fn on_event(host: &mut dyn SettingsHost) {
    if !host.settings_open() || host.settings_pages().page != super::Page::Devices {
        return;
    }
    let server = host.settings_pages().server.key.clone();
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::RefreshRequested { server });
    run_effects_no_tx(host, effects);
}

pub fn dispatch(host: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    tx.instant();
    let was_open = !matches!(host.settings_pages().devices.pair, machine::PairPhase::Idle);
    let effects = machine::step(&mut host.settings_pages_mut().devices, event);
    let now_open = !matches!(host.settings_pages().devices.pair, machine::PairPhase::Idle);
    if !was_open && now_open {
        host.on_overlay_opened(crate::DEVICE_PAIR_OVERLAY_ID, tx.focused().map(str::to_owned));
    } else if was_open && !now_open {
        host.on_overlay_closed(crate::DEVICE_PAIR_OVERLAY_ID);
    }
    for effect in effects {
        match effect {
            Effect::CopyText(text) => tx.copy(text),
            other => run_effect(host, other),
        }
    }
}

pub fn on_load_reply(host: &mut dyn SettingsHost, server: ServerKey, seq: u64, outcome: wire::DevicesLoadOutcome) {
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::LoadFinished { server, seq, outcome });
    run_effects_no_tx(host, effects);
}

pub fn on_pair_reply(host: &mut dyn SettingsHost, server: ServerKey, seq: u64, result: Result<wire::PairIssued, String>) {
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::PairSettled { server, seq, result });
    run_effects_no_tx(host, effects);
}

pub fn on_remove_reply(host: &mut dyn SettingsHost, server: ServerKey, device_id: String, result: Result<(), String>) {
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::RemoveSettled { server, device_id, result });
    run_effects_no_tx(host, effects);
}

fn run_effects_no_tx(host: &mut dyn SettingsHost, effects: Vec<Effect>) {
    for effect in effects {
        run_effect(host, effect);
    }
}

fn run_effect(host: &mut dyn SettingsHost, effect: Effect) {
    match effect {
        Effect::FetchDevices { server, seq } => {
            host.spawn_job(SettingsJob::ForServer {
                server: server.clone(),
                request: SettingsRequest::LoadDevices { server, seq },
            });
        }
        Effect::FetchPair { server, seq } => {
            host.spawn_job(SettingsJob::ForServer {
                server: server.clone(),
                request: SettingsRequest::PairDevice { server, seq },
            });
        }
        Effect::CancelRemotePair { server, id } => {
            host.spawn_job(SettingsJob::ForServer {
                server: server.clone(),
                request: SettingsRequest::CancelDevicePair { server, id },
            });
        }
        Effect::DeleteDevice { server, id } => {
            host.spawn_job(SettingsJob::ForServer {
                server: server.clone(),
                request: SettingsRequest::RemoveDevice { server, id },
            });
        }
        Effect::CopyText(_) => {}
    }
}

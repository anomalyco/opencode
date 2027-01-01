//! Settings › Link: per-server linked workers, clients, and older devices (`GET /api/experimental/device`).

pub mod dialog;
pub mod machine;
pub mod qr;
pub mod requests;
pub mod view;
pub mod wire;

use opencode_kit::servers::ServerKey;
use rune::{Tx, WakeKey};

use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
use machine::{Effect, Event};

pub use dialog::dialog;
pub use machine::State;
pub use view::view;

/// Keyed wake for live pairing status polling (`0x0700_0F00_...`, disjoint from other Settings wakes).
const PAIR_POLL_WAKE_KEY: WakeKey = WakeKey::new(0x0700_0F00_0000_0000);

pub fn load(host: &mut dyn SettingsHost) {
    let was_open = !matches!(host.settings_pages().devices.pair, machine::PairPhase::Idle);
    let server = host.settings_pages().server.key.clone();
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::LoadRequested { server });
    let now_open = !matches!(host.settings_pages().devices.pair, machine::PairPhase::Idle);
    if was_open && !now_open {
        host.on_overlay_closed(crate::DEVICE_PAIR_OVERLAY_ID);
    }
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
    if !host.settings_open() || host.settings_pages().page != super::Page::Link {
        return;
    }
    let server = host.settings_pages().server.key.clone();
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::RefreshRequested { server });
    run_effects_no_tx(host, effects);
}

/// Follows Settings' server when adding, removing or disabling one moves it without a pick.
fn follow(host: &mut dyn SettingsHost) -> bool {
    let st = host.settings_pages();
    if st.page != super::Page::Link || st.devices.active_server().is_none_or(|k| *k == st.server.key) {
        return false;
    }
    let key = st.server.key.clone();
    if !host.is_server_listed(&key) {
        return false;
    }
    host.switch_server(&key);
    load(host);
    true
}

pub fn on_reconnected(host: &mut dyn SettingsHost, server: &ServerKey) {
    let st = host.settings_pages();
    if host.settings_open() && st.page == super::Page::Link && st.server.key == *server {
        load(host);
    }
}

pub fn poll(host: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    if host.settings_open() && follow(host) {
        tx.instant();
        return true;
    }
    if !host.settings_open() || !host.settings_pages().devices.needs_poll() {
        return false;
    }
    let server = host.settings_pages().server.key.clone();
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::PollTick { server, now });
    let changed = !effects.is_empty();
    run_effects(host, effects, tx);
    changed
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
    run_effects(host, effects, tx);
}

pub fn on_load_reply(host: &mut dyn SettingsHost, server: ServerKey, seq: u64, outcome: wire::DevicesLoadOutcome) {
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::LoadFinished { server, seq, outcome });
    run_effects_no_tx(host, effects);
}

pub fn on_pair_reply(
    host: &mut dyn SettingsHost,
    server: ServerKey,
    seq: u64,
    result: Result<wire::PairIssued, String>,
    tx: &mut Tx,
) {
    let now = host.clock();
    let effects = machine::step(
        &mut host.settings_pages_mut().devices,
        Event::PairSettled { server, seq, result, now },
    );
    run_effects(host, effects, tx);
}

pub fn on_pair_poll_reply(
    host: &mut dyn SettingsHost,
    server: ServerKey,
    id: String,
    outcome: wire::PairPollOutcome,
    tx: &mut Tx,
) {
    let now = host.clock();
    let was_open = !matches!(host.settings_pages().devices.pair, machine::PairPhase::Idle);
    let before = host.settings_pages().devices.stamp();
    let effects = machine::step(
        &mut host.settings_pages_mut().devices,
        Event::PairPolled { server, id, outcome, now },
    );
    let now_open = !matches!(host.settings_pages().devices.pair, machine::PairPhase::Idle);
    if was_open && !now_open {
        host.on_overlay_closed(crate::DEVICE_PAIR_OVERLAY_ID);
    }
    if host.settings_pages().devices.stamp() != before {
        tx.instant();
    }
    run_effects(host, effects, tx);
}

pub fn on_remove_reply(host: &mut dyn SettingsHost, server: ServerKey, device_id: String, result: Result<(), String>) {
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::RemoveSettled { server, device_id, result });
    run_effects_no_tx(host, effects);
}

fn run_effects(host: &mut dyn SettingsHost, effects: Vec<Effect>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            Effect::CopyText(text) => tx.copy(text),
            Effect::SchedulePoll { due } => tx.wake_at_key(PAIR_POLL_WAKE_KEY, due),
            Effect::CancelPoll => tx.cancel_wake(PAIR_POLL_WAKE_KEY),
            other => run_effect(host, other),
        }
    }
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
        Effect::PollPair { server, id } => {
            host.spawn_job(SettingsJob::ForServer {
                server: server.clone(),
                request: SettingsRequest::PollDevicePair { server, id },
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
        Effect::CopyText(_) | Effect::SchedulePoll { .. } | Effect::CancelPoll => {}
    }
}

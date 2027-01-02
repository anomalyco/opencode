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

/// Whether any server enables OpenCode Link (`experimental.devices`), either from cached UI
/// flags or from a secondary server whose flag check succeeded when loading this page.
pub(crate) fn link_enabled(s: &dyn SettingsHost) -> bool {
    s.devices_enabled()
        || s.settings_pages().devices.loads.values().any(|phase| {
            matches!(phase, machine::LoadPhase::Ready { .. } | machine::LoadPhase::PolicyDenied { .. })
        })
}

/// Rail, search, and header title for [`super::Page::Link`]: `Link` when enabled on any server,
/// otherwise `Server` / `Servers` so stable builds keep server management without Link branding.
pub(crate) fn page_label(link_enabled: bool, multiple: bool) -> &'static str {
    if link_enabled {
        opencode_i18n::t!("rune.settings.tab.devices")
    } else if multiple {
        opencode_i18n::t!("settings.tab.servers")
    } else {
        opencode_i18n::t!("settings.section.server")
    }
}

/// Rail and search icon for [`super::Page::Link`].
pub(crate) fn page_icon(link_enabled: bool) -> &'static rune::Icon {
    if link_enabled { &rune_theme_opencode::icons::MONITOR } else { &rune_theme_opencode::icons::SERVER }
}

pub fn load(host: &mut dyn SettingsHost) {
    sync(host, true);
}

// Only rebuild the inventory when its sources change, not on every frame of a scroll.
fn sync(host: &mut dyn SettingsHost, refresh: bool) -> bool {
    let stamp = host.servers_inventory_stamp();
    if !refresh && host.settings_pages().devices.inventory_stamp == Some(stamp) {
        return false;
    }
    let reachable: Vec<ServerKey> = super::servers::inventory::list(host)
        .into_iter()
        // A listed server can precede its window checkout. Leave it absent so attachment starts the load.
        // Skip servers known to have `devices` off so opening Settings never fires a 403.
        .filter(|server| {
            super::servers::link_ready(host, server)
                && host.is_server_attached(&server.key)
                && host.devices_flag(&server.key) != Some(false)
        })
        .map(|server| server.key)
        .collect();
    let reenabled: Vec<ServerKey> = reachable
        .iter()
        .filter(|key| {
            host.devices_flag(key) == Some(true)
                && matches!(host.settings_pages().devices.loads.get(*key), Some(machine::LoadPhase::Disabled))
        })
        .cloned()
        .collect();
    let state = &mut host.settings_pages_mut().devices;
    for key in &reenabled {
        state.loads.remove(key);
    }
    state.inventory_stamp = Some(stamp);
    let was_open = state.pair_server.is_some();
    let effects = machine::step(state, Event::Inventory { reachable, refresh });
    if was_open && state.pair_server.is_none() {
        host.on_overlay_closed(crate::DEVICE_PAIR_OVERLAY_ID);
    }
    run_effects_no_tx(host, effects);
    true
}

pub fn leave(host: &mut dyn SettingsHost) {
    let state = &mut host.settings_pages_mut().devices;
    let was_open = state.pair_server.is_some();
    let effects = machine::step(state, Event::LeftPage);
    if was_open {
        host.on_overlay_closed(crate::DEVICE_PAIR_OVERLAY_ID);
    }
    run_effects_no_tx(host, effects);
}

pub fn on_event(host: &mut dyn SettingsHost) {
    if host.settings_open() && host.settings_pages().page == super::Page::Link {
        load(host);
    }
}

pub fn on_reconnected(host: &mut dyn SettingsHost, server: &ServerKey) {
    if host.settings_open() && host.settings_pages().page == super::Page::Link
        && host.is_server_attached(server)
        && host.devices_flag(server) != Some(false)
        && super::servers::inventory::list(host).iter().any(|s| &s.key == server && super::servers::link_ready(host, s))
    {
        let effects = machine::step(&mut host.settings_pages_mut().devices, Event::LoadRequested { server: server.clone() });
        run_effects_no_tx(host, effects);
    }
}

pub fn poll(host: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    if !host.settings_open() || host.settings_pages().page != super::Page::Link {
        return false;
    }
    let changed = sync(host, false);
    if changed {
        tx.instant();
    }
    if !host.settings_pages().devices.needs_poll() {
        return changed;
    }
    let effects = machine::step(&mut host.settings_pages_mut().devices, Event::PollTick { now });
    let changed = changed || !effects.is_empty();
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
            let check_flag = host.devices_flag(&server) != Some(true);
            host.spawn_job(SettingsJob::ForServer {
                server: server.clone(),
                request: SettingsRequest::LoadDevices { server, seq, check_flag },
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

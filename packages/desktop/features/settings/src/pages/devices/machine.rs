//! Explicit state machine for Settings › Devices: list loading, modal pairing lifecycle
//! (with 2s status polling), and device removal confirmation.

use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

use opencode_kit::servers::ServerKey;
use rune::OwnedIcon;

use super::qr::{build_qr_icon, custom_relays, is_loopback_url, qr_payload};
use super::wire::{DeviceInfo, DevicesLoadOutcome, PairIssued, PairPollOutcome};

pub const PAIR_POLL_INTERVAL_SECS: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CopiedField {
    MobileCode,
    Code,
    Command,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PollState {
    #[default]
    Unarmed,
    Armed { due: f64 },
    InFlight,
}

#[derive(Default)]
pub enum LoadPhase {
    #[default]
    Idle,
    Loading,
    Ready { devices: Vec<DeviceInfo> },
    Disabled,
    PolicyDenied { message: String },
    Error { message: String },
}

#[derive(Default)]
pub enum PairPhase {
    #[default]
    Idle,
    RequestingPair {
        seq: u64,
    },
    PairCode(Box<PairCodeData>),
    Ended {
        reason: String,
    },
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinTarget {
    Relay(String),
    Server(String),
}

pub struct PairCodeData {
    pub id: Option<String>,
    pub code: String,
    pub version: Option<String>,
    pub join_target: Option<JoinTarget>,
    pub qr: Option<OwnedIcon>,
    pub copied: Option<CopiedField>,
    pub poll: PollState,
}

fn resolve_join_target(issued: &PairIssued) -> Option<JoinTarget> {
    if issued.p2p_pairing && !issued.relays.is_empty() {
        return custom_relays(&issued.relays)
            .into_iter()
            .find_map(opencode_runtime::pairing::relay_url)
            .map(JoinTarget::Relay);
    }
    issued
        .urls
        .iter()
        .filter(|u| {
            u.trim()
                .split_once("://")
                .is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
                && !is_loopback_url(u)
        })
        .find_map(|u| opencode_runtime::pairing::server_address(u))
        .map(JoinTarget::Server)
}

#[derive(Default)]
pub enum RemovePhase {
    #[default]
    Idle,
    Confirming { server: ServerKey, device: Box<DeviceInfo> },
    Removing { server: ServerKey, device_id: String },
    Error { server: ServerKey, message: String },
}

impl RemovePhase {
    fn server(&self) -> Option<&ServerKey> {
        match self {
            Self::Idle => None,
            Self::Confirming { server, .. } | Self::Removing { server, .. } | Self::Error { server, .. } => Some(server),
        }
    }
}

#[derive(Default)]
pub struct State {
    pub loads: HashMap<ServerKey, LoadPhase>,
    pub pair_server: Option<ServerKey>,
    pub(super) inventory_stamp: Option<[u64; 6]>,
    pub pair: PairPhase,
    pub remove: RemovePhase,
    latest_load_seq: HashMap<ServerKey, u64>,
    next_seq: u64,
    rev: u64,
}

pub enum Event {
    LoadRequested { server: ServerKey },
    Inventory { reachable: Vec<ServerKey>, refresh: bool },
    LoadFinished { server: ServerKey, seq: u64, outcome: DevicesLoadOutcome },
    RequestPair { server: ServerKey },
    PairSettled { server: ServerKey, seq: u64, result: Result<PairIssued, String>, now: f64 },
    PollTick { now: f64 },
    PairPolled { server: ServerKey, id: String, outcome: PairPollOutcome, now: f64 },
    CopyPairField { field: CopiedField, text: String },
    CancelPair,
    DismissPair,
    AskRemove { server: ServerKey, device: DeviceInfo },
    CancelRemove,
    ConfirmRemove,
    RemoveSettled { server: ServerKey, device_id: String, result: Result<(), String> },
    LeftPage,
}

pub enum Effect {
    FetchDevices { server: ServerKey, seq: u64 },
    FetchPair { server: ServerKey, seq: u64 },
    PollPair { server: ServerKey, id: String },
    SchedulePoll { due: f64 },
    CancelPoll,
    CancelRemotePair { server: ServerKey, id: String },
    DeleteDevice { server: ServerKey, id: String },
    CopyText(String),
}

impl State {
    pub fn blur(&mut self) {}

    pub fn stamp(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.rev.hash(&mut h);
        h.finish()
    }

    pub fn needs_poll(&self) -> bool {
        matches!(&self.pair, PairPhase::PairCode(d) if d.id.as_ref().is_some_and(|s| !s.is_empty()))
    }

    fn fetch(&mut self, server: ServerKey, effects: &mut Vec<Effect>) {
        let seq = self.bump();
        self.latest_load_seq.insert(server.clone(), seq);
        if !matches!(self.loads.get(&server), Some(LoadPhase::Ready { .. })) {
            self.loads.insert(server.clone(), LoadPhase::Loading);
        }
        effects.push(Effect::FetchDevices { server, seq });
    }

    fn close_pair(&mut self, effects: &mut Vec<Effect>) {
        if let Some(server) = self.pair_server.take()
            && let Some(id) = self.active_pair_id()
        {
            effects.push(Effect::CancelRemotePair { server, id });
        }
        effects.push(Effect::CancelPoll);
        self.pair = PairPhase::Idle;
    }

    fn bump(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        self.next_seq
    }

    fn touch(&mut self) {
        self.rev = self.rev.wrapping_add(1);
    }

    fn active_pair_id(&self) -> Option<String> {
        match &self.pair {
            PairPhase::PairCode(data) => data.id.as_ref().filter(|s| !s.is_empty()).cloned(),
            _ => None,
        }
    }
}

pub fn step(state: &mut State, event: Event) -> Vec<Effect> {
    let mut effects = Vec::new();
    match event {
        Event::Inventory { reachable, refresh } => {
            let keep = |key: &ServerKey| reachable.contains(key);
            state.loads.retain(|key, _| keep(key));
            state.latest_load_seq.retain(|key, _| keep(key));
            if state.pair_server.as_ref().is_some_and(|key| !keep(key)) {
                state.close_pair(&mut effects);
            }
            if state.remove.server().is_some_and(|key| !keep(key)) {
                state.remove = RemovePhase::Idle;
            }
            for server in reachable {
                if refresh || !state.loads.contains_key(&server) {
                    state.fetch(server, &mut effects);
                }
            }
            state.touch();
        }
        Event::LoadRequested { server } => {
            state.fetch(server, &mut effects);
            state.touch();
        }
        Event::LoadFinished { server, seq, outcome } => {
            if state.latest_load_seq.get(&server) != Some(&seq) {
                return effects;
            }
            let phase = match outcome {
                DevicesLoadOutcome::Loaded(devices) => LoadPhase::Ready { devices },
                DevicesLoadOutcome::Disabled => LoadPhase::Disabled,
                DevicesLoadOutcome::PolicyDenied(message) => LoadPhase::PolicyDenied { message },
                DevicesLoadOutcome::Failed(message) => LoadPhase::Error { message },
            };
            state.loads.insert(server, phase);
            state.touch();
        }
        Event::RequestPair { server } => {
            state.close_pair(&mut effects);
            state.pair_server = Some(server.clone());
            let seq = state.bump();
            state.pair = PairPhase::RequestingPair { seq };
            effects.push(Effect::FetchPair { server, seq });
            state.touch();
        }
        Event::PairSettled { server, seq, result, now } => {
            if state.pair_server.as_ref() != Some(&server) || !matches!(state.pair, PairPhase::RequestingPair { seq: g } if g == seq) {
                if let Ok(issued) = result
                    && let Some(id) = issued.id.filter(|s| !s.is_empty())
                {
                    effects.push(Effect::CancelRemotePair { server, id });
                }
                return effects;
            }
            match result {
                Ok(issued) => {
                    let qr_relays: &[String] = if issued.p2p_pairing { &issued.relays } else { &[] };
                    let payload = qr_payload(&issued.code, &issued.urls, issued.hostname.as_deref(), qr_relays);
                    let qr = build_qr_icon(&payload);
                    let join_target = resolve_join_target(&issued);
                    let has_id = issued.id.as_ref().is_some_and(|s| !s.is_empty());
                    let poll = if has_id {
                        let due = now + PAIR_POLL_INTERVAL_SECS;
                        effects.push(Effect::SchedulePoll { due });
                        PollState::Armed { due }
                    } else {
                        PollState::Unarmed
                    };
                    state.pair = PairPhase::PairCode(Box::new(PairCodeData {
                        id: issued.id,
                        code: issued.code,
                        version: issued.version,
                        join_target,
                        qr,
                        copied: None,
                        poll,
                    }));
                }
                Err(message) => {
                    state.pair = PairPhase::Error { message };
                }
            }
            state.touch();
        }
        Event::PollTick { now } => {
            let Some(server) = state.pair_server.as_ref() else { return effects };
            if let PairPhase::PairCode(data) = &mut state.pair
                && let Some(id) = data.id.as_ref().filter(|s| !s.is_empty()).cloned()
            {
                match data.poll {
                    PollState::Unarmed => {
                        let due = now + PAIR_POLL_INTERVAL_SECS;
                        data.poll = PollState::Armed { due };
                        effects.push(Effect::SchedulePoll { due });
                    }
                    PollState::Armed { due } if now >= due => {
                        data.poll = PollState::InFlight;
                        effects.push(Effect::PollPair { server: server.clone(), id });
                    }
                    PollState::Armed { .. } | PollState::InFlight => {}
                }
            }
        }
        Event::PairPolled { server, id, outcome, now } => {
            if state.pair_server.as_ref() != Some(&server) {
                return effects;
            }
            let matches_current = matches!(
                &state.pair,
                PairPhase::PairCode(data) if data.id.as_deref() == Some(id.as_str())
            );
            if !matches_current {
                return effects;
            }
            match outcome {
                PairPollOutcome::Pending => {
                    if let PairPhase::PairCode(data) = &mut state.pair {
                        let due = now + PAIR_POLL_INTERVAL_SECS;
                        data.poll = PollState::Armed { due };
                        effects.push(Effect::SchedulePoll { due });
                    }
                }
                PairPollOutcome::Paired { .. } => {
                    effects.push(Effect::CancelPoll);
                    state.pair = PairPhase::Idle;
                    state.pair_server = None;
                    state.fetch(server, &mut effects);
                    state.touch();
                }
                PairPollOutcome::Ended { reason } => {
                    effects.push(Effect::CancelPoll);
                    state.pair = PairPhase::Ended { reason };
                    state.touch();
                }
            }
        }
        Event::CopyPairField { field, text } => {
            if let PairPhase::PairCode(data) = &mut state.pair {
                effects.push(Effect::CopyText(text));
                data.copied = Some(field);
                state.touch();
            }
        }
        Event::CancelPair | Event::DismissPair => {
            state.close_pair(&mut effects);
            state.touch();
        }
        Event::AskRemove { server, device } => {
            state.remove = RemovePhase::Confirming { server, device: Box::new(device) };
            state.touch();
        }
        Event::CancelRemove => {
            state.remove = RemovePhase::Idle;
            state.touch();
        }
        Event::ConfirmRemove => {
            let RemovePhase::Confirming { server, device } = &state.remove else { return effects };
            effects.push(Effect::DeleteDevice { server: server.clone(), id: device.id.clone() });
            state.remove = RemovePhase::Removing { server: server.clone(), device_id: device.id.clone() };
            state.touch();
        }
        Event::RemoveSettled { server, device_id, result } => {
            if !matches!(&state.remove, RemovePhase::Removing { server: key, device_id: id } if *key == server && *id == device_id) {
                return effects;
            }
            match result {
                Ok(()) => {
                    if let Some(LoadPhase::Ready { devices }) = state.loads.get_mut(&server) {
                        devices.retain(|d| d.id != device_id);
                    }
                    state.remove = RemovePhase::Idle;
                    state.fetch(server, &mut effects);
                }
                Err(message) => {
                    state.remove = RemovePhase::Error { server, message };
                }
            }
            state.touch();
        }
        Event::LeftPage => {
            state.close_pair(&mut effects);
            state.remove = RemovePhase::Idle;
            state.touch();
        }
    }
    effects
}

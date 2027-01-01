//! Explicit state machine for Settings › Devices: list loading, modal pairing lifecycle
//! (with 2s status polling), and device removal confirmation.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_kit::servers::ServerKey;
use rune::OwnedIcon;

use super::qr::{build_qr_icon, qr_payload};
use super::wire::{DeviceInfo, DevicesLoadOutcome, PairIssued, PairPollOutcome};

pub const PAIR_POLL_INTERVAL_SECS: f64 = 2.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PairTab {
    #[default]
    Mobile,
    Desktop,
    Cli,
    Worker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CopiedField {
    Words,
    Link,
    CliToken,
    CliConnect,
    Install,
    Join,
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
    Loading { server: ServerKey, seq: u64 },
    Ready { server: ServerKey, devices: Vec<DeviceInfo> },
    Disabled { server: ServerKey },
    PolicyDenied { server: ServerKey, message: String },
    Error { server: ServerKey, message: String },
}

#[derive(Default)]
pub enum PairPhase {
    #[default]
    Idle,
    RequestingPair {
        seq: u64,
    },
    PairCode(Box<PairCodeData>),
    Paired {
        device_name: Option<String>,
        cli_connect: Option<String>,
        copied: bool,
    },
    Ended {
        reason: String,
    },
    Error {
        message: String,
    },
}

pub struct PairCodeData {
    pub id: Option<String>,
    pub code: String,
    pub urls: Vec<String>,
    pub hostname: Option<String>,
    pub version: Option<String>,
    pub expires_in: u64,
    pub qr: Option<OwnedIcon>,
    pub tab: PairTab,
    pub copied: Option<CopiedField>,
    pub poll: PollState,
}

#[derive(Default)]
pub enum RemovePhase {
    #[default]
    Idle,
    Confirming { device: Box<DeviceInfo> },
    Removing { device_id: String },
    Error { message: String },
}

#[derive(Default)]
pub struct State {
    pub load: LoadPhase,
    pub pair: PairPhase,
    pub remove: RemovePhase,
    latest_load_seq: u64,
    next_seq: u64,
    rev: u64,
}

pub enum Event {
    LoadRequested { server: ServerKey },
    RefreshRequested { server: ServerKey },
    LoadFinished { server: ServerKey, seq: u64, outcome: DevicesLoadOutcome },
    RequestPair { server: ServerKey },
    PairSettled { server: ServerKey, seq: u64, result: Result<PairIssued, String>, now: f64 },
    PollTick { server: ServerKey, now: f64 },
    PairPolled { server: ServerKey, id: String, outcome: PairPollOutcome, now: f64 },
    SelectPairTab(PairTab),
    CopyPairField { field: CopiedField, text: String },
    CancelPair { server: ServerKey },
    DismissPair,
    AskRemove(DeviceInfo),
    CancelRemove,
    ConfirmRemove { server: ServerKey },
    RemoveSettled { server: ServerKey, device_id: String, result: Result<(), String> },
    LeftPage { server: ServerKey },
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

    pub fn active_server(&self) -> Option<&ServerKey> {
        match &self.load {
            LoadPhase::Idle => None,
            LoadPhase::Loading { server, .. }
            | LoadPhase::Ready { server, .. }
            | LoadPhase::Disabled { server }
            | LoadPhase::PolicyDenied { server, .. }
            | LoadPhase::Error { server, .. } => Some(server),
        }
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
        Event::LoadRequested { server } => {
            let switched = state.active_server() != Some(&server);
            if switched {
                if let Some(prev) = state.active_server().cloned()
                    && let Some(id) = state.active_pair_id()
                {
                    effects.push(Effect::CancelRemotePair { server: prev, id });
                }
                effects.push(Effect::CancelPoll);
                state.pair = PairPhase::Idle;
                state.remove = RemovePhase::Idle;
            }
            let seq = state.bump();
            state.latest_load_seq = seq;
            if switched || !matches!(state.load, LoadPhase::Ready { .. }) {
                state.load = LoadPhase::Loading { server: server.clone(), seq };
            }
            effects.push(Effect::FetchDevices { server, seq });
            state.touch();
        }
        Event::RefreshRequested { server } => {
            let seq = state.bump();
            state.latest_load_seq = seq;
            if !matches!(&state.load, LoadPhase::Ready { server: s, .. } if *s == server) {
                state.load = LoadPhase::Loading { server: server.clone(), seq };
            }
            effects.push(Effect::FetchDevices { server, seq });
            state.touch();
        }
        Event::LoadFinished { server, seq, outcome } => {
            if seq < state.latest_load_seq || state.active_server() != Some(&server) {
                return effects;
            }
            state.load = match outcome {
                DevicesLoadOutcome::Loaded(devices) => LoadPhase::Ready { server, devices },
                DevicesLoadOutcome::Disabled => LoadPhase::Disabled { server },
                DevicesLoadOutcome::PolicyDenied(message) => LoadPhase::PolicyDenied { server, message },
                DevicesLoadOutcome::Failed(message) => LoadPhase::Error { server, message },
            };
            state.touch();
        }
        Event::RequestPair { server } => {
            if let Some(id) = state.active_pair_id() {
                effects.push(Effect::CancelRemotePair { server: server.clone(), id });
            }
            effects.push(Effect::CancelPoll);
            let seq = state.bump();
            state.pair = PairPhase::RequestingPair { seq };
            effects.push(Effect::FetchPair { server, seq });
            state.touch();
        }
        Event::PairSettled { server, seq, result, now } => {
            if !matches!(state.pair, PairPhase::RequestingPair { seq: g } if g == seq) {
                if let Ok(issued) = result
                    && let Some(id) = issued.id.filter(|s| !s.is_empty())
                {
                    effects.push(Effect::CancelRemotePair { server, id });
                }
                return effects;
            }
            match result {
                Ok(issued) => {
                    let payload = qr_payload(&issued.code, &issued.urls, issued.hostname.as_deref());
                    let qr = build_qr_icon(&payload);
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
                        urls: issued.urls,
                        hostname: issued.hostname,
                        version: issued.version,
                        expires_in: issued.expires_in,
                        qr,
                        tab: PairTab::Mobile,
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
        Event::PollTick { server, now } => {
            if state.active_server() != Some(&server) {
                return effects;
            }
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
                        effects.push(Effect::PollPair { server, id });
                    }
                    PollState::Armed { .. } | PollState::InFlight => {}
                }
            }
        }
        Event::PairPolled { server, id, outcome, now } => {
            if state.active_server() != Some(&server) {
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
                PairPollOutcome::Paired { device_name } => {
                    let cli_connect = match &state.pair {
                        PairPhase::PairCode(data) if data.tab == PairTab::Cli => {
                            Some(super::dialog::cli_connect_command(&data.urls))
                        }
                        _ => None,
                    };
                    effects.push(Effect::CancelPoll);
                    state.pair = PairPhase::Paired { device_name, cli_connect, copied: false };
                    let seq = state.bump();
                    state.latest_load_seq = seq;
                    effects.push(Effect::FetchDevices { server, seq });
                    state.touch();
                }
                PairPollOutcome::Ended { reason } => {
                    effects.push(Effect::CancelPoll);
                    state.pair = PairPhase::Ended { reason };
                    state.touch();
                }
            }
        }
        Event::SelectPairTab(tab) => {
            if let PairPhase::PairCode(data) = &mut state.pair
                && data.tab != tab
            {
                data.tab = tab;
                data.copied = None;
                state.touch();
            }
        }
        Event::CopyPairField { field, text } => {
            match &mut state.pair {
                PairPhase::PairCode(data) => {
                    effects.push(Effect::CopyText(text));
                    data.copied = Some(field);
                    state.touch();
                }
                PairPhase::Paired { copied, .. } => {
                    effects.push(Effect::CopyText(text));
                    *copied = true;
                    state.touch();
                }
                _ => {}
            }
        }
        Event::CancelPair { server } => {
            if let Some(id) = state.active_pair_id() {
                effects.push(Effect::CancelRemotePair { server, id });
            }
            effects.push(Effect::CancelPoll);
            state.pair = PairPhase::Idle;
            state.touch();
        }
        Event::DismissPair => {
            effects.push(Effect::CancelPoll);
            state.pair = PairPhase::Idle;
            state.touch();
        }
        Event::AskRemove(device) => {
            state.remove = RemovePhase::Confirming { device: Box::new(device) };
            state.touch();
        }
        Event::CancelRemove => {
            state.remove = RemovePhase::Idle;
            state.touch();
        }
        Event::ConfirmRemove { server } => {
            let device_id = match &state.remove {
                RemovePhase::Confirming { device } => device.id.clone(),
                _ => return effects,
            };
            state.remove = RemovePhase::Removing { device_id: device_id.clone() };
            effects.push(Effect::DeleteDevice { server, id: device_id });
            state.touch();
        }
        Event::RemoveSettled { server, device_id, result } => {
            if state.active_server() != Some(&server) {
                return effects;
            }
            match result {
                Ok(()) => {
                    if let LoadPhase::Ready { server: s, devices } = &mut state.load
                        && *s == server
                    {
                        devices.retain(|d| d.id != device_id);
                    }
                    state.remove = RemovePhase::Idle;
                    let seq = state.bump();
                    state.latest_load_seq = seq;
                    effects.push(Effect::FetchDevices { server, seq });
                }
                Err(message) => {
                    state.remove = RemovePhase::Error { message };
                }
            }
            state.touch();
        }
        Event::LeftPage { server } => {
            if let Some(id) = state.active_pair_id() {
                effects.push(Effect::CancelRemotePair { server, id });
            }
            effects.push(Effect::CancelPoll);
            state.pair = PairPhase::Idle;
            state.remove = RemovePhase::Idle;
            state.touch();
        }
    }
    effects
}

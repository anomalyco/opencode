//! Explicit state machine for Settings › Devices: list loading, inline pairing code,
//! and device removal confirmation.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_kit::servers::ServerKey;

use super::wire::{DeviceInfo, DevicesLoadOutcome, PairIssued};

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
    PairCode {
        id: Option<String>,
        code: String,
        urls: Vec<String>,
        expires_in: u64,
        copied_words: bool,
        copied_link: bool,
    },
    Error {
        message: String,
    },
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
    next_seq: u64,
    rev: u64,
}

pub enum Event {
    LoadRequested { server: ServerKey },
    RefreshRequested { server: ServerKey },
    LoadFinished { server: ServerKey, seq: u64, outcome: DevicesLoadOutcome },
    RequestPair { server: ServerKey },
    PairSettled { server: ServerKey, seq: u64, result: Result<PairIssued, String> },
    CopyPairWords,
    CopyPairLink(String),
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
            PairPhase::PairCode { id: Some(id), .. } if !id.is_empty() => Some(id.clone()),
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
                state.pair = PairPhase::Idle;
                state.remove = RemovePhase::Idle;
            }
            let seq = state.bump();
            if switched || !matches!(state.load, LoadPhase::Ready { .. }) {
                state.load = LoadPhase::Loading { server: server.clone(), seq };
            }
            effects.push(Effect::FetchDevices { server, seq });
            state.touch();
        }
        Event::RefreshRequested { server } => {
            let seq = state.bump();
            if !matches!(&state.load, LoadPhase::Ready { server: s, .. } if *s == server) {
                state.load = LoadPhase::Loading { server: server.clone(), seq };
            }
            effects.push(Effect::FetchDevices { server, seq });
            state.touch();
        }
        Event::LoadFinished { server, seq, outcome } => {
            let current = match &state.load {
                LoadPhase::Loading { server: s, seq: g } => *s == server && *g == seq,
                LoadPhase::Ready { server: s, .. }
                | LoadPhase::Disabled { server: s }
                | LoadPhase::PolicyDenied { server: s, .. }
                | LoadPhase::Error { server: s, .. } => *s == server,
                LoadPhase::Idle => false,
            };
            if !current {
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
            let seq = state.bump();
            state.pair = PairPhase::RequestingPair { seq };
            effects.push(Effect::FetchPair { server, seq });
            state.touch();
        }
        Event::PairSettled { server: _, seq, result } => {
            if !matches!(state.pair, PairPhase::RequestingPair { seq: g } if g == seq) {
                return effects;
            }
            match result {
                Ok(issued) => {
                    state.pair = PairPhase::PairCode {
                        id: issued.id,
                        code: issued.code,
                        urls: issued.urls,
                        expires_in: issued.expires_in,
                        copied_words: false,
                        copied_link: false,
                    };
                }
                Err(message) => {
                    state.pair = PairPhase::Error { message };
                }
            }
            state.touch();
        }
        Event::CopyPairWords => {
            if let PairPhase::PairCode { code, copied_words, copied_link, .. } = &mut state.pair {
                effects.push(Effect::CopyText(code.clone()));
                *copied_words = true;
                *copied_link = false;
                state.touch();
            }
        }
        Event::CopyPairLink(link) => {
            if let PairPhase::PairCode { copied_words, copied_link, .. } = &mut state.pair {
                effects.push(Effect::CopyText(link));
                *copied_link = true;
                *copied_words = false;
                state.touch();
            }
        }
        Event::CancelPair { server } => {
            if let Some(id) = state.active_pair_id() {
                effects.push(Effect::CancelRemotePair { server, id });
            }
            state.pair = PairPhase::Idle;
            state.touch();
        }
        Event::DismissPair => {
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
            match result {
                Ok(()) => {
                    if let LoadPhase::Ready { server: s, devices } = &mut state.load
                        && *s == server
                    {
                        devices.retain(|d| d.id != device_id);
                    }
                    state.remove = RemovePhase::Idle;
                    let seq = state.bump();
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
            state.pair = PairPhase::Idle;
            state.remove = RemovePhase::Idle;
            state.touch();
        }
    }
    effects
}

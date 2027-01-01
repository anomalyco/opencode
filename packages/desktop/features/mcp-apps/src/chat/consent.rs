//! Explicit confirmation state machine for inbound MCP App `ui/message` requests.

use std::collections::VecDeque;

use opencode_kit::servers::ServerKey;

use super::parse::MessageImage;
use crate::protocol::RpcId;
use crate::state::ViewKey;

const MAX_QUEUED_MESSAGES: usize = 8;

pub(super) struct PendingMessage {
    pub(super) attempt: u64,
    pub(super) key: ViewKey,
    pub(super) token: String,
    pub(super) id: RpcId,
    pub(super) mcp_server: String,
    pub(super) resource_uri: String,
    pub(super) text: String,
    pub(super) images: Vec<MessageImage>,
    /// One preview per image, decoded only once this request is the one being asked.
    pub(super) thumbs: Vec<Option<Thumb>>,
}

/// A small decoded preview of an attached image and the image's own pixel size.
pub(super) struct Thumb {
    pub(super) image: rune::Image,
    pub(super) size: [u32; 2],
}

#[cfg(feature = "perf-monitor")]
impl PendingMessage {
    pub(super) fn estimated_bytes(&self) -> usize {
        self.key.session.capacity()
            + self.key.tab_id.capacity()
            + self.token.capacity()
            + self.mcp_server.capacity()
            + self.resource_uri.capacity()
            + self.text.capacity()
            + self.images.iter().map(|i| i.bytes.len()).sum::<usize>()
            + self.thumbs.iter().flatten().map(|t| t.image.decoded_bytes()).sum::<usize>()
    }
}

#[derive(Default)]
pub(super) enum ConsentState {
    #[default]
    Idle,
    Asking {
        current: Box<PendingMessage>,
        queued: VecDeque<PendingMessage>,
    },
}

pub(super) enum PurgeScope<'a> {
    All,
    Server(&'a ServerKey),
    Session(&'a ServerKey, &'a str),
    Views(&'a [ViewKey]),
}

impl PurgeScope<'_> {
    fn matches(&self, key: &ViewKey) -> bool {
        match self {
            Self::All => true,
            Self::Server(srv) => key.server == **srv,
            Self::Session(srv, sid) => key.server == **srv && key.session == *sid,
            Self::Views(keys) => keys.contains(key),
        }
    }
}

pub(super) enum ConsentEvent<'a> {
    Request(Box<PendingMessage>),
    Approve { attempt: u64, allow_session: bool },
    Decline { attempt: u64 },
    DeclineCurrent,
    Purge(PurgeScope<'a>),
}

pub(super) enum ConsentEffect {
    FocusCancel,
    Send { msg: Box<PendingMessage>, allow_session: bool },
    Reject { token: String, id: RpcId },
}

fn advance(queued: &mut VecDeque<PendingMessage>, effects: &mut Vec<ConsentEffect>) -> ConsentState {
    let Some(next) = queued.pop_front() else { return ConsentState::Idle };
    effects.push(ConsentEffect::FocusCancel);
    ConsentState::Asking { current: Box::new(next), queued: std::mem::take(queued) }
}

pub(super) fn step_consent(state: &mut ConsentState, event: ConsentEvent<'_>) -> Vec<ConsentEffect> {
    let mut effects = Vec::new();
    match event {
        ConsentEvent::Request(msg) => match state {
            ConsentState::Idle => {
                *state = ConsentState::Asking { current: msg, queued: VecDeque::new() };
                effects.push(ConsentEffect::FocusCancel);
            }
            ConsentState::Asking { current, queued } => {
                // One pending prompt per view prevents stacking a hidden message behind a benign one.
                let dup = current.key == msg.key || queued.iter().any(|q| q.key == msg.key);
                if dup || queued.len() >= MAX_QUEUED_MESSAGES {
                    effects.push(ConsentEffect::Reject { token: msg.token, id: msg.id });
                } else {
                    queued.push_back(*msg);
                }
            }
        },
        ConsentEvent::Approve { attempt, allow_session } => {
            if !matches!(state, ConsentState::Asking { current, .. } if current.attempt == attempt) {
                return effects;
            }
            if let ConsentState::Asking { current, mut queued } = std::mem::take(state) {
                effects.push(ConsentEffect::Send { msg: current, allow_session });
                *state = advance(&mut queued, &mut effects);
            }
        }
        ConsentEvent::Decline { attempt } => {
            if !matches!(state, ConsentState::Asking { current, .. } if current.attempt == attempt) {
                return effects;
            }
            if let ConsentState::Asking { current, mut queued } = std::mem::take(state) {
                effects.push(ConsentEffect::Reject { token: current.token, id: current.id });
                *state = advance(&mut queued, &mut effects);
            }
        }
        ConsentEvent::DeclineCurrent => {
            if let ConsentState::Asking { current, mut queued } = std::mem::take(state) {
                effects.push(ConsentEffect::Reject { token: current.token, id: current.id });
                *state = advance(&mut queued, &mut effects);
            }
        }
        ConsentEvent::Purge(scope) => {
            let ConsentState::Asking { current, queued } = std::mem::take(state) else { return effects };
            let mut kept = VecDeque::with_capacity(queued.len());
            for item in queued {
                if scope.matches(&item.key) {
                    effects.push(ConsentEffect::Reject { token: item.token, id: item.id });
                } else {
                    kept.push_back(item);
                }
            }
            if scope.matches(&current.key) {
                effects.push(ConsentEffect::Reject { token: current.token, id: current.id });
                *state = advance(&mut kept, &mut effects);
            } else {
                *state = ConsentState::Asking { current, queued: kept };
            }
        }
    }
    effects
}

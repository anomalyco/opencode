//! What a subscriber to the server's spaces takes from the stream.

use rune_core::Waker;

use super::{EventHub, EventReceiver, SendOutcome, Sub, Wakes};
use crate::client::Incoming;

/// [`super::Sub::only`] of a subscriber to spaces: a prefix, not one event's type.
pub(super) const SPACES: &str = "experimental.space.";

const CONNECTED: &str = "server.connected";

/// Whether a subscriber to spaces takes the event.
pub(super) fn takes(ty: &str) -> bool {
    ty == CONNECTED || ty.starts_with(SPACES)
}

/// Keeps the stream's `server.connected`, which names it.
pub(super) fn note_connected(connected: &mut Option<Box<Incoming>>, m: &Incoming) {
    if matches!(m, Incoming::Event { ty, .. } if ty == CONNECTED) {
        *connected = Some(Box::new(m.clone()));
    }
}

/// Tells a new subscriber to spaces which stream is open, if one is.
pub(super) fn name_stream(sub: &Sub, connected: Option<&Incoming>, wakes: &mut Wakes, retired: &mut Vec<Incoming>) {
    if sub.only == Some(SPACES)
        && let Some(m) = connected
        && matches!(sub.send_one_cloned(m, true, retired), SendOutcome::Sent)
    {
        wakes.push(sub.wake.clone());
    }
}

impl EventHub {
    /// Every space's changes, and the `server.connected` naming the stream they come on, the open
    /// stream's included.
    pub(in crate::client) fn subscribe_spaces(&self, wake: Waker) -> EventReceiver {
        self.add(wake, Some(SPACES))
    }
}

//! Server-stamped replay origin,
//! keyed wake constant, and retry backoff for `#[rune::split("narrow")]`
//! (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::Weak;

use opencode_kit::servers::ServerKey;
use rune::tracked::Paused;
use rune::{Tx, WakeKey};

use crate::App;
use crate::surfaces::split::ActionOrigin;

/// Unique even ASCII `WakeKey` (`b"narrow\0\0"`, LSB `0`, disjoint from `cold_pack`'s odd `| 1`
/// hashed keys, dynamic `0x0100_...`/`0x0200_...` allocators, and all other split wake keys).
pub(super) const NARROW_WAKE_KEY: WakeKey = WakeKey::new(0x6e61_7272_6f77_0000);
const RETRY_BASE_SECS: f64 = 5.0;
const RETRY_MAX_SECS: f64 = 60.0;

pub(super) fn backoff_secs(attempt: u32) -> f64 {
    (RETRY_BASE_SECS * f64::from(1u32 << attempt.min(4))).min(RETRY_MAX_SECS)
}

pub(super) fn schedule_later(s: &App, run: fn(&mut App, &mut Tx)) {
    let _paused = Paused::new();
    s.later(Box::new(run));
}

/// `ActionOrigin` paired with the exact active `ServerKey` and live `ServerJobs` `Weak<()>` token
/// so deferred replay verifies `Weak::ptr_eq` against the current server generation rather than
/// relying solely on token liveness, base URL, and `same_peer_key`.
pub(super) struct StampedOrigin {
    origin: ActionOrigin,
    server: ServerKey,
    token: Weak<()>,
}

impl StampedOrigin {
    pub(super) fn capture(s: &App) -> Self {
        Self::capture_for_session(s, None)
    }

    pub(super) fn capture_for_session(s: &App, target_sid: Option<&str>) -> Self {
        Self {
            origin: ActionOrigin::capture_for_session(s, target_sid),
            server: s.checkout.active_untracked().clone(),
            token: s.server_jobs_token(),
        }
    }

    fn matches_server(&self, s: &App) -> bool {
        self.origin.matches_server(s)
            && *s.checkout.active_untracked() == self.server
            && self.token.upgrade().is_some()
            && Weak::ptr_eq(&self.token, &s.server_jobs_token())
    }

    pub(super) fn matches_target_session(&self, s: &App, sid: &str) -> bool {
        self.matches_server(s) && self.origin.matches_target_session(s, sid)
    }

    pub(super) fn matches_foreground(&self, s: &App) -> bool {
        self.matches_server(s) && self.origin.matches_foreground(s)
    }
}

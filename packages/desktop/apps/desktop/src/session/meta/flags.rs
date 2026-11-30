//! Server UI feature flags (`GET /api/experimental/flag?location[directory]=...`,
//! `packages/client/src/solid/data.ts:147-173,237-265`, `packages/client/test/solid-flag.test.ts`).
//!
//! Explicit per-`(server, canonical_dir)` state machine:
//! `Idle -> Pending -> Loaded(map) | Retry { at_ms, attempt, previous }`, plus `Dormant(map)`
//! after `location.shutdown` (kept until `config.updated` or an explicit sync, never woken by
//! reconnect). Directory keys normalize Windows separators/drive-letter case and alias requested
//! paths to the server-returned canonical `location.directory`.

use std::collections::{BTreeMap, HashMap};

use opencode_kit::client::{FlagsOutcome, Request};
use opencode_kit::servers::ServerKey;

use crate::{App, Route, Source};

/// Per-window resolved server UI feature flags, stored in `opencode_kernel::StateSlots`.
pub(crate) static FLAGS: opencode_kernel::Slot<LocationFlags> = opencode_kernel::Slot::new();

const BASE_RETRY_MS: i64 = 2_000;
const MAX_RETRY_MS: i64 = 30_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum FlagEntry {
    #[default]
    Idle,
    Pending {
        attempt: u8,
        previous: Option<BTreeMap<String, bool>>,
    },
    Loaded(BTreeMap<String, bool>),
    /// Invalidated by `location.shutdown`; keeps last values without refetching on reconnect.
    Dormant(BTreeMap<String, bool>),
    /// Transient transport/5xx/location error; retries with bounded exponential backoff.
    Retry {
        at_ms: i64,
        attempt: u8,
        previous: Option<BTreeMap<String, bool>>,
    },
}

impl FlagEntry {
    fn map(&self) -> Option<&BTreeMap<String, bool>> {
        match self {
            FlagEntry::Loaded(m) | FlagEntry::Dormant(m) => Some(m),
            FlagEntry::Pending { previous, .. } | FlagEntry::Retry { previous, .. } => previous.as_ref(),
            FlagEntry::Idle => None,
        }
    }

    fn take_previous(self) -> Option<BTreeMap<String, bool>> {
        match self {
            FlagEntry::Loaded(m) | FlagEntry::Dormant(m) => Some(m),
            FlagEntry::Pending { previous, .. } | FlagEntry::Retry { previous, .. } => previous,
            FlagEntry::Idle => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    server: ServerKey,
    directory: Option<String>,
}

#[derive(Default)]
pub(crate) struct LocationFlags {
    entries: HashMap<Key, FlagEntry>,
    /// Maps normalized requested directory -> normalized canonical `location.directory`.
    aliases: HashMap<(ServerKey, String), String>,
    /// Preserves raw directory string to send back to the server on refresh.
    raw_dirs: HashMap<Key, String>,
}

impl LocationFlags {
    fn resolve_key(&self, server: &ServerKey, dir: Option<&str>) -> Key {
        let Some(norm) = dir.and_then(normalize_dir) else {
            return Key { server: server.clone(), directory: None };
        };
        let canonical = self.aliases.get(&(server.clone(), norm.clone())).cloned().unwrap_or(norm);
        Key { server: server.clone(), directory: Some(canonical) }
    }
}

enum Event {
    Ensure { server: ServerKey, raw_dir: Option<String>, now_ms: i64 },
    Answered { server: ServerKey, raw_dir: Option<String>, outcome: FlagsOutcome, now_ms: i64 },
    ConfigUpdated { server: ServerKey, raw_dir: Option<String> },
    LocationShutdown { server: ServerKey, raw_dir: String },
    ServerReconnected(ServerKey),
}

enum Effect {
    Fetch(Option<String>),
}

fn retry_delay_ms(attempt: u8) -> i64 {
    let shift = u32::from(attempt.saturating_sub(1).min(4));
    (BASE_RETRY_MS << shift).min(MAX_RETRY_MS)
}

fn step(state: &mut LocationFlags, event: Event) -> Vec<Effect> {
    match event {
        Event::Ensure { server, raw_dir, now_ms } => {
            let key = state.resolve_key(&server, raw_dir.as_deref());
            let retry_attempt = match state.entries.get(&key) {
                None | Some(FlagEntry::Idle) => Some(0),
                Some(FlagEntry::Retry { at_ms, attempt, .. }) if now_ms >= *at_ms => Some(*attempt),
                Some(FlagEntry::Pending { .. } | FlagEntry::Loaded(_) | FlagEntry::Dormant(_) | FlagEntry::Retry { .. }) => None,
            };
            let Some(attempt) = retry_attempt else {
                return Vec::new();
            };
            let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
            if let Some(raw) = &raw_dir {
                state.raw_dirs.insert(key.clone(), raw.clone());
            }
            state.entries.insert(key, FlagEntry::Pending { attempt, previous });
            vec![Effect::Fetch(raw_dir)]
        }
        Event::Answered { server, raw_dir, outcome, now_ms } => {
            let req_norm = raw_dir.as_deref().and_then(normalize_dir);
            let req_key = state.resolve_key(&server, raw_dir.as_deref());
            let prev_entry = state.entries.remove(&req_key);
            let (attempt, previous) = match prev_entry {
                Some(FlagEntry::Pending { attempt, previous }) => (attempt, previous),
                Some(other) => (0, other.take_previous()),
                None => (0, None),
            };
            match outcome {
                FlagsOutcome::Loaded { canonical, flags } => {
                    let canon_norm = canonical.as_deref().and_then(normalize_dir);
                    match (&req_norm, &canon_norm) {
                        (Some(req), Some(canon)) => {
                            if req != canon {
                                state.aliases.insert((server.clone(), req.clone()), canon.clone());
                            }
                            let store_key = Key { server: server.clone(), directory: Some(canon.clone()) };
                            if let Some(raw) = canonical.or(raw_dir) {
                                state.raw_dirs.insert(store_key.clone(), raw);
                            }
                            state.entries.insert(store_key, FlagEntry::Loaded(flags));
                        }
                        (None, Some(canon)) => {
                            // Keep the default (None) entry populated so route-less polls don't refetch,
                            // and also seed the server's canonical directory entry.
                            let canon_key = Key { server: server.clone(), directory: Some(canon.clone()) };
                            if let Some(raw) = canonical {
                                state.raw_dirs.insert(canon_key.clone(), raw);
                            }
                            state.entries.insert(canon_key, FlagEntry::Loaded(flags.clone()));
                            state.entries.insert(req_key, FlagEntry::Loaded(flags));
                        }
                        _ => {
                            if let Some(raw) = canonical.or(raw_dir) {
                                state.raw_dirs.insert(req_key.clone(), raw);
                            }
                            state.entries.insert(req_key, FlagEntry::Loaded(flags));
                        }
                    }
                }
                FlagsOutcome::Unsupported => {
                    state.entries.insert(req_key, FlagEntry::Loaded(BTreeMap::new()));
                }
                FlagsOutcome::Failed => {
                    let next_attempt = attempt.saturating_add(1);
                    let at_ms = now_ms.saturating_add(retry_delay_ms(next_attempt));
                    state.entries.insert(req_key, FlagEntry::Retry { at_ms, attempt: next_attempt, previous });
                }
            }
            Vec::new()
        }
        Event::ConfigUpdated { server, raw_dir } => {
            if let Some(raw) = raw_dir {
                let key = state.resolve_key(&server, Some(&raw));
                let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
                state.raw_dirs.insert(key.clone(), raw.clone());
                state.entries.insert(key, FlagEntry::Pending { attempt: 0, previous });
                return vec![Effect::Fetch(Some(raw))];
            }
            // Global config update: refresh every non-dormant tracked location on this server.
            let keys: Vec<Key> = state
                .entries
                .iter()
                .filter(|(k, v)| k.server == server && !matches!(v, FlagEntry::Dormant(_)))
                .map(|(k, _)| k.clone())
                .collect();
            let mut effects = Vec::with_capacity(keys.len());
            for key in keys {
                let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
                let fetch_dir = state.raw_dirs.get(&key).cloned().or_else(|| key.directory.clone());
                state.entries.insert(key, FlagEntry::Pending { attempt: 0, previous });
                effects.push(Effect::Fetch(fetch_dir));
            }
            effects
        }
        Event::LocationShutdown { server, raw_dir } => {
            let key = state.resolve_key(&server, Some(&raw_dir));
            if let Some(prev) = state.entries.remove(&key).and_then(FlagEntry::take_previous) {
                state.entries.insert(key, FlagEntry::Dormant(prev));
            }
            Vec::new()
        }
        Event::ServerReconnected(server) => {
            // Reset active entries so reconnect reads fresh flags, while keeping Dormant entries
            // untouched so an evicted location is not booted again (`solid-flag.test.ts:95-113`).
            state.entries.retain(|k, v| k.server != server || matches!(v, FlagEntry::Dormant(_)));
            Vec::new()
        }
    }
}

/// Normalizes a location directory path for cross-platform key equality (Windows drive letter
/// casing, `\\` vs `/`, and trailing slash removal except for filesystem roots).
fn normalize_dir(dir: &str) -> Option<String> {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut s = trimmed.replace('\\', "/");
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        s.replace_range(0..1, &drive.to_string());
    }
    while s.len() > 1 && s.ends_with('/') {
        let b = s.as_bytes();
        if b.len() == 3 && b[1] == b':' && b[2] == b'/' {
            break;
        }
        s.pop();
    }
    Some(s)
}

fn dispatch(s: &mut App, effects: Vec<Effect>) {
    if effects.is_empty() {
        return;
    }
    let requests = match &*s.source {
        Source::Live { requests: Some(r), .. } => r.clone(),
        _ => return,
    };
    for Effect::Fetch(dir) in effects {
        requests.send(Request::Flags { directory: dir }).ok();
    }
}

/// Polls flag loading (and backoff retries) for the active session's directory on the active live server.
pub(crate) fn poll(s: &mut App) -> bool {
    if !matches!(&*s.source, Source::Live { requests: Some(_), .. }) {
        return false;
    }
    let raw_dir = match &*s.route {
        Route::Session { id, .. } => s.session(id).map(|info| info.directory.clone()).filter(|d| !d.is_empty()),
        Route::Draft(_) => {
            let d = s.draft_dir();
            (!d.is_empty()).then(|| d.to_owned())
        }
        _ => None,
    };
    let server = crate::servers::runtime::active(s).clone();
    let now_ms = *s.now_ms;
    let effects = step(s.kernel.slots.get_mut(&FLAGS), Event::Ensure { server, raw_dir, now_ms });
    dispatch(s, effects);
    false
}

/// Records a `Request::Flags` reply for the active server.
pub(crate) fn answered(s: &mut App, directory: Option<String>, outcome: FlagsOutcome) {
    let server = crate::servers::runtime::active(s).clone();
    let now_ms = *s.now_ms;
    let effects = step(
        s.kernel.slots.get_mut(&FLAGS),
        Event::Answered { server, raw_dir: directory, outcome, now_ms },
    );
    dispatch(s, effects);
}

/// Handles `config.updated` and `location.shutdown` SSE events (`packages/client/src/solid/data.ts:147-173`).
pub(crate) fn on_sse_event(s: &mut App, ty: &str, data: &serde_json::Value) -> bool {
    let loc = data["eventLocation"]["directory"].as_str().filter(|d| !d.is_empty()).map(str::to_owned);
    let server = crate::servers::runtime::active(s).clone();
    match ty {
        "config.updated" => {
            let effects = step(s.kernel.slots.get_mut(&FLAGS), Event::ConfigUpdated { server, raw_dir: loc });
            let triggered = !effects.is_empty();
            dispatch(s, effects);
            triggered
        }
        "location.shutdown" => {
            if let Some(raw_dir) = loc {
                let _ = step(s.kernel.slots.get_mut(&FLAGS), Event::LocationShutdown { server, raw_dir });
            }
            false
        }
        _ => false,
    }
}

/// Drops active cached flags for the active server so reconnect reads fresh values (skipping dormant ones).
pub(crate) fn reset_server(s: &mut App) {
    let server = crate::servers::runtime::active(s).clone();
    let _ = step(s.kernel.slots.get_mut(&FLAGS), Event::ServerReconnected(server));
}

/// Sets a feature flag directly for stories and headless verification scenes.
pub(crate) fn set_fixture(s: &mut App, directory: Option<String>, name: &str, enabled: bool) {
    let server = crate::servers::runtime::active(s).clone();
    let store = s.kernel.slots.get_mut(&FLAGS);
    let key = store.resolve_key(&server, directory.as_deref());
    match store.entries.get_mut(&key) {
        Some(FlagEntry::Loaded(map)) => {
            map.insert(name.to_owned(), enabled);
        }
        _ => {
            let mut map = BTreeMap::new();
            map.insert(name.to_owned(), enabled);
            store.entries.insert(key, FlagEntry::Loaded(map));
        }
    }
}

/// Reads boolean flag `name` for `session`'s directory on the active server (`false` if unset).
pub(crate) fn flag(s: &App, session: &str, name: &str) -> bool {
    let directory = s.session(session).map(|info| info.directory.as_str()).filter(|d| !d.is_empty());
    let server = crate::servers::runtime::active(s);
    let store = s.kernel.slots.get(&FLAGS);
    let lookup = |dir: Option<&str>| {
        let key = store.resolve_key(server, dir);
        store.entries.get(&key).and_then(FlagEntry::map).and_then(|m| m.get(name).copied())
    };
    lookup(directory).or_else(|| lookup(None)).unwrap_or(false)
}

/// The server's `full_codemode` flag (`packages/app/src/session/timeline/message-timeline.tsx:126`).
pub(crate) fn full_codemode(s: &App, session: &str) -> bool {
    flag(s, session, "full_codemode")
}

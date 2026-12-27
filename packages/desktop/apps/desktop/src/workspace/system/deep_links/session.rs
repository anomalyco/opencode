//! Parallel cross-server session deep-link lookup with a 15-second timeout, subagent root-chain
//! resolution, and a not-found toast (`packages/app/src/shell/deep-links/{session.ts,deep-links.tsx}`,
//! `opencode#64180`, `opencode#67608`).

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{self, Receiver, TryRecvError};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::client::Server;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::model::{SessionInfo, parse_session};
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::servers::ServerKey;
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
use crate::App;

const MAX_SESSION_ID_LENGTH: usize = 256;

/// A session link `<scheme>://session/<id>` (`parseSessionLink`, `machine.ts:155-168`,
/// `opencode#64180`, `opencode#67608`): requires `^ses[A-Za-z0-9._-]+$`, length `<= 256`, and no
/// `..` traversal segments.
pub(super) fn link_id<'a>(url: &'a str, schemes: &[&str]) -> Option<&'a str> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !schemes.iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
        return None;
    }
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, id) = path.split_once('/')?;
    if !host.eq_ignore_ascii_case("session") {
        return None;
    }
    let valid = id.len() <= MAX_SESSION_ID_LENGTH
        && !id.contains("..")
        && id.strip_prefix("ses").is_some_and(|tail| {
            !tail.is_empty()
                && tail.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        });
    valid.then_some(id)
}

/// Overall timeout for resolving a `session/<id>` deep link across servers
/// (`SESSION_LOOKUP_TIMEOUT_MS`, `packages/app/src/shell/deep-links/session.ts:5`, `opencode#67608`).
#[cfg(not(target_arch = "wasm32"))]
pub const SESSION_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(not(target_arch = "wasm32"))]
const MAX_ROOT_HOPS: usize = 32;

#[cfg(not(target_arch = "wasm32"))]
const SESSION_INDEX_MIN: usize = 16;

/// Per-window explicit state machine for sequential cross-server session deep-link lookups
/// (`openSession`, `packages/app/src/shell/deep-links/deep-links.tsx:101-148`, `opencode#67608`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct SessionLookups {
    state: LookupState,
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(crate) struct SessionLookups;

#[cfg(not(target_arch = "wasm32"))]
impl SessionLookups {
    pub(super) fn is_active(&self) -> bool {
        !matches!(self.state, LookupState::Idle)
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
impl SessionLookups {
    pub(crate) fn estimated_bytes(&self) -> usize {
        if let LookupState::Probing { queued, .. } = &self.state {
            let mut total = queued.capacity().saturating_mul(size_of::<String>());
            for sid in queued {
                total = total.saturating_add(sid.capacity());
            }
            return total;
        }
        0
    }
}

#[cfg(all(target_arch = "wasm32", feature = "perf-monitor"))]
impl SessionLookups {
    #[inline]
    pub(crate) const fn estimated_bytes(&self) -> usize {
        0
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum LookupState {
    #[default]
    Idle,
    Probing {
        rx: Receiver<LookupOutcome>,
        queued: VecDeque<String>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
enum LookupOutcome {
    Found {
        server: ServerKey,
        session_id: String,
        fetched: Vec<SessionInfo>,
    },
    NotFound,
}

pub(crate) static LOOKUPS: opencode_kernel::Slot<SessionLookups> = opencode_kernel::Slot::new();

/// Resolves `session_id` across servers (own server first, then listed servers, queried in
/// parallel with a 15-second overall timeout) and opens it (under its root session tab for
/// subagents), showing a `session.error.notFound` toast if no server has it or lookup times out.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn open_session(s: &mut App, session_id: String, tx: &mut Tx) -> bool {
    if !s.live() {
        let Some(key) = crate::servers::runtime::session_server_key(s, &session_id) else {
            crate::status_toast::say(s, opencode_i18n::t!("session.error.notFound"), "");
            return true;
        };
        s.close_settings();
        crate::servers::runtime::switch(s, &key);
        s.open(&session_id, tx);
        return true;
    }
    let start_probe = match &mut s.kernel.slots.get_mut(&LOOKUPS).state {
        LookupState::Probing { queued, .. } => {
            queued.push_back(session_id);
            None
        }
        LookupState::Idle => Some(session_id),
    };
    if let Some(id) = start_probe {
        let rx = spawn_session_probe(s, id);
        s.kernel.slots.get_mut(&LOOKUPS).state = LookupState::Probing { rx, queued: VecDeque::new() };
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
struct Candidate {
    key: ServerKey,
    server: Server,
    cached: Option<SessionInfo>,
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_session_info(server: &Server, id: &str, timeout: Duration) -> Option<SessionInfo> {
    if timeout.is_zero() {
        return None;
    }
    let v = opencode_kit::async_task::block_on_fast(server.get_timeout(&format!("/api/session/{id}"), timeout)).ok()?;
    let info = parse_session(v.get("data").unwrap_or(&v));
    (!info.id.is_empty()).then_some(info)
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_root_chain(
    server: &Server,
    session: &SessionInfo,
    deadline: Instant,
) -> Option<Vec<SessionInfo>> {
    let mut chain = vec![session.clone()];
    let mut seen = HashSet::new();
    seen.insert(session.id.to_string());
    let mut parent = session.parent.clone().into_option();
    while let Some(pid) = parent {
        if chain.len() >= MAX_ROOT_HOPS || !seen.insert(pid.to_string()) {
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let info = fetch_session_info(server, &pid, remaining)?;
        parent = info.parent.clone().into_option();
        chain.push(info);
    }
    Some(chain)
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_session_probe(s: &mut App, session_id: String) -> Receiver<LookupOutcome> {
    let own = ServerKey::sidecar();
    let mut keys = Vec::new();
    if let Some(server) = crate::servers::runtime::live_server_for_key(s, &own) {
        keys.push((own.clone(), server));
    }
    for listed in crate::servers::runtime::listed() {
        if listed.key != own && !listed.signed_out {
            keys.push((listed.key, listed.server));
        }
    }
    let candidates: Vec<Candidate> = keys
        .into_iter()
        .map(|(key, server)| {
            let cached = crate::servers::runtime::with_server(s, &key, |app| app.session(&session_id).cloned())
                .flatten();
            Candidate { key, server, cached }
        })
        .collect();
    let waker = (*s.waker).clone();
    let (send, recv) = mpsc::channel();
    let _ = rune::task::spawn("deep-link-session", move || {
        let outcome = run_parallel_probe(candidates, &session_id);
        let _ = send.send(outcome);
        if let Some(w) = waker {
            w();
        }
    });
    recv
}

/// Queries every non-cached server in parallel while preserving `[own, ...others]` priority order
/// and bounding the whole lookup + root-chain resolution by [`SESSION_LOOKUP_TIMEOUT`]
/// (`findSession` / `probeInOrder`, `session.ts:39-121`, `opencode#67608`).
#[cfg(not(target_arch = "wasm32"))]
fn run_parallel_probe(candidates: Vec<Candidate>, session_id: &str) -> LookupOutcome {
    if candidates.is_empty() {
        return LookupOutcome::NotFound;
    }
    let deadline = Instant::now() + SESSION_LOOKUP_TIMEOUT;
    let total = candidates.len();
    let mut answered = vec![false; total];
    let mut hits: Vec<Option<SessionInfo>> = vec![None; total];
    let (res_tx, res_rx) = mpsc::channel::<(usize, Option<SessionInfo>)>();
    let mut pending = 0usize;
    for (idx, cand) in candidates.iter().enumerate() {
        if let Some(cached) = &cand.cached {
            answered[idx] = true;
            hits[idx] = Some(cached.clone());
            continue;
        }
        let tx = res_tx.clone();
        let srv = cand.server.clone();
        let sid = session_id.to_owned();
        if rune::task::spawn("deep-link-probe", move || {
            let info = fetch_session_info(&srv, &sid, SESSION_LOOKUP_TIMEOUT);
            let _ = tx.send((idx, info));
        })
        .is_ok()
        {
            pending += 1;
        } else {
            answered[idx] = true;
        }
    }
    drop(res_tx);

    let ordered_winner = |answered: &[bool], hits: &[Option<SessionInfo>]| -> Option<usize> {
        for i in 0..total {
            if !answered[i] {
                return None;
            }
            if hits[i].is_some() {
                return Some(i);
            }
        }
        None
    };

    let mut winner = ordered_winner(&answered, &hits);
    while winner.is_none() && pending > 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match res_rx.recv_timeout(remaining) {
            Ok((idx, info)) => {
                pending -= 1;
                answered[idx] = true;
                hits[idx] = info;
                winner = ordered_winner(&answered, &hits);
            }
            Err(_) => break,
        }
    }
    // On timeout, settle with the earliest-priority hit received so far (session.ts:71-73).
    let winner = winner.or_else(|| hits.iter().position(Option::is_some));
    let Some(idx) = winner else {
        return LookupOutcome::NotFound;
    };
    let Some(session) = hits[idx].take() else {
        return LookupOutcome::NotFound;
    };
    let server = &candidates[idx].server;
    let Some(fetched) = resolve_root_chain(server, &session, deadline) else {
        return LookupOutcome::NotFound;
    };
    LookupOutcome::Found {
        server: candidates[idx].key.clone(),
        session_id: session_id.to_owned(),
        fetched,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll_session_lookups(s: &mut App, tx: &mut Tx) -> bool {
    let done = match &s.kernel.slots.get(&LOOKUPS).state {
        LookupState::Idle => return false,
        LookupState::Probing { rx, .. } => match rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(LookupOutcome::NotFound),
            Err(TryRecvError::Empty) => None,
        },
    };
    let Some(outcome) = done else { return false };
    let next = match &mut s.kernel.slots.get_mut(&LOOKUPS).state {
        LookupState::Probing { queued, .. } => queued.pop_front().map(|id| (id, std::mem::take(queued))),
        LookupState::Idle => None,
    };
    let next_state = match next {
        Some((id, queued)) => LookupState::Probing { rx: spawn_session_probe(s, id), queued },
        None => LookupState::Idle,
    };
    s.kernel.slots.get_mut(&LOOKUPS).state = next_state;
    match outcome {
        LookupOutcome::Found { server, session_id, fetched } => {
            let available = !crate::servers::runtime::signed_out(&server)
                && (crate::servers::runtime::listed()
                    .iter()
                    .any(|l| crate::servers::runtime::same_peer_key(&l.key, &server) && !l.signed_out)
                    || (server.is_sidecar() && crate::servers::runtime::own_server().is_some()));
            if !available {
                crate::status_toast::say(s, opencode_i18n::t!("session.error.notFound"), "");
                return true;
            }
            s.close_settings();
            crate::servers::runtime::switch(s, &server);
            // Remember fetched session and parent chain so root_of resolves to the root tab.
            if fetched.len() > 1 && s.sessions.len() > SESSION_INDEX_MIN {
                let keep = {
                    let mut missing: HashSet<&str> =
                        fetched.iter().map(|info| info.id.as_str()).collect();
                    for existing in &*s.sessions {
                        missing.remove(existing.id.as_str());
                        if missing.is_empty() {
                            break;
                        }
                    }
                    (!missing.is_empty()).then(|| {
                        fetched
                            .iter()
                            .map(|info| missing.remove(info.id.as_str()))
                            .collect::<Vec<_>>()
                    })
                };
                if let Some(keep) = keep {
                    for (info, add) in fetched.into_iter().zip(keep) {
                        if add {
                            s.sessions.push(info);
                        }
                    }
                }
            } else {
                for info in fetched {
                    if !s.sessions.iter().any(|existing| existing.id == info.id) {
                        s.sessions.push(info);
                    }
                }
            }
            s.open(&session_id, tx);
            true
        }
        LookupOutcome::NotFound => {
            crate::status_toast::say(s, opencode_i18n::t!("session.error.notFound"), "");
            true
        }
    }
}

//! Safe function-pointer hook table and request handshake for the `#[rune::split("line_reveal")]`
//! WebAssembly chunk (`line_reveal::{watch, drip, snap, bytes}` Adaptive Drip pacing and Markdown
//! syntax-boundary scanning).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds call `watch`/`drip`/`snap`/`bytes` directly with zero hook indirection. Idle
//! Frame-0 views (`Home`, `Draft`, and settled sessions with an empty `Hold`) return immediately
//! without requesting a chunk load. While a live stream runs before the chunk lands, readers keep
//! seeing `(None, 0.0)` and render the full arrived prefix with zero flicker or dropped text.

#![forbid(unsafe_code)]

use std::{any::Any, cell::Cell, sync::OnceLock};

use rune::Tx;

use super::{Hold, PollOutcome, watch};
use crate::TimelineHost;

type PresentationFn = fn(&Hold, &str, &str, usize, f32) -> (Option<usize>, f32);
type DocumentFadeFn = fn(&Hold, &str, &str, usize, bool, f32) -> f32;

/// Concrete, non-generic `Copy` vtable installed once inside `#[rune::split("line_reveal")]`.
#[derive(Clone, Copy)]
struct LineRevealHooks {
    poll_watched: fn(&dyn Any, &str, f64, &mut Tx) -> PollOutcome,
    presentation: PresentationFn,
    document_fade: DocumentFadeFn,
    is_draining: fn(&Hold, &str, &str) -> bool,
    has_draining: fn(&Hold, &str) -> bool,
    session_stamp: fn(&Hold, &str) -> u64,
    paced_keys_stamp: fn(&Hold, &str) -> u64,
    retire_drips: fn(&Hold) -> bool,
    estimated_bytes: fn(&Hold) -> usize,
}

static HOOKS: OnceLock<LineRevealHooks> = OnceLock::new();

/// Explicit single-thread request handshake between `session_view::line_reveal` and the host
/// `reveal_split` loader (`AGENTS.md` explicit state machine; zero parallel `bool` flags).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Handshake {
    /// No active chunk load or backoff; the next live `poll_watched` requests and wakes the host.
    #[default]
    Idle,
    /// Load requested by `poll_watched`, awaiting host consumption via [`take_request`].
    Requested,
    /// Host loader owns an in-flight attempt, active backoff timer, or post-exhaustion cooldown;
    /// further live frames stay silent instead of bypassing backoff or waking the host.
    Claimed,
    /// Hook table installed; every call dispatches straight through `HOOKS`.
    Ready,
    /// Permanent stale-build failure (`SplitError::Stale`); no further loads are requested.
    Stale,
}

#[derive(Clone, Copy)]
enum HandshakeEvent { Request, Claim, Release, Install, FailStale }

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandshakeEffect { None, Wake, Claimed }

fn step_handshake(state: &mut Handshake, event: HandshakeEvent) -> HandshakeEffect {
    match (*state, event) {
        (Handshake::Idle, HandshakeEvent::Request) => { *state = Handshake::Requested; HandshakeEffect::Wake }
        (Handshake::Requested, HandshakeEvent::Claim) => { *state = Handshake::Claimed; HandshakeEffect::Claimed }
        (Handshake::Requested | Handshake::Claimed, HandshakeEvent::Release) => { *state = Handshake::Idle; HandshakeEffect::None }
        (_, HandshakeEvent::Install) => { *state = Handshake::Ready; HandshakeEffect::None }
        (Handshake::Ready, HandshakeEvent::FailStale) => HandshakeEffect::None,
        (_, HandshakeEvent::FailStale) => { *state = Handshake::Stale; HandshakeEffect::None }
        _ => HandshakeEffect::None,
    }
}

#[derive(Clone, Copy)]
struct HostCallbacks {
    wake: fn(),
    is_live: fn(&dyn Any, &str) -> bool,
}

thread_local! {
    static HANDSHAKE: Cell<Handshake> = const { Cell::new(Handshake::Idle) };
    static HOST: Cell<Option<HostCallbacks>> = const { Cell::new(None) };
}

fn apply(event: HandshakeEvent) -> HandshakeEffect {
    HANDSHAKE.with(|cell| {
        let mut state = cell.get();
        let effect = step_handshake(&mut state, event);
        cell.set(state);
        effect
    })
}

/// Requests a chunk load once from `Idle` and wakes the registered host loader callback.
pub fn request_load() {
    if HOOKS.get().is_some() { return; }
    if apply(HandshakeEvent::Request) == HandshakeEffect::Wake && let Some(host) = HOST.get() {
        (host.wake)();
    }
}

fn poll_watched_hook<S: TimelineHost>(h: &dyn Any, sid: &str, now: f64, tx: &mut Tx) -> PollOutcome {
    h.downcast_ref::<S>().map_or_else(PollOutcome::default, |s| watch::poll_watched(s, sid, now, tx))
}

fn build_hooks<S: TimelineHost>() -> LineRevealHooks {
    LineRevealHooks {
        poll_watched: poll_watched_hook::<S>,
        presentation: Hold::presentation_impl,
        document_fade: Hold::document_fade_impl,
        is_draining: Hold::is_draining_impl,
        has_draining: Hold::has_draining_impl,
        session_stamp: Hold::session_stamp_impl,
        paced_keys_stamp: Hold::paced_keys_stamp_impl,
        retire_drips: Hold::retire_drips_impl,
        estimated_bytes: Hold::estimated_bytes_impl,
    }
}

/// Returns `true` once the `line_reveal` hook table is installed.
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }

/// Returns `true` once the `line_reveal` chunk is either installed or permanently `Stale`.
#[inline] pub fn is_settled() -> bool {
    HOOKS.get().is_some() || matches!(HANDSHAKE.get(), Handshake::Ready | Handshake::Stale)
}

/// Registers the host loader wake callback and constant-time liveness predicate.
pub fn register_host(wake: fn(), is_live: fn(&dyn Any, &str) -> bool) {
    if !is_settled() { HOST.set(Some(HostCallbacks { wake, is_live })); }
}

/// Returns `true` when an unloaded live poll has a pending request awaiting host consumption.
#[inline] pub fn has_request() -> bool { HANDSHAKE.get() == Handshake::Requested }

/// Transitions `Requested -> Claimed` and returns `true` when a pending load request was consumed.
#[inline] pub fn take_request() -> bool { apply(HandshakeEvent::Claim) == HandshakeEffect::Claimed }

/// Releases a claimed/requested handshake back to `Idle` once backoff pauses or cooldown elapses,
/// allowing the next live streaming poll to wake a fresh attempt without leaving `Ready`/`Stale`.
#[inline] pub fn release_request() { let _effect = apply(HandshakeEvent::Release); }

/// Marks a permanent stale-build failure (`SplitError::Stale`) so no further loads are requested.
#[inline] pub fn mark_failed_stale() {
    if HOOKS.get().is_some() { return; }
    HOST.set(None);
    let _effect = apply(HandshakeEvent::FailStale);
}

/// Installs the live `LineRevealHooks` table for host `S` (idempotent). Invoked exclusively inside
/// `#[rune::split("line_reveal")]` on split `wasm32` builds.
pub fn install_hooks<S: TimelineHost>() {
    let _installed = HOOKS.get_or_init(build_hooks::<S>);
    HOST.set(None);
    let _effect = apply(HandshakeEvent::Install);
}

pub(super) fn poll_watched<S: TimelineHost>(s: &S, sid: &str, now: f64, tx: &mut Tx) -> PollOutcome {
    if let Some(h) = HOOKS.get() { return (h.poll_watched)(s, sid, now, tx); }
    if HANDSHAKE.get() != Handshake::Idle { return PollOutcome::default(); }
    let Some(host) = HOST.get() else { return PollOutcome::default(); };
    if (host.is_live)(s, sid) || !s.line_hold().is_empty() { request_load(); }
    PollOutcome::default()
}

pub(super) fn presentation(hold: &Hold, session: &str, message: &str, part: usize, fade: f32) -> (Option<usize>, f32) {
    HOOKS.get().map_or((None, 0.0), |h| (h.presentation)(hold, session, message, part, fade))
}

pub(super) fn document_fade(hold: &Hold, session: &str, message: &str, part: usize, split: bool, fade: f32) -> f32 {
    HOOKS.get().map_or(fade, |h| (h.document_fade)(hold, session, message, part, split, fade))
}

pub(super) fn is_draining(hold: &Hold, session: &str, message: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_draining)(hold, session, message))
}

pub(super) fn has_draining(hold: &Hold, session: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.has_draining)(hold, session))
}

pub(super) fn session_stamp(hold: &Hold, session: &str) -> u64 {
    HOOKS.get().map_or(0, |h| (h.session_stamp)(hold, session))
}

pub(super) fn paced_keys_stamp(hold: &Hold, session: &str) -> u64 {
    HOOKS.get().map_or(0, |h| (h.paced_keys_stamp)(hold, session))
}

pub(super) fn retire_drips(hold: &Hold) -> bool {
    HOOKS.get().is_some_and(|h| (h.retire_drips)(hold))
}

pub(super) fn estimated_bytes(hold: &Hold) -> usize {
    HOOKS.get().map_or(0, |h| (h.estimated_bytes)(hold))
}

//! Full-window server connect screen (`packages/app/src/servers/connect/screen.tsx`,
//! `screen.css`, `machine.ts`, `scanner.tsx`, and `packages/app/src/shell/routes/routes.tsx:120-139`):
//! rendered in place of the workspace shell when no local server is active and either zero servers
//! are configured or the lone configured HTTP server rejects credentials (`401`).
//!
//! Uses explicit state machines for screen lifecycle, camera availability/probing, live QR
//! scanning, and pairing/password submission, and updates the hosting page server's credentials
//! in-place with zero page reload and zero cookies.

mod camera;
mod view;

#[cfg(target_arch = "wasm32")]
pub(crate) use self::camera::decode_qr_rgba_impl;
/// Renders the full-window `ConnectServerScreen` (or a visible themed `LazyView` placeholder while
/// the `connect` Wasm split chunk loads).
pub fn view(s: &App, p: &crate::palette::Pal, cx: &rune::Cx<App>) -> rune::El {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::connect::split::servers::render_connect_screen_view(s, p, cx) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { self::view::view(s, p, cx) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn view_impl(s: &App, p: &crate::palette::Pal, cx: &rune::Cx<App>) -> rune::El {
    self::view::view(s, p, cx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn stop_camera_scanner_impl() {
    camera::stop_scanner();
}

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT_SCAN_ATTEMPT: AtomicU64 = AtomicU64::new(1);

fn next_scan_attempt() -> u64 {
    NEXT_SCAN_ATTEMPT.fetch_add(1, Ordering::Relaxed)
}

use opencode_i18n::t;
use rune::{SecretInput, TextEdit, Tx};

use self::camera::{CAMERA_PROBE_TIMEOUT_MS, CameraState, CameraSupport, ScanError, ScanState};
use super::machine::{
    self, Effect, Error, Event, Method, Original, Save, SecretString, State, Status, Target,
};
use super::pairing;
use crate::App;
use crate::jobs::Apply;

/// Explicit screen mode: normal editing/submitting form or active QR camera scanner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Form,
    Scanning(ScanState),
}

/// Side effects emitted by [`ScreenSession::step`] for the host to run.
enum ScreenEffect {
    Form(Effect),
    ProbeCamera { attempt: u64 },
    StartScanner { attempt: u64 },
    StopScanner { attempt: u64 },
}

/// Explicit screen lifecycle state: `Closed` drops the active machine, cached pairing token, and
/// stops any camera stream / wipes the non-`Clone` password buffer.
#[derive(Default)]
enum ScreenSession {
    #[default]
    Closed,
    Open(Box<Open>),
}

struct Open {
    state: State,
    mode: Mode,
    camera: CameraState,
    scanner_view: rune::NativeView,
    camera_attempt: u64,
    scan_attempt: u64,
    /// Last redeemed pairing token for this open screen so retrying after a failed health check
    /// reuses the spent single-use code (`useRedeemPairing`).
    redeemed: Option<(String, pairing::Pairing)>,
}

impl Open {
    /// True while `attempt` owns an active (non-terminal) scanner view, excluding terminal camera
    /// and decoder error states so a late failure cannot overwrite an already-surfaced error.
    fn is_scanning_attempt(&self, attempt: u64) -> bool {
        self.scan_attempt == attempt
            && matches!(self.mode, Mode::Scanning(ScanState::Starting | ScanState::Active { error: None | Some(ScanError::Invalid) }))
    }
}

enum ScreenEvent {
    Open { state: State, support: CameraSupport },
    Form(Event),
    Redeemed { attempt: u64, code: String, paired: pairing::Pairing },
    CameraSettled { attempt: u64, available: bool },
    CameraTimedOut { attempt: u64 },
    ScanStarted,
    ScanRetried,
    ScanCancelled,
    ScanCameraReady { attempt: u64 },
    ScanDetected { attempt: u64, raw: String },
    ScanCameraFailed { attempt: u64 },
    ScanDecodeFailed { attempt: u64, stale: bool },
}

impl ScreenSession {
    fn is_open(&self) -> bool {
        matches!(self, Self::Open(_))
    }

    fn is_submitting(&self, attempt: u64) -> bool {
        self.state().is_some_and(|st| st.status == Status::Submitting { attempt })
    }

    fn owns_attempt(&self, attempt: u64) -> bool {
        self.state().is_some_and(|st| st.attempt == attempt && st.status != Status::Closed)
    }

    fn state(&self) -> Option<&State> {
        match self {
            Self::Closed => None,
            Self::Open(open) => Some(&open.state),
        }
    }

    fn open_ref(&self) -> Option<&Open> {
        match self {
            Self::Closed => None,
            Self::Open(open) => Some(open),
        }
    }

    fn redeemed_for(&self, code: &str) -> Option<(String, pairing::Pairing)> {
        let Self::Open(open) = self else { return None };
        let (saved, paired) = open.redeemed.as_ref()?;
        if saved.as_str() != code {
            return None;
        }
        let password = paired.password.expose_secret(|pw| SecretString::new(pw));
        Some((saved.clone(), pairing::Pairing { url: paired.url.clone(), password }))
    }

    fn step(&mut self, event: ScreenEvent) -> Vec<ScreenEffect> {
        match (self, event) {
            (session, ScreenEvent::Open { state, support }) => {
                let (camera, camera_attempt, fx) = match support {
                    CameraSupport::None => (CameraState::Hidden, 0, Vec::new()),
                    CameraSupport::Insecure => (CameraState::Insecure, 0, Vec::new()),
                    CameraSupport::Unavailable => (CameraState::Unavailable, 0, Vec::new()),
                    CameraSupport::Probe => (CameraState::Probing { attempt: 1 }, 1, vec![ScreenEffect::ProbeCamera { attempt: 1 }]),
                };
                *session = Self::Open(Box::new(Open {
                    state,
                    mode: Mode::Form,
                    camera,
                    scanner_view: rune::NativeView::new(),
                    camera_attempt,
                    scan_attempt: 0,
                    redeemed: None,
                }));
                fx
            }
            (Self::Open(open), ScreenEvent::Form(ev)) => {
                open.state.step(ev).into_iter().map(ScreenEffect::Form).collect()
            }
            (Self::Open(open), ScreenEvent::Redeemed { attempt, code, paired }) => {
                if open.state.attempt == attempt && open.state.status != Status::Closed {
                    open.redeemed = Some((code, paired));
                }
                Vec::new()
            }
            (Self::Open(open), ScreenEvent::CameraSettled { attempt, available }) => {
                if open.camera == (CameraState::Probing { attempt }) {
                    open.camera = if available { CameraState::Available } else { CameraState::Unavailable };
                }
                Vec::new()
            }
            (Self::Open(open), ScreenEvent::CameraTimedOut { attempt }) => {
                if open.camera == (CameraState::Probing { attempt }) {
                    open.camera = CameraState::Unavailable;
                }
                Vec::new()
            }
            (Self::Open(open), ScreenEvent::ScanStarted) => {
                if open.mode == Mode::Form
                    && matches!(open.state.status, Status::Editing { .. })
                    && open.camera == CameraState::Available
                {
                    open.scan_attempt = next_scan_attempt();
                    open.mode = Mode::Scanning(ScanState::Starting);
                    vec![ScreenEffect::StartScanner { attempt: open.scan_attempt }]
                } else {
                    Vec::new()
                }
            }
            (Self::Open(open), ScreenEvent::ScanRetried) => {
                if matches!(open.mode, Mode::Scanning(ScanState::Active { error: Some(ScanError::Decode { .. } | ScanError::Camera) })) {
                    let prev = open.scan_attempt;
                    open.scan_attempt = next_scan_attempt();
                    open.mode = Mode::Scanning(ScanState::Starting);
                    vec![ScreenEffect::StopScanner { attempt: prev }, ScreenEffect::StartScanner { attempt: open.scan_attempt }]
                } else {
                    Vec::new()
                }
            }
            (Self::Open(open), ScreenEvent::ScanCancelled) => {
                if !matches!(open.mode, Mode::Scanning(_)) {
                    return Vec::new();
                }
                let scan = open.scan_attempt;
                open.scan_attempt = next_scan_attempt();
                open.mode = Mode::Form;
                open.camera_attempt = open.camera_attempt.wrapping_add(1);
                let attempt = open.camera_attempt;
                open.camera = CameraState::Probing { attempt };
                vec![ScreenEffect::StopScanner { attempt: scan }, ScreenEffect::ProbeCamera { attempt }]
            }
            (Self::Open(open), ScreenEvent::ScanCameraReady { attempt }) => {
                if open.scan_attempt == attempt && open.mode == Mode::Scanning(ScanState::Starting) {
                    open.mode = Mode::Scanning(ScanState::Active { error: None });
                }
                Vec::new()
            }
            (Self::Open(open), ScreenEvent::ScanCameraFailed { attempt }) => {
                if open.is_scanning_attempt(attempt) {
                    open.mode = Mode::Scanning(ScanState::Active { error: Some(ScanError::Camera) });
                    return vec![ScreenEffect::StopScanner { attempt }];
                }
                Vec::new()
            }
            (Self::Open(open), ScreenEvent::ScanDecodeFailed { attempt, stale }) => {
                if open.is_scanning_attempt(attempt) {
                    open.mode = Mode::Scanning(ScanState::Active { error: Some(ScanError::Decode { stale }) });
                }
                Vec::new()
            }
            (Self::Open(open), ScreenEvent::ScanDetected { attempt, raw }) => {
                if open.scan_attempt != attempt || !matches!(open.mode, Mode::Scanning(_)) {
                    return Vec::new();
                }
                if pairing::pairing_link(&raw).is_none() && !pairing::legacy_pairing_link(&raw) {
                    open.mode = Mode::Scanning(ScanState::Active { error: Some(ScanError::Invalid) });
                    return Vec::new();
                }
                open.mode = Mode::Form;
                open.state.method = Method::Link;
                open.state.draft.link = raw;
                open.state.status = Status::Editing { error: None };
                let mut fx = vec![ScreenEffect::StopScanner { attempt }];
                fx.extend(open.state.submit("").into_iter().map(ScreenEffect::Form));
                fx
            }
            (Self::Closed, _) => Vec::new(),
        }
    }

    fn submit(&mut self, password: &str) -> Vec<ScreenEffect> {
        match self {
            Self::Open(open) if open.mode == Mode::Form => {
                open.state.submit(password).into_iter().map(ScreenEffect::Form).collect()
            }
            _ => Vec::new(),
        }
    }
}

type SyncStamp = (bool, u64, u64, u64, u64, u64, u64);

/// Slot-stored state for the full-window connect screen (zero fields added to `struct App`).
pub struct ConnectScreen {
    session: ScreenSession,
    synced_stamp: Cell<Option<SyncStamp>>,
    pub link: TextEdit,
    pub url: TextEdit,
    pub password: SecretInput,
}

impl Default for ConnectScreen {
    fn default() -> Self {
        Self {
            session: ScreenSession::default(),
            synced_stamp: Cell::new(None),
            link: TextEdit::default(),
            url: TextEdit::default(),
            password: SecretInput::empty(),
        }
    }
}

impl ConnectScreen {
    fn close_session(&mut self) -> Option<u64> {
        let stopped = match std::mem::take(&mut self.session) {
            ScreenSession::Open(o) if matches!(o.mode, Mode::Scanning(_)) => Some(o.scan_attempt),
            _ => None,
        };
        if stopped.is_some() {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            crate::connect::split::servers::stop_camera_scanner_if_loaded();
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            camera::stop_scanner();
        }
        self.password.clear_and_hide();
        self.password.set_focused(false);
        stopped
    }
}

impl Drop for ConnectScreen {
    fn drop(&mut self) {
        self.close_session();
    }
}

pub(crate) static CONNECT_SCREEN: opencode_kernel::Slot<ConnectScreen> = opencode_kernel::Slot::new();

#[inline]
pub(crate) fn is_open_direct(s: &App) -> bool {
    s.kernel.slots.get(&CONNECT_SCREEN).session.is_open()
}

#[inline]
pub(crate) fn is_open_direct_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SCREEN).is_some_and(|c| c.session.is_open())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn needs_screen_now(s: &App) -> Option<Option<String>> {
    needs_screen(s)
}

fn should_show_untracked(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { is_open_direct_untracked(s) || crate::connect::split::servers::is_connect_screen_pending_untracked(s) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { is_open_direct_untracked(s) }
}

/// Whether the window should currently render `ConnectServerScreen` instead of the workspace
/// shell (`packages/app/src/shell/routes/routes.tsx:120-139`).
pub fn should_show(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { is_open_direct(s) || crate::connect::split::servers::is_connect_screen_pending(s) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { is_open_direct(s) }
}

fn sync_stamp(s: &App) -> SyncStamp {
    (
        s.live(),
        super::version(),
        crate::plugin_host::server_sources::version(),
        super::runtime::version(),
        super::runtime::sidecar_stamp(),
        super::local_server_version(),
        opencode_kit::servers::probe::intercepted_version(),
    )
}

/// Evaluates the official route fallback condition (`routes.tsx:125-138`): when this run has no
/// local server slot (web builds or explicit `--server` / `OPENCODE_SERVER_URL` launches), inspect
/// the FULL configured server registry (`registry::list`, not `visible`): show when zero servers
/// are configured or when the lone configured HTTP server is signed out (`401`).
///
/// Native Desktop runs that own a local server slot stay inside `shell()` even when the local
/// server is disabled (including `--no-local-server` / `OPENCODE_NO_LOCAL_SERVER`), so
/// `no_servers_connected_home` (`Enable local server` / `Add server`), the Windows titlebar menu
/// (`Help → Export Logs…`), and `Ctrl+,` Settings (rendered inside `shell()`) remain reachable.
fn needs_screen(s: &App) -> Option<Option<String>> {
    if !s.live() {
        return None;
    }
    if super::has_local_server_slot() {
        return None;
    }
    let all = super::registry::list(s);
    if all.is_empty() {
        return Some(None);
    }
    if all.len() != 1 {
        return None;
    }
    let only = &all[0];
    // Match official `routes.tsx:125-130`: only HTTP servers (and the explicit page/remote
    // sidecar) fall back to `ConnectServerScreen`; never hijack a lone plugin server's recovery UI.
    let url = match &only.conn {
        opencode_servers::ServerConn::Http { http, .. }
        | opencode_servers::ServerConn::Sidecar { http, .. } => http.url.clone(),
        opencode_servers::ServerConn::Plugin { .. } => return None,
    };
    // Leave SSO/reverse-proxy interceptions on the session/server "Sign in / Reload" recovery UI
    // instead of dropping the user onto the password/pairing Connect screen.
    (super::runtime::signed_out(&only.key()) && !opencode_kit::servers::probe::is_intercepted(&url))
        .then_some(Some(url))
}

fn initial_pair_error(url: Option<&str>) -> Option<Error> {
    let kind = crate::page_sign_in::take_initial_pair_error()?;
    Some(match kind.as_str() {
        "expired" => Error::Redeem(t!("server.connect.link.expired").to_owned()),
        "insecure" => Error::Redeem(t!("server.connect.mixedContent").to_owned()),
        "forbidden" => Error::Unauthorized,
        "unreachable" | "retryable" => {
            let target = url.unwrap_or("");
            if target.is_empty() {
                Error::ConnectionFailed
            } else {
                Error::Redeem(t!("server.connect.link.unreachable", url = target))
            }
        }
        _ => Error::LinkInvalid,
    })
}

/// Syncs `CONNECT_SCREEN` open/closed state with the server registry and controller auth state,
/// gated on O(1) registry/runtime change stamps so steady frames never rebuild or clone the list.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let stamp = sync_stamp(s);
    let unchanged = {
        let c = s.kernel.slots.get_or_default_untracked(&CONNECT_SCREEN);
        if c.synced_stamp.get() == Some(stamp) {
            true
        } else {
            c.synced_stamp.set(Some(stamp));
            false
        }
    };
    if unchanged {
        return false;
    }
    let is_open = should_show_untracked(s);
    let want = needs_screen(s);
    match (want, is_open) {
        (Some(url), false) => {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            crate::connect::split::servers::request_connect_screen(s, url, tx);
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            open_impl(s, url, tx);
            true
        }
        (None, true) => {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            crate::connect::split::servers::cancel_connect_screen(s);
            let stopped = if is_open_direct_untracked(s) {
                s.kernel.slots.get_mut(&CONNECT_SCREEN).close_session()
            } else {
                None
            };
            #[cfg(target_arch = "wasm32")]
            if let Some(attempt) = stopped { crate::connect::cancel_qr_scan(s, attempt); }
            #[cfg(not(target_arch = "wasm32"))]
            let _ = stopped;
            tx.instant();
            true
        }
        _ => false,
    }
}

pub(crate) fn open_impl(s: &mut App, url: Option<String>, tx: &mut Tx) {
    let target = match &url {
        Some(u) => Target::Edit(Original {
            url: u.clone(),
            name: None,
            username: None,
            password: None,
            unauthorized: true,
            worker_enabled: None,
            relays: None,
            p2p_device_id: None,
            worker_server_pub: None,
        }),
        None => Target::Add,
    };
    let mut state = State::new(target);
    if let Some(err) = initial_pair_error(url.as_deref()) {
        state.status = Status::Editing { error: Some(err) };
    }
    let support = camera::support();
    let effects = {
        let c = s.kernel.slots.get_mut(&CONNECT_SCREEN);
        c.link = TextEdit::new(&state.draft.link);
        c.url = TextEdit::new(&state.draft.url);
        c.password.clear_and_hide();
        focus_primary(c, state.method);
        c.session.step(ScreenEvent::Open { state, support })
    };
    tx.instant();
    for effect in effects {
        run_effect(s, effect, tx);
    }
}

fn focus_primary(c: &mut ConnectScreen, method: Method) {
    c.link.focused = method == Method::Link;
    c.url.focused = method == Method::Password;
    c.password.set_focused(false);
}

fn dispatch_form(s: &mut App, event: Event, tx: &mut Tx) {
    dispatch_screen(s, ScreenEvent::Form(event), tx);
}

fn dispatch_attempt(s: &mut App, attempt: u64, event: Event, tx: &mut Tx) {
    if !s.kernel.slots.untracked(&CONNECT_SCREEN).session.is_submitting(attempt) {
        return;
    }
    dispatch_form(s, event, tx);
}

fn submit_form(s: &mut App, tx: &mut Tx) {
    step_screen(s, tx, |c| c.password.expose_secret(|pw| c.session.submit(pw)));
}

/// Stops the active QR scanner and surfaces a decode failure when the lazy `connect_qr` chunk
/// fails to load; stale, already-failed, or closed scan generations are ignored.
#[cfg(target_arch = "wasm32")]
pub(crate) fn on_qr_decoder_failed(s: &mut App, attempt: u64, stale: bool, tx: &mut Tx) {
    let active = s
        .kernel
        .slots
        .try_untracked(&CONNECT_SCREEN)
        .and_then(|c| c.session.open_ref())
        .is_some_and(|o| o.is_scanning_attempt(attempt));
    if !active {
        return;
    }
    camera::stop_scanner();
    dispatch_screen(s, ScreenEvent::ScanDecodeFailed { attempt, stale }, tx);
}

fn dispatch_screen(s: &mut App, event: ScreenEvent, tx: &mut Tx) {
    step_screen(s, tx, |c| c.session.step(event));
}

fn step_screen(s: &mut App, tx: &mut Tx, step: impl FnOnce(&mut ConnectScreen) -> Vec<ScreenEffect>) {
    let effects = {
        let c = s.kernel.slots.get_mut(&CONNECT_SCREEN);
        let Some(before) = c.session.state().map(|st| (st.method, st.draft.url.clone(), st.draft.link.clone())) else {
            return;
        };
        let effects = step(c);
        if let Some(state) = c.session.state() {
            let (method, url, link) = (state.method, state.draft.url.clone(), state.draft.link.clone());
            if before.0 != method || before.1 != url || before.2 != link {
                if c.url.text != url {
                    c.url = TextEdit::new(&url);
                }
                if c.link.text != link {
                    c.link = TextEdit::new(&link);
                }
                if before.0 != method {
                    focus_primary(c, method);
                }
            }
        }
        effects
    };
    tx.instant();
    for effect in effects {
        run_effect(s, effect, tx);
    }
}

#[cfg(target_arch = "wasm32")]
fn is_mixed_content(url: &str) -> bool {
    let Some(proto) = web_sys::window().and_then(|w| w.location().protocol().ok()) else {
        return false;
    };
    if !proto.eq_ignore_ascii_case("https:") || !url.to_ascii_lowercase().starts_with("http://") {
        return false;
    }
    let rest = &url["http://".len()..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(h) = authority.strip_prefix('[') {
        h.split_once(']').map_or(authority, |(inner, _)| inner)
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, p)| if p.parse::<u16>().is_ok() { h } else { authority })
    };
    !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1")
}

#[cfg(not(target_arch = "wasm32"))]
fn is_mixed_content(_url: &str) -> bool {
    false
}

fn run_effect(s: &mut App, effect: ScreenEffect, tx: &mut Tx) {
    match effect {
        ScreenEffect::Form(fx) => run_form_effect(s, fx, tx),
        ScreenEffect::ProbeCamera { attempt } => {
            let deliver = s.deliverer();
            let timeout_deliver = s.deliverer();
            rune::task::spawn_after("connect-camera-probe-timeout", Duration::from_millis(CAMERA_PROBE_TIMEOUT_MS), move || {
                timeout_deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_screen(s, ScreenEvent::CameraTimedOut { attempt }, tx);
                }) as Apply);
            })
            .ok();
            camera::probe(move |available| {
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_screen(s, ScreenEvent::CameraSettled { attempt, available }, tx);
                }) as Apply);
            });
        }
        ScreenEffect::StartScanner { attempt } => {
            let Some(view) = s.kernel.slots.untracked(&CONNECT_SCREEN).session.open_ref().map(|o| o.scanner_view.clone()) else {
                return;
            };
            let d_sw = s.deliverer();
            let d_ready = s.deliverer();
            let d_det = s.deliverer();
            let d_cam = s.deliverer();
            let d_dec = s.deliverer();
            camera::start_scanner(
                &view,
                attempt,
                move || {
                    #[cfg(target_arch = "wasm32")]
                    d_sw(Box::new(move |s: &mut App, tx: &mut Tx| {
                        let active = s
                            .kernel
                            .slots
                            .try_untracked(&CONNECT_SCREEN)
                            .and_then(|c| c.session.open_ref())
                            .is_some_and(|o| o.is_scanning_attempt(attempt));
                        if active {
                            crate::connect::request_qr_decoder(s, attempt, tx);
                        }
                    }) as Apply);
                    #[cfg(not(target_arch = "wasm32"))]
                    let _ = &d_sw;
                },
                move || {
                    d_ready(Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch_screen(s, ScreenEvent::ScanCameraReady { attempt }, tx);
                    }) as Apply);
                },
                move |raw| {
                    d_det(Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch_screen(s, ScreenEvent::ScanDetected { attempt, raw }, tx);
                    }) as Apply);
                },
                move || {
                    d_cam(Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch_screen(s, ScreenEvent::ScanCameraFailed { attempt }, tx);
                    }) as Apply);
                },
                move |stale| {
                    d_dec(Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch_screen(s, ScreenEvent::ScanDecodeFailed { attempt, stale }, tx);
                    }) as Apply);
                },
            );
        }
        ScreenEffect::StopScanner { attempt } => {
            camera::stop_scanner();
            #[cfg(target_arch = "wasm32")]
            crate::connect::cancel_qr_scan(s, attempt);
            #[cfg(not(target_arch = "wasm32"))]
            let _ = attempt;
        }
    }
}

fn run_form_effect(s: &mut App, effect: Effect, tx: &mut Tx) {
    match effect {
        Effect::ConnectHttp { attempt, mut http } => {
            if is_mixed_content(&http.url) {
                drop(http);
                dispatch_attempt(s, attempt, Event::SubmitFailed { attempt, error: Error::Redeem(t!("server.connect.mixedContent").to_owned()) }, tx);
                return;
            }
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground_async(async move {
                let health = super::check_http(&http, Duration::from_secs(30)).await;
                let event = match health {
                    super::Health::Healthy { hostname } => {
                        http.server_name = http.server_name.or(hostname);
                        Event::SubmitSucceeded { attempt, http }
                    }
                    super::Health::Unauthorized => {
                        drop(http);
                        Event::SubmitFailed { attempt, error: Error::Unauthorized }
                    }
                    super::Health::Unreachable => {
                        drop(http);
                        Event::SubmitFailed { attempt, error: Error::ConnectionFailed }
                    }
                };
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_attempt(s, attempt, event, tx);
                }) as Apply);
            });
        }
        Effect::ConnectLink { attempt, link, route } => {
            let retry_code = pairing::pairing_link(&link).map(|l| l.code);
            let last = retry_code
                .as_deref()
                .and_then(|c| s.kernel.slots.untracked(&CONNECT_SCREEN).session.redeemed_for(c));
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground_async(async move {
                let (event, redeemed) = super::pairing::pair(attempt, &link, route, last).await;
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    let (submitting, owns) = {
                        let session = &s.kernel.slots.untracked(&CONNECT_SCREEN).session;
                        (session.is_submitting(attempt), session.owns_attempt(attempt))
                    };
                    if !owns {
                        return;
                    }
                    let event = match (redeemed, retry_code, event) {
                        (Some((code, paired)), _, ev) => {
                            s.kernel.slots.get_mut(&CONNECT_SCREEN).session.step(ScreenEvent::Redeemed { attempt, code, paired });
                            ev
                        }
                        (None, Some(code), Event::SubmitSucceeded { http, .. }) if !submitting => {
                            if let Some(password) = http.password {
                                let paired = pairing::Pairing { url: http.url, password };
                                s.kernel.slots.get_mut(&CONNECT_SCREEN).session.step(ScreenEvent::Redeemed { attempt, code, paired });
                            }
                            return;
                        }
                        (None, _, ev) => ev,
                    };
                    if submitting {
                        dispatch_form(s, event, tx);
                    }
                }) as Apply);
            });
        }
        Effect::TimerStart { attempt } => {
            let deliver = s.deliverer();
            rune::task::spawn_after("connect-screen-timeout", Duration::from_millis(machine::CONNECT_TIMEOUT_MS), move || {
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_attempt(s, attempt, Event::SubmitTimedOut { attempt }, tx);
                }) as Apply);
            })
            .ok();
        }
        Effect::TimerStop => {}
        Effect::Save(save) => {
            let server = match save {
                Save::Add(server) | Save::Replace { server, .. } => server,
            };
            if let Some(own) = super::runtime::own_server()
                && super::runtime::same_endpoint_base(&server.http.url, &own.base)
            {
                super::dialog::apply_page_server_auth(s, &own, &server, tx);
            } else {
                let key = super::key_for_url(&server.http.url);
                super::add(s, server);
                super::health::nudge(s, &key, tx);
            }
        }
        Effect::Close { .. } => {
            s.kernel.slots.get_mut(&CONNECT_SCREEN).close_session();
        }
    }
}

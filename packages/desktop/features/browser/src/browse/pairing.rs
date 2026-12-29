//! One-click external browser pairing banner state machine, OS default-browser detection, and
//! background `browse install --agent none --no-modify-path` runner.
//!
//! Shown only on native builds, after the cookie-import banner is done/dismissed (`welcomed`),
//! when `browse` is installed, no external browser is paired/connected, and the OS default
//! browser is not Safari (Chromium + Firefox beta only).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use super::paths::{fetch_extension_status, no_window, read_relay_token, resolve_relay_port};
use crate::host::BrowserSurfaceHost;

const STORE_NS: &str = "plugin.browser";
const STORE_KEY: &str = "rune.browsePairingDismissed";
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECTED_SHOW: Duration = Duration::from_secs(4);
const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Coarse OS default-browser family for pairing eligibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultBrowser {
    Chromium,
    Firefox,
    Safari,
}

/// Explicit state machine for the in-pane browser pairing banner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PairingState {
    #[default]
    Hidden,
    Checking,
    Offer {
        firefox: bool,
    },
    Pairing {
        firefox: bool,
        deadline: Instant,
    },
    Connected {
        dismiss_at: Instant,
    },
    Failed {
        firefox: bool,
    },
    Dismissed,
}

impl PairingState {
    #[inline]
    pub fn is_visible(&self) -> bool {
        matches!(
            self,
            Self::Offer { .. } | Self::Pairing { .. } | Self::Connected { .. } | Self::Failed { .. }
        )
    }

    pub fn next_wake(&self) -> Option<Instant> {
        match *self {
            Self::Pairing { deadline, .. } => Some(deadline),
            Self::Connected { dismiss_at } => Some(dismiss_at),
            _ => None,
        }
    }
}

pub enum PairingEvent {
    Check,
    CheckDone { eligible: bool, firefox: bool },
    Connect { now: Instant },
    PairSucceeded { now: Instant },
    PairFailed,
    Tick { now: Instant },
    Dismiss,
    AlreadyDismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingEffect {
    None,
    SpawnCheck,
    SpawnInstall { firefox: bool },
    PersistDismissed,
}

pub fn step_pairing(state: &mut PairingState, event: PairingEvent) -> PairingEffect {
    match event {
        PairingEvent::AlreadyDismissed => {
            *state = PairingState::Dismissed;
            PairingEffect::None
        }
        PairingEvent::Check => {
            if !matches!(*state, PairingState::Hidden) {
                return PairingEffect::None;
            }
            *state = PairingState::Checking;
            PairingEffect::SpawnCheck
        }
        PairingEvent::CheckDone { eligible, firefox } => {
            if !matches!(*state, PairingState::Checking) {
                return PairingEffect::None;
            }
            if eligible {
                *state = PairingState::Offer { firefox };
            } else {
                // Already paired or Safari default: hide for this session without writing a
                // permanent dismissal so switching browsers later can still offer.
                *state = PairingState::Dismissed;
            }
            PairingEffect::None
        }
        PairingEvent::Connect { now } => {
            let firefox = match *state {
                PairingState::Offer { firefox } | PairingState::Failed { firefox } => firefox,
                _ => return PairingEffect::None,
            };
            *state = PairingState::Pairing { firefox, deadline: now + PAIRING_TIMEOUT };
            PairingEffect::SpawnInstall { firefox }
        }
        PairingEvent::PairSucceeded { now } => {
            if !matches!(*state, PairingState::Pairing { .. }) {
                return PairingEffect::None;
            }
            *state = PairingState::Connected { dismiss_at: now + CONNECTED_SHOW };
            PairingEffect::PersistDismissed
        }
        PairingEvent::PairFailed => {
            let PairingState::Pairing { firefox, .. } = *state else {
                return PairingEffect::None;
            };
            *state = PairingState::Failed { firefox };
            PairingEffect::None
        }
        PairingEvent::Tick { now } => match *state {
            PairingState::Pairing { firefox, deadline } if now >= deadline => {
                *state = PairingState::Failed { firefox };
                PairingEffect::None
            }
            PairingState::Connected { dismiss_at } if now >= dismiss_at => {
                *state = PairingState::Dismissed;
                PairingEffect::None
            }
            _ => PairingEffect::None,
        },
        PairingEvent::Dismiss => {
            if matches!(*state, PairingState::Dismissed) {
                return PairingEffect::None;
            }
            *state = PairingState::Dismissed;
            PairingEffect::PersistDismissed
        }
    }
}

pub(crate) enum PairingMsg {
    CheckDone { eligible: bool, firefox: bool },
    PairDone { ok: bool },
}

/// Channel holding async pairing worker completions for one window (stored in `PromptUiState`).
pub struct PairingRuntime {
    pub state: PairingState,
    pub(crate) bin: Option<PathBuf>,
    tx: Sender<PairingMsg>,
    rx: Receiver<PairingMsg>,
}

impl Default for PairingRuntime {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            state: PairingState::Hidden,
            bin: None,
            tx,
            rx,
        }
    }
}

impl PairingRuntime {
    pub(crate) fn try_recv(&self) -> Option<PairingMsg> {
        self.rx.try_recv().ok()
    }
}

fn persist_dismissed(app: &dyn BrowserSurfaceHost) {
    if app.storage_on_disk() {
        app.storage_set_and_commit(STORE_NS, STORE_KEY, "1".to_owned());
    }
}

fn is_persisted_dismissed(app: &dyn BrowserSurfaceHost) -> bool {
    app.storage_text(STORE_NS, STORE_KEY)
        .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
}

/// Starts the one-shot eligibility check once `browse` is installed and the cookie-import banner
/// is done/dismissed (`welcomed == true`).
pub(super) fn maybe_check(app: &mut dyn BrowserSurfaceHost, bin: &PathBuf) {
    if !matches!(app.prompts_untracked().pairing.state, PairingState::Hidden) {
        return;
    }
    if is_persisted_dismissed(app) {
        let _ = step_pairing(&mut app.prompts_mut().pairing.state, PairingEvent::AlreadyDismissed);
        return;
    }
    if !app.browser_pref_bool("welcomed", false) {
        return;
    }
    let waker = app.raw_waker();
    let (eff, tx) = {
        let p = &mut app.prompts_mut().pairing;
        p.bin = Some(bin.clone());
        let eff = step_pairing(&mut p.state, PairingEvent::Check);
        (eff, p.tx.clone())
    };
    if eff == PairingEffect::SpawnCheck {
        spawn_check(tx, waker);
    }
}

/// Drains async pairing worker completions and expires `Pairing` / `Connected` timers.
pub(super) fn poll(app: &mut dyn BrowserSurfaceHost, now: Instant) -> bool {
    let mut msgs = Vec::new();
    while let Some(msg) = app.prompts_untracked().pairing.try_recv() {
        msgs.push(msg);
    }
    let timer_due = app
        .prompts_untracked()
        .pairing
        .state
        .next_wake()
        .is_some_and(|due| now >= due);
    if msgs.is_empty() && !timer_due {
        return false;
    }
    let mut persist = false;
    let before = app.prompts_untracked().pairing.state.clone();
    {
        let st = &mut app.prompts_mut().pairing.state;
        for msg in msgs {
            let eff = match msg {
                PairingMsg::CheckDone { eligible, firefox } => {
                    step_pairing(st, PairingEvent::CheckDone { eligible, firefox })
                }
                PairingMsg::PairDone { ok: true } => {
                    step_pairing(st, PairingEvent::PairSucceeded { now })
                }
                PairingMsg::PairDone { ok: false } => step_pairing(st, PairingEvent::PairFailed),
            };
            persist |= eff == PairingEffect::PersistDismissed;
        }
        if timer_due {
            let eff = step_pairing(st, PairingEvent::Tick { now });
            persist |= eff == PairingEffect::PersistDismissed;
        }
    }
    if persist {
        persist_dismissed(app);
    }
    let changed = app.prompts_untracked().pairing.state != before;
    if changed {
        app.touch_browser();
    }
    changed
}

/// Triggered when the user clicks "Connect browser" or "Try again" in `bars.rs`.
pub fn start_pairing(app: &mut dyn BrowserSurfaceHost) {
    let now = Instant::now();
    let waker = app.raw_waker();
    let (eff, bin, tx) = {
        let p = &mut app.prompts_mut().pairing;
        let eff = step_pairing(&mut p.state, PairingEvent::Connect { now });
        (eff, p.bin.clone(), p.tx.clone())
    };
    if let PairingEffect::SpawnInstall { firefox } = eff
        && let Some(bin) = bin
    {
        spawn_install(bin, firefox, tx, waker);
    }
    app.touch_browser();
}

/// Triggered when the user clicks "Not now" or the close icon in `bars.rs`.
pub fn dismiss_pairing(app: &mut dyn BrowserSurfaceHost) {
    let eff = step_pairing(&mut app.prompts_mut().pairing.state, PairingEvent::Dismiss);
    if eff == PairingEffect::PersistDismissed {
        persist_dismissed(app);
    }
    app.touch_browser();
}

fn spawn_check(tx: Sender<PairingMsg>, waker: Option<Waker>) {
    let _ = std::thread::Builder::new()
        .name("browse-pair-check".into())
        .spawn(move || {
            let default = detect_default_browser();
            let (eligible, firefox) = match default {
                DefaultBrowser::Safari => (false, false),
                DefaultBrowser::Chromium | DefaultBrowser::Firefox => {
                    let already = read_relay_token().is_some_and(|token| {
                        let port = resolve_relay_port();
                        fetch_extension_status(port, &token, false)
                            .is_ok_and(|s| s.external_paired_or_connected())
                    });
                    (!already, default == DefaultBrowser::Firefox)
                }
            };
            let _ = tx.send(PairingMsg::CheckDone { eligible, firefox });
            if let Some(w) = waker {
                w();
            }
        });
}

fn spawn_install(bin: PathBuf, firefox: bool, tx: Sender<PairingMsg>, waker: Option<Waker>) {
    let _ = std::thread::Builder::new()
        .name("browse-pair-install".into())
        .spawn(move || {
            let mut cmd = Command::new(&bin);
            cmd.args(["install", "--agent", "none", "--no-modify-path"]);
            if firefox {
                cmd.arg("--firefox");
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            no_window(&mut cmd);

            let ok = match cmd.spawn() {
                Ok(mut child) => {
                    let deadline = Instant::now() + PAIRING_TIMEOUT;
                    loop {
                        if let Some(token) = read_relay_token() {
                            let port = resolve_relay_port();
                            if fetch_extension_status(port, &token, false)
                                .is_ok_and(|s| s.external_connected())
                            {
                                break true;
                            }
                        }
                        match child.try_wait() {
                            Ok(Some(status)) => {
                                let connected = read_relay_token().is_some_and(|token| {
                                    fetch_extension_status(resolve_relay_port(), &token, false)
                                        .is_ok_and(|s| s.external_connected())
                                });
                                break connected || status.success();
                            }
                            Ok(None) => {}
                            Err(_) => break false,
                        }
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            break false;
                        }
                        std::thread::sleep(STATUS_POLL_INTERVAL);
                    }
                }
                Err(_) => false,
            };
            let _ = tx.send(PairingMsg::PairDone { ok });
            if let Some(w) = waker {
                w();
            }
        });
}

fn classify_browser_id(raw: &str) -> DefaultBrowser {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("safari") {
        DefaultBrowser::Safari
    } else if lower.contains("firefox")
        || lower.contains("librewolf")
        || lower.contains("waterfox")
        || lower.contains("zen")
    {
        DefaultBrowser::Firefox
    } else {
        DefaultBrowser::Chromium
    }
}

/// Detects the user's OS default `https` browser without `unsafe` code.
pub fn detect_default_browser() -> DefaultBrowser {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("reg.exe");
        cmd.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
            "/v",
            "ProgId",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        no_window(&mut cmd);
        if let Ok(out) = cmd.output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = text.lines().find(|l| l.contains("ProgId"))
                && let Some(prog_id) = line.split_whitespace().last()
            {
                return classify_browser_id(prog_id);
            }
        }
        DefaultBrowser::Chromium
    }
    #[cfg(target_os = "macos")]
    {
        let Some(home) = super::paths::home_dir() else {
            return DefaultBrowser::Safari;
        };
        let plist = home
            .join("Library")
            .join("Preferences")
            .join("com.apple.LaunchServices")
            .join("com.apple.launchservices.secure.plist");
        let mut cmd = Command::new("plutil");
        cmd.args(["-convert", "json", "-o", "-"])
            .arg(&plist)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(out) = cmd.output()
            && out.status.success()
            && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
            && let Some(handlers) = val.get("LSHandlers").and_then(serde_json::Value::as_array)
        {
            for h in handlers {
                if h.get("LSHandlerURLScheme").and_then(serde_json::Value::as_str) == Some("https")
                    && let Some(role) = h.get("LSHandlerRoleAll").and_then(serde_json::Value::as_str)
                {
                    return classify_browser_id(role);
                }
            }
        }
        // Safari is macOS's default when no explicit `https` LSHandler override exists.
        DefaultBrowser::Safari
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut cmd = Command::new("xdg-settings");
        cmd.args(["get", "default-web-browser"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(out) = cmd.output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if !text.trim().is_empty() {
                return classify_browser_id(text.trim());
            }
        }
        DefaultBrowser::Chromium
    }
    #[cfg(not(any(windows, unix)))]
    {
        DefaultBrowser::Chromium
    }
}

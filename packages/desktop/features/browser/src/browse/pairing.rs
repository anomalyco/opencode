//! One-click external browser pairing banner, authoritative banner-sequence gate, OS
//! default-browser detection, and background `browse install --agent none --no-modify-path` runner.
//!
//! Banner ordering (strictly at most one user banner at a time):
//! 1. OpenCode Browse pairing banner (native Rust `bars.rs`) — shown FIRST when eligible (native,
//!    not dismissed/connected, no external browser paired, OS default browser is not Safari).
//!    While `browse` is discovering/installing/checking/showing/pairing, `BannerGate::Browse`
//!    suppresses the cookie-import banner in `plugins/browser/tabs.js` so it never flashes or
//!    stacks.
//! 2. When the user dismisses (`Not now`) or completes pairing, the gate persists
//!    `BannerGate::WaitNextTab`: neither banner shows on existing tabs (including across app
//!    restarts) until the next **new** browser tab is opened (never on restoring saved tabs).
//! 3. If Browse pairing is ineligible (already paired, Safari, install unavailable, or disabled in
//!    fixture/headless runs), the gate moves to `BannerGate::CookieImportIneligible` so the
//!    cookie-import banner shows immediately without waiting for a new tab.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use super::paths::{fetch_extension_status, no_window, read_relay_token, resolve_relay_port};
use crate::host::BrowserSurfaceHost;

const STORE_PLUGIN: &str = "browser";
const STORE_NS: &str = "plugin.browser";
const GATE_KEY: &str = "rune.bannerGate";
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECTED_SHOW: Duration = Duration::from_secs(4);
const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(2);
const CHECK_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
];

/// Authoritative persisted sequence gate shared between Rust (`bars.rs`) and JS
/// (`plugins/browser/tabs.js` via `Store.Value("rune.bannerGate", "browse")`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BannerGate {
    /// Browse pairing has priority (including while checking). Cookie-import is suppressed.
    #[default]
    Browse,
    /// User dismissed or completed Browse pairing. Neither banner appears on existing tabs
    /// (persisted across restarts) until the next new browser tab opens.
    WaitNextTab,
    /// A new browser tab opened after `WaitNextTab`; cookie-import may show normally (persisted).
    CookieImport,
    /// Browse pairing was ineligible on this launch (Safari, already paired, install failed, or
    /// fixture/headless). Cookie-import may show immediately; re-checked on the next live launch.
    CookieImportIneligible,
}

impl BannerGate {
    pub fn from_stored(raw: Option<&str>) -> Self {
        let Some(text) = raw else { return Self::Browse };
        let trimmed = text.trim().trim_matches('"');
        match trimmed {
            "wait-next-tab" => Self::WaitNextTab,
            "cookie-import" => Self::CookieImport,
            "cookie-import-ineligible" => Self::CookieImportIneligible,
            _ => Self::Browse,
        }
    }

    pub fn as_json(self) -> &'static str {
        match self {
            Self::Browse => "\"browse\"",
            Self::WaitNextTab => "\"wait-next-tab\"",
            Self::CookieImport => "\"cookie-import\"",
            Self::CookieImportIneligible => "\"cookie-import-ineligible\"",
        }
    }

    /// True when the native Browse pairing bar is allowed to render.
    /// Disjoint from `CookieImport | CookieImportIneligible` (the only states where JS renders
    /// the cookie-import banner), so both banners can never appear simultaneously.
    #[inline]
    pub fn allows_pairing_bar(self, state: &PairingState) -> bool {
        match self {
            Self::Browse => true,
            // Keep the brief 4 s "connected" confirmation visible after persisting `WaitNextTab`.
            Self::WaitNextTab => matches!(state, PairingState::Connected { .. }),
            Self::CookieImport | Self::CookieImportIneligible => false,
        }
    }
}

pub enum GateEvent {
    /// Live launch started: re-evaluate a prior launch's transient `CookieImportIneligible`.
    LiveLaunch,
    /// Browse pairing is ineligible (Safari, already paired, install failed, or disabled).
    BrowseIneligible,
    /// User dismissed (`Not now` / close) or completed Browse pairing.
    BrowseActioned,
    /// A brand-new browser tab was opened (never fired when restoring saved tabs).
    NewTabOpened,
}

/// Advances [`BannerGate`], returning `true` when the gate changed and must be persisted/notified.
pub fn step_gate(gate: &mut BannerGate, event: GateEvent) -> bool {
    let next = match (*gate, event) {
        (BannerGate::CookieImportIneligible, GateEvent::LiveLaunch) => BannerGate::Browse,
        (BannerGate::Browse, GateEvent::BrowseIneligible) => BannerGate::CookieImportIneligible,
        (BannerGate::Browse, GateEvent::BrowseActioned) => BannerGate::WaitNextTab,
        (BannerGate::WaitNextTab, GateEvent::NewTabOpened) => BannerGate::CookieImport,
        (cur, _) => cur,
    };
    if next == *gate {
        return false;
    }
    *gate = next;
    true
}

/// Coarse OS default-browser family for pairing eligibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultBrowser {
    Chromium,
    Firefox,
    Safari,
}

/// Detected OS default browser family and short display name (e.g. `"Helium"`, `"Chrome"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetectedBrowser {
    pub family: DefaultBrowser,
    pub name: Option<&'static str>,
}

/// Explicit state machine for the in-pane browser pairing banner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PairingState {
    #[default]
    Hidden,
    Checking {
        attempt: u8,
    },
    RetryCheck {
        retry_at: Instant,
        attempt: u8,
    },
    Offer {
        firefox: bool,
        browser_name: Option<&'static str>,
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
            Self::RetryCheck { retry_at, .. } => Some(retry_at),
            Self::Pairing { deadline, .. } => Some(deadline),
            Self::Connected { dismiss_at } => Some(dismiss_at),
            _ => None,
        }
    }
}

pub enum PairingEvent {
    Check,
    CheckDone {
        eligible: bool,
        firefox: bool,
        browser_name: Option<&'static str>,
    },
    CheckUnavailable { now: Instant },
    Connect { now: Instant },
    PairSucceeded { now: Instant },
    PairFailed,
    Tick { now: Instant },
    Dismiss,
    AlreadyDone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingEffect {
    None,
    SpawnCheck,
    SpawnInstall { firefox: bool },
    GateIneligible,
    GateActioned,
}

pub fn step_pairing(state: &mut PairingState, event: PairingEvent) -> PairingEffect {
    match event {
        PairingEvent::AlreadyDone => {
            *state = PairingState::Dismissed;
            PairingEffect::None
        }
        PairingEvent::Check => {
            if !matches!(*state, PairingState::Hidden) {
                return PairingEffect::None;
            }
            *state = PairingState::Checking { attempt: 0 };
            PairingEffect::SpawnCheck
        }
        PairingEvent::CheckDone { eligible, firefox, browser_name } => {
            if !matches!(*state, PairingState::Checking { .. }) {
                return PairingEffect::None;
            }
            if eligible {
                *state = PairingState::Offer { firefox, browser_name };
                PairingEffect::None
            } else {
                *state = PairingState::Dismissed;
                PairingEffect::GateIneligible
            }
        }
        PairingEvent::CheckUnavailable { now } => {
            let PairingState::Checking { attempt } = *state else {
                return PairingEffect::None;
            };
            if let Some(&delay) = CHECK_RETRY_DELAYS.get(usize::from(attempt)) {
                *state = PairingState::RetryCheck { retry_at: now + delay, attempt: attempt + 1 };
                PairingEffect::None
            } else {
                // Relay stayed unreachable; fail closed instead of offering pairing to an
                // already-paired user, and unblock the cookie-import banner.
                *state = PairingState::Dismissed;
                PairingEffect::GateIneligible
            }
        }
        PairingEvent::Connect { now } => {
            let firefox = match *state {
                PairingState::Offer { firefox, .. } | PairingState::Failed { firefox } => firefox,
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
            PairingEffect::GateActioned
        }
        PairingEvent::PairFailed => {
            let PairingState::Pairing { firefox, .. } = *state else {
                return PairingEffect::None;
            };
            *state = PairingState::Failed { firefox };
            PairingEffect::None
        }
        PairingEvent::Tick { now } => match *state {
            PairingState::RetryCheck { retry_at, attempt } if now >= retry_at => {
                *state = PairingState::Checking { attempt };
                PairingEffect::SpawnCheck
            }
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
            PairingEffect::GateActioned
        }
    }
}

pub(crate) enum PairingMsg {
    CheckDone {
        eligible: bool,
        firefox: bool,
        browser_name: Option<&'static str>,
    },
    CheckUnavailable,
    PairDone { ok: bool },
}

/// Pairing banner state, authoritative sequence gate, and worker channel (in `PromptUiState`).
pub struct PairingRuntime {
    pub gate: BannerGate,
    pub state: PairingState,
    pub(crate) bin: Option<PathBuf>,
    tx: Sender<PairingMsg>,
    rx: Receiver<PairingMsg>,
}

impl Default for PairingRuntime {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            gate: BannerGate::Browse,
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

fn write_gate(app: &dyn BrowserSurfaceHost, gate: BannerGate) {
    app.storage_set_and_commit(STORE_NS, GATE_KEY, gate.as_json().to_owned());
    app.notify_store_changed(STORE_PLUGIN, GATE_KEY);
}

fn read_gate(app: &dyn BrowserSurfaceHost) -> BannerGate {
    let raw = app.storage_text(STORE_NS, GATE_KEY);
    BannerGate::from_stored(raw.as_deref())
}

fn apply_gate_event(app: &mut dyn BrowserSurfaceHost, event: GateEvent) -> bool {
    let mut gate = app.prompts_untracked().pairing.gate;
    if !step_gate(&mut gate, event) {
        return false;
    }
    app.prompts_mut().pairing.gate = gate;
    write_gate(app, gate);
    true
}

/// Sets the banner gate directly (used by `--scene` fixtures to preview each stage).
pub fn set_gate_for_scene(app: &mut dyn BrowserSurfaceHost, gate: BannerGate) {
    app.prompts_mut().pairing.gate = gate;
    write_gate(app, gate);
    app.touch_browser();
}

/// Loads the persisted [`BannerGate`] at window setup / launch so cookie-import never flashes
/// before the Browse pairing eligibility check finishes, while fixture/headless runs keep showing
/// cookie-import normally.
pub(super) fn sync_gate_on_setup(app: &mut dyn BrowserSurfaceHost, browse_enabled: bool) {
    let mut gate = read_gate(app);
    let mut write = false;
    if browse_enabled {
        if step_gate(&mut gate, GateEvent::LiveLaunch) {
            write = true;
        }
    } else if !app.storage_on_disk()
        && matches!(app.prompts_untracked().pairing.state, PairingState::Hidden)
        && step_gate(&mut gate, GateEvent::BrowseIneligible)
    {
        write = true;
    }
    let already_done = matches!(gate, BannerGate::WaitNextTab | BannerGate::CookieImport);
    {
        let p = &mut app.prompts_mut().pairing;
        p.gate = gate;
        if already_done {
            let _ = step_pairing(&mut p.state, PairingEvent::AlreadyDone);
        }
    }
    if write {
        write_gate(app, gate);
    }
}

/// Releases the gate to `CookieImportIneligible` when `browse` cannot be installed right now
/// (e.g. offline) so the cookie-import banner is not suppressed indefinitely.
pub(super) fn on_install_unavailable(app: &mut dyn BrowserSurfaceHost) {
    if apply_gate_event(app, GateEvent::BrowseIneligible) {
        app.touch_browser();
    }
}

/// Called when a **new** browser tab is opened (never when restoring saved tabs on relaunch).
/// Advances `WaitNextTab -> CookieImport` so the cookie-import banner can appear on the new tab
/// without ever popping in immediately on the tab where Browse pairing was dismissed/completed.
pub fn on_new_browser_tab_opened(app: &mut dyn BrowserSurfaceHost) {
    if app.prompts_untracked().pairing.gate != BannerGate::WaitNextTab {
        return;
    }
    if matches!(app.prompts_untracked().pairing.state, PairingState::Connected { .. }) {
        let _ = step_pairing(&mut app.prompts_mut().pairing.state, PairingEvent::AlreadyDone);
    }
    if apply_gate_event(app, GateEvent::NewTabOpened) {
        app.touch_browser();
    }
}

/// Starts the one-shot eligibility check once `browse` is installed (shown FIRST, before the
/// cookie-import banner).
pub(super) fn maybe_check(app: &mut dyn BrowserSurfaceHost, bin: &Path) {
    let gate = read_gate(app);
    if gate != app.prompts_untracked().pairing.gate {
        app.prompts_mut().pairing.gate = gate;
    }
    if gate != BannerGate::Browse {
        if !matches!(app.prompts_untracked().pairing.state, PairingState::Dismissed) {
            let _ = step_pairing(&mut app.prompts_mut().pairing.state, PairingEvent::AlreadyDone);
        }
        return;
    }
    if !matches!(app.prompts_untracked().pairing.state, PairingState::Hidden) {
        return;
    }
    let waker = app.raw_waker();
    let (eff, tx) = {
        let p = &mut app.prompts_mut().pairing;
        p.bin = Some(bin.to_path_buf());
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
    let mut gate_event = None;
    let mut retry_check = false;
    let before = app.prompts_untracked().pairing.state.clone();
    let tx = {
        let p = &mut app.prompts_mut().pairing;
        for msg in msgs {
            let eff = match msg {
                PairingMsg::CheckDone { eligible, firefox, browser_name } => {
                    step_pairing(&mut p.state, PairingEvent::CheckDone { eligible, firefox, browser_name })
                }
                PairingMsg::CheckUnavailable => {
                    step_pairing(&mut p.state, PairingEvent::CheckUnavailable { now })
                }
                PairingMsg::PairDone { ok: true } => {
                    step_pairing(&mut p.state, PairingEvent::PairSucceeded { now })
                }
                PairingMsg::PairDone { ok: false } => step_pairing(&mut p.state, PairingEvent::PairFailed),
            };
            match eff {
                PairingEffect::GateIneligible => gate_event = Some(GateEvent::BrowseIneligible),
                PairingEffect::GateActioned => gate_event = Some(GateEvent::BrowseActioned),
                _ => {}
            }
        }
        if timer_due && step_pairing(&mut p.state, PairingEvent::Tick { now }) == PairingEffect::SpawnCheck {
            retry_check = true;
        }
        retry_check.then(|| p.tx.clone())
    };
    if let Some(tx) = tx {
        spawn_check(tx, app.raw_waker());
    }
    let gate_changed = gate_event.is_some_and(|ev| apply_gate_event(app, ev));
    let changed = gate_changed || app.prompts_untracked().pairing.state != before;
    if changed {
        app.touch_browser();
    }
    changed
}

/// Triggered when the user clicks "Connect" or "Try again" in `bars.rs`.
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
    if eff == PairingEffect::GateActioned {
        let _ = apply_gate_event(app, GateEvent::BrowseActioned);
    }
    app.touch_browser();
}

fn spawn_check(tx: Sender<PairingMsg>, waker: Option<Waker>) {
    std::thread::Builder::new()
        .name("browse-pair-check".into())
        .spawn(move || {
            let detected = detect_default_browser();
            let msg = match detected.family {
                DefaultBrowser::Safari => {
                    PairingMsg::CheckDone { eligible: false, firefox: false, browser_name: detected.name }
                }
                DefaultBrowser::Chromium | DefaultBrowser::Firefox => {
                    let status = read_relay_token()
                        .and_then(|token| fetch_extension_status(resolve_relay_port(), &token, false).ok());
                    match status {
                        Some(s) => PairingMsg::CheckDone {
                            eligible: !s.external_paired_or_connected(),
                            firefox: detected.family == DefaultBrowser::Firefox,
                            browser_name: detected.name,
                        },
                        None => PairingMsg::CheckUnavailable,
                    }
                }
            };
            tx.send(msg).ok();
            if let Some(w) = waker {
                w();
            }
        })
        .ok();
}

fn spawn_install(bin: PathBuf, firefox: bool, tx: Sender<PairingMsg>, waker: Option<Waker>) {
    std::thread::Builder::new()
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
                                let check = || {
                                    read_relay_token().is_some_and(|token| {
                                        fetch_extension_status(resolve_relay_port(), &token, false)
                                            .is_ok_and(|s| s.external_connected())
                                    })
                                };
                                let mut connected = check();
                                // `browse install` can exit 0 without an active browser (e.g.
                                // paired-offline or headless); re-check once and require a real
                                // connection instead of trusting exit status alone.
                                if !connected && status.success() {
                                    std::thread::sleep(Duration::from_millis(250));
                                    connected = check();
                                }
                                break connected;
                            }
                            Ok(None) => {}
                            Err(_) => break false,
                        }
                        if Instant::now() >= deadline {
                            child.kill().ok();
                            child.wait().ok();
                            break false;
                        }
                        std::thread::sleep(STATUS_POLL_INTERVAL);
                    }
                }
                Err(_) => false,
            };
            tx.send(PairingMsg::PairDone { ok }).ok();
            if let Some(w) = waker {
                w();
            }
        })
        .ok();
}

fn classify_browser_id(raw: &str) -> DetectedBrowser {
    let lower = raw.to_ascii_lowercase();
    let (family, name) = if lower.contains("safari") {
        (DefaultBrowser::Safari, Some("Safari"))
    } else if lower.contains("librewolf") {
        (DefaultBrowser::Firefox, Some("LibreWolf"))
    } else if lower.contains("waterfox") {
        (DefaultBrowser::Firefox, Some("Waterfox"))
    } else if lower.contains("floorp") {
        (DefaultBrowser::Firefox, Some("Floorp"))
    } else if lower.contains("zen") {
        (DefaultBrowser::Firefox, Some("Zen"))
    } else if lower.contains("firefox") {
        (DefaultBrowser::Firefox, Some("Firefox"))
    } else if lower.contains("helium") {
        (DefaultBrowser::Chromium, Some("Helium"))
    } else if lower.contains("brave") {
        (DefaultBrowser::Chromium, Some("Brave"))
    } else if lower.contains("vivaldi") {
        (DefaultBrowser::Chromium, Some("Vivaldi"))
    } else if lower.contains("opera") {
        (DefaultBrowser::Chromium, Some("Opera"))
    } else if lower.contains("thebrowser.dia") || lower.starts_with("dia") {
        (DefaultBrowser::Chromium, Some("Dia"))
    } else if lower.contains("thebrowser.browser")
        || lower.contains("thebrowsercompany.arc")
        || lower.starts_with("arc")
        || lower.contains(".arc")
        || lower.contains("arc-")
    {
        (DefaultBrowser::Chromium, Some("Arc"))
    } else if lower.contains("comet") {
        (DefaultBrowser::Chromium, Some("Comet"))
    } else if lower.contains("msedge") || lower.contains("edgemac") || lower.contains("edge") {
        (DefaultBrowser::Chromium, Some("Edge"))
    } else if lower.contains("chromium") {
        (DefaultBrowser::Chromium, Some("Chromium"))
    } else if lower.contains("chrome") {
        (DefaultBrowser::Chromium, Some("Chrome"))
    } else {
        (DefaultBrowser::Chromium, None)
    };
    DetectedBrowser { family, name }
}

/// Detects the user's OS default `https` browser without `unsafe` code.
pub fn detect_default_browser() -> DetectedBrowser {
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
        DetectedBrowser { family: DefaultBrowser::Chromium, name: None }
    }
    #[cfg(target_os = "macos")]
    {
        let Some(home) = super::paths::home_dir() else {
            return DetectedBrowser { family: DefaultBrowser::Safari, name: Some("Safari") };
        };
        let plist = home
            .join("Library")
            .join("Preferences")
            .join("com.apple.LaunchServices")
            .join("com.apple.launchservices.secure.plist");
        let mut cmd = Command::new("plutil");
        cmd.args(["-convert", "xml1", "-o", "-"])
            .arg(&plist)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(out) = cmd.output()
            && out.status.success()
            && let Ok(xml) = std::str::from_utf8(&out.stdout)
            && let Some(role) = parse_https_handler_xml(xml)
        {
            return classify_browser_id(role);
        }
        // Safari is macOS's default when no explicit `https` LSHandler override exists.
        DetectedBrowser { family: DefaultBrowser::Safari, name: Some("Safari") }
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
        DetectedBrowser { family: DefaultBrowser::Chromium, name: None }
    }
    #[cfg(not(any(windows, unix)))]
    {
        DetectedBrowser { family: DefaultBrowser::Chromium, name: None }
    }
}

/// Extracts `LSHandlerRoleAll` for the `https` `LSHandlerURLScheme` entry from `plutil -convert
/// xml1` output. Unlike `-convert json`, `xml1` succeeds when unrelated entries hold `<date>` or
/// `<data>` values.
#[cfg(target_os = "macos")]
fn parse_https_handler_xml(xml: &str) -> Option<&str> {
    let (_, after_key) = xml.split_once("<key>LSHandlers</key>")?;
    let (_, after_arr) = after_key.split_once("<array>")?;
    let mut pos = 0usize;
    let mut depth = 0usize; // 0 = inside LSHandlers <array>, 1 = entry <dict>, >=2 = nested
    let mut is_https = false;
    let mut role: Option<&str> = None;
    let mut pending_key: Option<&str> = None;
    while let Some(rel) = after_arr[pos..].find('<') {
        let start = pos + rel;
        let end = start + after_arr[start..].find('>')? + 1;
        let tag = &after_arr[start..end];
        pos = end;
        match tag {
            "<dict>" | "<array>" => {
                if depth == 0 && tag == "<dict>" {
                    is_https = false;
                    role = None;
                }
                pending_key = None;
                depth += 1;
            }
            "</dict>" | "</array>" => {
                if depth == 0 {
                    break; // closing </array> of LSHandlers
                }
                if depth == 1 && tag == "</dict>" && is_https && let Some(r) = role {
                    return Some(r);
                }
                pending_key = None;
                depth -= 1;
            }
            "<key>" if depth == 1 => {
                let close = pos + after_arr[pos..].find("</key>")?;
                pending_key = Some(after_arr[pos..close].trim());
                pos = close + 6;
            }
            "<string>" if depth == 1 => {
                let close = pos + after_arr[pos..].find("</string>")?;
                let val = after_arr[pos..close].trim();
                pos = close + 9;
                match pending_key.take() {
                    Some("LSHandlerURLScheme") => is_https = val.eq_ignore_ascii_case("https"),
                    Some("LSHandlerRoleAll") if !val.is_empty() && val != "-" => role = Some(val),
                    _ => {}
                }
            }
            _ if depth == 1 => pending_key = None,
            _ => {}
        }
    }
    None
}

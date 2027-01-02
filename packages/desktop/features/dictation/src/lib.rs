//! Dictation through Hex: the mic in the composer's toolbar, or ⇧⌘M, records and puts the words
//! at the caret, ready to edit. A press starts and a second press (or the stop) finishes;
//! holding ⇧⌘M past `HOLD` talks until it comes up. Esc throws the recording away. Send or ⏎
//! while it listens finishes and sends with the words, as the iOS app's Send does; otherwise
//! nothing is sent.
//!
//! It looks like the OpenCode iOS app's composer: while it listens the mic is a quiet stop beside
//! Send, which shows a spinner while the words come; the words so far rise above the editor, and
//! "Preparing dictation…" and what went wrong sit in a tooltip or popover anchored above the mic
//! without changing the composer's height. `hex_client::dictate` runs each dictation on its
//! own thread over whatever the running Hex offers (its capture API, on the microphone chosen in
//! Hex, with the words so far where its model streams; on a Windows Hex from before that API, a
//! live stream from the app's own microphone, which also sends the words so far). Hex pastes nothing,
//! so the composer keeps its focus. An installed Hex that isn't running starts on the press.
//!
//! The mic shows only while Hex is present (and the dictation shortcut is ignored when it isn't).
//! Headless runs, scenes, fixtures, and the storybook use a fake Hex unless `SEER_HEX` names an
//! endpoint file, so they never open the microphone.
//!
//! The composer's first toolbar checks once whether Hex is installed (or its folder / an env
//! override is present); when absent, no watcher thread or OS directory watch starts until a later
//! dictation trigger finds Hex. Once running, the watcher thread checks only on folder changes.

#![forbid(unsafe_code)]

mod delivery;
mod dot_scope;
mod machine;
mod meter;
mod takeover;
mod view;
mod watch;

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, mpsc};

pub use hex_client::{Fix, Heard, Presence, Problem};
use hex_client::Cmd;
use rune::machine::{Attempt, Seq};
use rune::{Chord, ChordKey, ChordMod, Key, KeyEvent, PhysicalKeyCode, TextEdit, Tx, WakeKey, Waker};

use machine::{Effect, Event, Notice, Phase, Rec, step};
pub use meter::{EXPANDED_W, FeedbackStyle};
pub use takeover::{CANCEL_CLUSTER_W, can_takeover, takeover};
pub use view::{has_mic, overlay, preview, toolbar};
use watch::{Backend, WatchGuard};

/// Who Hex says is recording.
const SOURCE: &str = "OpenCode";
/// Holding the shortcut longer than this is push-to-talk: the recording ends when it comes up.
pub(crate) const HOLD: f64 = 0.3;
/// "Preparing dictation…" shows once Hex has taken this long to start, so a quick start shows
/// nothing but the stop.
pub(crate) const PREPARING_AFTER: f64 = 0.25;

/// The fake's transcription time.
const FAKE_TRANSCRIBE: f64 = 0.6;
/// How long the words may take after the stop. Hex transcribes on this computer, a long
/// dictation in a few seconds; past this it isn't coming: the words heard so far go into the
/// draft and the line says it didn't finish, rather than a spinner that never ends.
pub(crate) const FINISH_LIMIT: f64 = 30.0;
/// An obscured mic may have lost its key-up. Finish it rather than recording out of sight forever.
const COVER_LIMIT: f64 = 30.0;
/// How long a transient dictation error without a fix action (such as "Hex heard nothing") stays
/// above the mic before clearing on its own, matching toast duration.
pub(crate) const ERROR_TIMEOUT: f64 = 5.0;
/// The fake's start when the storybook asks for a slow one.
const FAKE_SLOW_START: f64 = 1.2;
pub const FAKE_WORDS: &str = "keep the retry budget as it is and add a test for the reconnect";
/// Even static wake key (`"dictpoll"`; `cold_pack.rs` reserves odd keys via `hash | 1`).
const DICTATION_WAKE_KEY: WakeKey = WakeKey::new(0x6469_6374_706f_6c6c);

/// Explicit state of this instance's keyed timer wake on `Tx`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum WakeState {
    #[default]
    Idle,
    Armed(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WakeEffect {
    Keep,
    Arm(f64),
    Cancel,
}

fn step_wake(state: &mut WakeState, due: Option<f64>, now: f64) -> WakeEffect {
    match (*state, due) {
        (WakeState::Idle, None) => WakeEffect::Keep,
        (WakeState::Armed(_), None) => {
            *state = WakeState::Idle;
            WakeEffect::Cancel
        }
        (WakeState::Armed(prev), Some(at)) if prev > now && prev.to_bits() == at.to_bits() => {
            WakeEffect::Keep
        }
        (_, Some(at)) => {
            *state = WakeState::Armed(at);
            WakeEffect::Arm(at)
        }
    }
}

fn fake_stall() -> bool {
    static STALL: OnceLock<bool> = OnceLock::new();
    *STALL.get_or_init(|| std::env::var_os("SEER_FAKE_STALL").is_some())
}

fn fake_words() -> &'static str {
    static WORDS: OnceLock<Option<Box<str>>> = OnceLock::new();
    WORDS
        .get_or_init(|| {
            std::env::var_os("SEER_FAKE_WORDS")
                .and_then(|v| v.into_string().ok())
                .map(String::into_boxed_str)
        })
        .as_deref()
        .unwrap_or(FAKE_WORDS)
}

/// Which submit shortcut ended a dictation recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubmitKind {
    #[default]
    Default,
    Alternate,
    QueueFirst,
    InPlace,
}

/// The exact primary key that started a push-to-talk hold on `key_down`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoldKey {
    /// Matched primary chord key from the specific Dictate chord that triggered the hold.
    pub chord: ChordKey,
    /// Physical hardware key captured on key-down when the platform reports one.
    pub physical: Option<PhysicalKeyCode>,
}

/// The editor that owned the press. A question recording never sends a prompt.
#[derive(PartialEq, Eq)]
pub enum DictationTarget<'a> {
    Prompt { route: u64, editing: Option<Cow<'a, str>>, shell: bool },
    Question { route: u64, form: Cow<'a, str>, field: Cow<'a, str> },
}

impl DictationTarget<'_> {
    /// Snapshot once at microphone start. Polls and key events compare borrowed ids.
    fn into_owned(self) -> DictationTarget<'static> {
        match self {
            Self::Prompt { route, editing, shell } => DictationTarget::Prompt {
                route,
                shell,
                editing: editing.map(|id| Cow::Owned(id.into_owned())),
            },
            Self::Question { route, form, field } => DictationTarget::Question {
                route,
                form: Cow::Owned(form.into_owned()),
                field: Cow::Owned(field.into_owned()),
            },
        }
    }
}

/// Host state and callbacks required by Hex voice dictation in the composer.
pub trait DictationHost: opencode_kernel::AppEnv {
    fn dictation(&self) -> &Dictation;
    fn dictation_mut(&mut self) -> &mut Dictation;
    /// A toolbar click explicitly targets the composer, even from another editor.
    fn focus_dictation_prompt(&mut self, tx: &mut Tx) -> bool;
    /// Use model focus: a poll runs before Rune commits a requested focus change.
    fn dictation_target(&self) -> Option<DictationTarget<'_>>;
    /// Only keyboard input belongs to the editor focused in the last committed tree.
    fn dictation_key_target(&self, tx: &Tx) -> Option<DictationTarget<'_>>;
    /// Whether the original editor still exists, independent of focus and covers.
    fn dictation_target_valid(&self, target: &DictationTarget<'_>) -> bool;
    /// Delivery can outlive focus, but never the owner.
    fn dictation_can_deliver(&self, target: &DictationTarget<'_>) -> bool;
    fn dictation_editor(&mut self, target: &DictationTarget<'_>) -> Option<&mut TextEdit>;
    /// If `ev` matches the host's configured Dictate shortcut (default ⇧⌘M), returns the exact
    /// primary key of the chord that matched so push-to-talk tracks only that key on release.
    fn dictate_bind_key(&self, ev: &KeyEvent, tx: &Tx) -> Option<HoldKey>;
    /// Keycap labels for the Dictate shortcut tooltip (e.g. `["⇧", "⌘", "M"]`).
    fn dictate_keycaps(&self) -> Vec<String> {
        Vec::new()
    }
    /// Element key the dictation notice anchors to (the mic, or a question's answer field).
    fn dictation_notice_anchor(&self) -> &'static str {
        "mic"
    }
    /// Hex's application support folder where `local-api.json` lives (`None` if unavailable).
    fn hex_support_dir(&self) -> Option<PathBuf>;
    /// Window waker used by the Hex presence watcher and dictation thread.
    fn dictation_waker(&self) -> Option<Waker>;
    /// Experimental voice-reactive feedback style (`Off` disables `/levels` and meter animation).
    fn dictation_feedback(&self) -> FeedbackStyle { FeedbackStyle::Off }
    /// Whether the full-composer dictation takeover is currently mounted.
    fn dictation_takeover(&self) -> bool { false }
    /// Submits the composer prompt after dictation finishes when Send or Return ended recording.
    fn submit_prompt(&mut self, kind: SubmitKind, launch_from: Option<&str>, tx: &mut Tx);
}

pub(crate) fn resolve_backend(host: &dyn DictationHost) -> &Backend {
    host.dictation().backend.get_or_init(|| watch::detect(host))
}

fn ensure_backend(host: &mut dyn DictationHost) {
    if host.dictation().backend.get().is_none() {
        let backend = watch::detect(&*host);
        drop(host.dictation().backend.set(backend));
    }
    if matches!(host.dictation().backend.get(), Some(Backend::Fake)) && host.dictation().presence.is_none() {
        host.dictation_mut().presence = Some(Presence::Running);
    }
}

fn reprobe(host: &mut dyn DictationHost) {
    ensure_backend(host);
    let presence = resolve_backend(&*host).reprobe();
    if presence != host.dictation().presence {
        host.dictation_mut().presence = presence;
    }
}

pub struct Dictation {
    pub(crate) backend: OnceCell<Backend>,
    /// Where Hex is, when known (`Backend::presence`).
    pub(crate) presence: Option<Presence>,
    /// Keeps this window's waker registered until this `Dictation` is dropped or replaced.
    pub(crate) watching: OnceCell<WatchGuard>,
    pub(crate) phase: Phase,
    /// What Hex's threads heard, tagged with their recording.
    heard: Arc<Mutex<Vec<(Attempt, Heard)>>>,
    /// Shared window waker slot so a pre-frame-0 recording adopts the waker once ready.
    waker: Arc<OnceLock<Waker>>,
    /// Keyed timer wake state (`Cell` so arming/cancelling never bumps `Tracked<Dictation>`).
    wake: Cell<WakeState>,
    pub(crate) seq: Seq,
    /// Seconds the fake takes to start.
    pub(crate) prepare: f64,
    /// The fake never sends its words (the storybook's "never finishes", `SEER_FAKE_STALL`).
    stall: bool,
    /// Isolated voice-reactive meter state (interior-mutable; never bumps `Tracked<Dictation>`).
    pub(crate) meter: meter::Meter,
}

impl Default for Dictation {
    fn default() -> Self {
        Dictation {
            backend: OnceCell::new(),
            presence: None,
            watching: OnceCell::new(),
            phase: Phase::Idle,
            heard: Arc::default(),
            waker: Arc::default(),
            wake: Cell::new(WakeState::Idle),
            seq: Seq::default(),
            prepare: 0.0,
            stall: fake_stall(),
            meter: meter::Meter::default(),
        }
    }
}

impl Dictation {
    fn with(backend: Backend) -> Dictation {
        let presence = matches!(backend, Backend::Fake).then_some(Presence::Running);
        Dictation { backend: OnceCell::from(backend), presence, ..Self::default() }
    }

    /// The storybook's Hex, whatever the app runs on.
    pub fn fake() -> Dictation {
        let d = Self::with(Backend::Fake);
        // Replacing `*slot = Dictation::fake()` drops any prior `Dictation` in place; seeding a
        // sentinel forces the next sync to replace or cancel `DICTATION_WAKE_KEY`.
        d.wake.set(WakeState::Armed(f64::NAN));
        d
    }

    fn rec(&self) -> Option<&Rec> {
        match &self.phase {
            Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. } => Some(rec),
            Phase::Idle | Phase::Failed { .. } | Phase::Ready { .. } => None,
        }
    }

    fn target(&self) -> Option<&DictationTarget<'static>> {
        match &self.phase {
            Phase::Ready { target, .. } => Some(target),
            _ => self.rec().map(|rec| rec.target.as_ref()),
        }
    }

    /// The microphone is open (or opening): starting or listening.
    pub fn recording(&self) -> bool {
        matches!(self.phase, Phase::Starting { .. } | Phase::Listening { .. })
    }

    /// An attempt owns an editor through capture, transcription and delivery.
    pub fn active(&self) -> bool {
        self.target().is_some()
    }

    pub fn error(&self) -> Option<&str> {
        match &self.phase {
            Phase::Failed { problem, .. } => Some(&problem.says),
            _ => None,
        }
    }

    /// True when dictation has an active recording, a visible error banner, an armed timer wake to
    /// clear, or a Hex presence update waiting to be applied.
    pub fn needs_poll(&self) -> bool {
        if self.active() || self.error().is_some() || matches!(self.wake.get(), WakeState::Armed(_)) || self.meter.has_wake() {
            return true;
        }
        self.watching.get().is_some()
            && self.backend.get().is_some_and(|b| b.presence() != self.presence)
    }

    /// The mic shows while Hex is present, a recording is active, or a failure still stands.
    pub(crate) fn shows_mic(&self, backend: &Backend) -> bool {
        self.active()
            || matches!(self.phase, Phase::Failed { .. })
            || matches!(backend, Backend::Fake)
            || self.presence.is_some_and(|p| p != Presence::Missing)
    }

    /// The fake starts slowly from now on, as a Hex loading its model would.
    pub fn slow_fake(&mut self) {
        self.prepare = FAKE_SLOW_START;
    }

    /// Configures how many seconds the fake backend takes to start (for storybook demos).
    pub fn set_fake_prepare(&mut self, secs: f64) {
        self.prepare = secs;
    }

    /// Configures whether the fake backend stalls instead of delivering final words (for storybook demos).
    pub fn set_fake_stall(&mut self, stall: bool) {
        self.stall = stall;
    }

    /// Enqueues fake `Heard` events for the current recording attempt (for storybook demos).
    pub fn push_fake_heard(&mut self, items: impl IntoIterator<Item = Heard>) {
        let attempt = self.seq.current();
        self.heard.lock().unwrap_or_else(|e| e.into_inner()).extend(items.into_iter().map(|h| (attempt, h)));
    }

    /// Cancels any active recording thread and transitions into `Failed(why)`.
    pub fn fail(&mut self, why: Problem, now: f64) {
        if let (_, Some(Effect::Cancel(cmd))) = step(self, Event::Fail { problem: why, now }) {
            let _ = cmd.send(Cmd::Cancel).ok();
        }
    }
}

/// Retire a vanished editor before dispatch, even on a silent backend. A cover or
/// focus change only delays delivery; it doesn't invalidate the owner.
fn cancel_stale(host: &mut dyn DictationHost) -> bool {
    let Some(owner) = host.dictation().target() else { return false };
    if host.dictation_target_valid(owner) {
        return false;
    }
    cancel(host);
    true
}

fn owner_covered(host: &dyn DictationHost, tx: &Tx) -> bool {
    host.dictation().target().is_some_and(|owner| host.dictation_key_target(tx).as_ref() != Some(owner))
}

fn press(host: &mut dyn DictationHost, tx: &Tx, hold: Option<HoldKey>) -> bool {
    let now = tx.clock();
    if host.dictation().active() {
        return run(host, Event::Stop { now });
    }
    let target = if hold.is_some() { host.dictation_key_target(tx) } else { host.dictation_target() };
    let Some(target) = target.map(DictationTarget::into_owned) else { return false };
    run(host, Event::Start { now, hold, target: Box::new(target) })
}

pub fn start(host: &mut dyn DictationHost, tx: &Tx) {
    cancel_stale(host);
    if host.dictation().active() {
        return;
    }
    reprobe(host);
    press(host, tx, None);
}

/// Stops the microphone; the words land at the caret when Hex has them.
pub fn stop(host: &mut dyn DictationHost) {
    if !cancel_stale(host) && host.dictation().recording() {
        let now = host.clock();
        run(host, Event::Stop { now });
    }
}

pub fn cancel(host: &mut dyn DictationHost) {
    run(host, Event::Escape);
}

/// Toggles dictation from a toolbar press (non-generic handler for the mic/stop button).
pub fn toggle(host: &mut dyn DictationHost, tx: &mut Tx) {
    cancel_stale(host);
    if !host.dictation().active() {
        if !host.focus_dictation_prompt(tx) { return; }
        reprobe(host);
    }
    if host.dictation_feedback() != FeedbackStyle::Off && !host.reduced_motion() { tx.animated(); }
    tx.follow_edge();
    let now = tx.clock();
    press(host, tx, None);
    sync_wake(host.dictation(), now, tx);
    meter::poll(host, now, tx);
}

/// Clears a failed dictation error back to idle; true when an error was present.
pub fn dismiss_error(host: &mut dyn DictationHost) -> bool {
    if !matches!(host.dictation().phase, Phase::Failed { .. }) {
        return false;
    }
    step(host.dictation_mut(), Event::DismissError).0
}

/// Hides the failed dictation notice while keeping the red mic; true when a notice was shown.
pub fn dismiss_notice(host: &mut dyn DictationHost) -> bool {
    if !matches!(host.dictation().phase, Phase::Failed { .. }) {
        return false;
    }
    step(host.dictation_mut(), Event::DismissNotice).0
}

/// Escape closes a fix popover first, then clears the error; a no-fix tooltip clears at once.
pub fn escape_error(host: &mut dyn DictationHost) -> bool {
    if matches!(
        host.dictation().phase,
        Phase::Failed { problem: Problem { fix: Some(_), .. }, notice: Notice::Shown, .. }
    ) {
        return dismiss_notice(host);
    }
    dismiss_error(host)
}

/// Runs the fix action offered by a failed dictation notice, then closes the popover.
pub fn apply_fix(host: &mut dyn DictationHost, fix: Fix, tx: &mut Tx) {
    tx.instant();
    // The fake (storybook, headless) opens nothing.
    let support = match resolve_backend(&*host) {
        Backend::Hex { support, .. } => support.clone(),
        Backend::Fake => {
            dismiss_notice(host);
            return;
        }
    };
    match fix {
        Fix::Install => {
            harness_log::open_url(tx, hex_client::DOWNLOAD);
        }
        Fix::OpenHex => {
            if let Err(why) = hex_client::launch(&support, true) {
                host.dictation_mut().fail(Problem { says: why, fix: None }, tx.clock());
                sync_wake(host.dictation(), tx.clock(), tx);
                return;
            }
            reprobe(host);
        }
        Fix::MicSettings => hex_client::open_mic_settings(),
    }
    dismiss_notice(host);
}

/// Steps the machine and carries out its worker command.
fn run(host: &mut dyn DictationHost, event: Event) -> bool {
    ensure_backend(host);
    let (took, effect) = step(host.dictation_mut(), event);
    match effect {
        Some(Effect::Start(attempt)) => {
            if host.dictation().waker.get().is_none()
                && let Some(wake) = host.dictation_waker()
            {
                drop(host.dictation().waker.set(wake));
            }
            let want_levels = host.dictation_feedback() != FeedbackStyle::Off;
            let d = host.dictation_mut();
            if let Some(Backend::Hex { support, .. }) = d.backend.get() {
                let (cmd, rx) = mpsc::channel();
                let (file, support, heard, waker) = (
                    hex_client::discovery(support),
                    support.clone(),
                    d.heard.clone(),
                    d.waker.clone(),
                );
                let levels = want_levels.then(|| Arc::clone(&d.meter.slot));
                let wakes = waker.get().is_some();
                std::thread::spawn(move || {
                    hex_client::dictate_with_levels(&file, &support, SOURCE, &rx, levels.as_ref(), &mut |h| {
                        heard.lock().unwrap_or_else(|e| e.into_inner()).push((attempt, h));
                        if let Some(wake) = waker.get() {
                            wake();
                        }
                    });
                });
                step(d, Event::ThreadStarted { attempt, cmd, wakes });
            }
        }
        Some(Effect::Stop) => {
            if let Some(cmd) = host.dictation().rec().and_then(Rec::cmd) {
                let _ = cmd.send(Cmd::Stop).ok();
            }
        }
        Some(Effect::Cancel(cmd)) => {
            let _ = cmd.send(Cmd::Cancel).ok();
        }
        None => {}
    }
    took
}

/// Send or ⏎ (`kind` for ⌘⏎ / Alt+⏎): while it listens, finishes and sends with the words, as the
/// iOS app's Send does; while the words come, waits for them. True when dictation took it.
pub fn submit(host: &mut dyn DictationHost, kind: SubmitKind, tx: &mut Tx) -> bool {
    if cancel_stale(host) {
        sync_wake(host.dictation(), tx.clock(), tx);
        return false;
    }
    // A submit routed through a cover must neither arm a hidden prompt nor fall
    // through to the ordinary send path. A send already latched stays latched.
    if owner_covered(host, tx) {
        return true;
    }
    let now = tx.clock();
    let took = if dismiss_error(host) {
        false
    } else {
        run(host, Event::Submit { now, kind })
    };
    sync_wake(host.dictation(), now, tx);
    took
}

/// Matches a key-up event against the exact primary key that started the push-to-talk hold:
/// prefers physical scancode equality when both events carry one, and falls back to Rune's
/// layout-base, Ctrl-char, and non-ASCII matching on the recorded chord key regardless of
/// which modifiers remain held.
fn matches_hold_release(hold: HoldKey, ev: &KeyEvent, tx: &Tx) -> bool {
    if let (Some(down), Some(up)) = (hold.physical, tx.physical_key()) {
        return down == up;
    }
    let mut probe = Chord::new(hold.chord);
    let m = ev.mods;
    if m.shift {
        probe = probe.with(ChordMod::Shift);
    }
    if m.alt {
        probe = probe.with(ChordMod::Alt);
    }
    if m.ctrl {
        probe = probe.with(ChordMod::Ctrl);
    }
    if m.logo {
        probe = probe.with(ChordMod::Super);
    }
    if m.cmd {
        probe = probe.with(ChordMod::Primary);
    }
    if tx.key_modifier_state().hyper() {
        probe = probe.with(ChordMod::Hyper);
    }
    probe.matches_tx(ev, tx)
}

/// ⇧⌘M (or the rebound Dictate shortcut) starts or finishes. Only the owner takes Esc.
pub fn key(host: &mut dyn DictationHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if cancel_stale(host) {
        sync_wake(host.dictation(), tx.clock(), tx);
    }
    if ev.key == Key::Escape && host.dictation().active() {
        // A covering question gets its own Escape, even if Dictate is bound to it.
        if owner_covered(host, tx) { return false; }
        let was_takeover = host.dictation_takeover();
        tx.follow_edge();
        cancel(host);
        let now = tx.clock();
        sync_wake(host.dictation(), now, tx);
        meter::poll(host, now, tx);
        if was_takeover { host.focus_dictation_prompt(tx); }
        return true;
    }
    if let Some(hold_key) = host.dictate_bind_key(ev, tx) {
        if !tx.key_repeat() && !host.dictation().active() {
            reprobe(host);
        }
        if !host.dictation().shows_mic(resolve_backend(&*host)) {
            return false;
        }
        if !tx.key_repeat() {
            if host.dictation_feedback() != FeedbackStyle::Off && !host.reduced_motion() { tx.animated(); }
            tx.follow_edge();
            let now = tx.clock();
            let took = press(host, tx, Some(hold_key));
            sync_wake(host.dictation(), now, tx);
            meter::poll(host, now, tx);
            return took;
        }
        return true;
    }
    false
}

/// A hidden window may stop ticking, and a key released outside it may never send
/// a key-up. Otherwise give a tapped mic the usual grace period on focus loss.
pub fn window_left(host: &mut dyn DictationHost, hidden: bool, tx: &mut Tx) {
    if !host.dictation().recording() { return; }
    let now = tx.clock();
    if !cancel_stale(host) {
        if hidden {
            run(host, Event::Stop { now });
        } else {
            cover(host, now, tx);
        }
    }
    sync_wake(host.dictation(), now, tx);
}

/// The exact primary key that started the hold coming up (with its modifiers still down, or after
/// them): a hold past `HOLD` was push-to-talk, so the recording finishes.
pub fn key_up(host: &mut dyn DictationHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if cancel_stale(host) {
        sync_wake(host.dictation(), tx.clock(), tx);
        return false;
    }
    let hold_key = match host.dictation().phase {
        Phase::Starting { hold: Some(hold), .. } | Phase::Listening { hold: Some(hold), .. } => hold.key,
        _ => return false,
    };
    if !matches_hold_release(hold_key, ev, tx) {
        return false;
    }
    let now = tx.clock();
    tx.follow_edge();
    run(host, Event::Release { now });
    sync_wake(host.dictation(), now, tx);
    true
}

/// Next `tx.clock()` deadline required by `d.phase` after all due events for `now` have settled.
fn next_wake(d: &Dictation, now: f64) -> Option<f64> {
    // On time for the slow-start line, the fake's next step, the hung-finish limit, or transient
    // error expiry; a Hex thread without a window waker yet is checked again soon.
    let next = match &d.phase {
        Phase::Idle | Phase::Ready { .. } | Phase::Failed { until: None, .. } => return None,
        Phase::Failed { until: Some(t), .. } => *t,
        Phase::Starting { rec, slow, .. } => {
            let mut next = if rec.wakes() { f64::INFINITY } else { now + 0.1 };
            if !*slow {
                next = next.min(rec.since + PREPARING_AFTER);
            }
            if rec.is_fake() {
                next = next.min(rec.since + d.prepare);
            }
            next.min(rec.covered_until.unwrap_or(f64::INFINITY))
        }
        Phase::Listening { rec, .. } => {
            let next = if rec.wakes() { f64::INFINITY } else { now + 0.1 };
            next.min(rec.covered_until.unwrap_or(f64::INFINITY))
        }
        Phase::Finishing { rec, stopped, .. } => {
            let mut next = if rec.wakes() { f64::INFINITY } else { now + 0.1 };
            if rec.is_fake() && !d.stall {
                next = next.min(*stopped + FAKE_TRANSCRIBE);
            }
            next.min(*stopped + FINISH_LIMIT)
        }
    };
    next.is_finite().then(|| next.max(now + 0.001))
}

fn sync_wake(d: &Dictation, now: f64, tx: &mut Tx) {
    let mut state = d.wake.get();
    let effect = step_wake(&mut state, next_wake(d, now), now);
    d.wake.set(state);
    match effect {
        WakeEffect::Keep => {}
        WakeEffect::Arm(at) => tx.wake_at_key(DICTATION_WAKE_KEY, at),
        WakeEffect::Cancel => tx.cancel_wake(DICTATION_WAKE_KEY),
    }
}

/// Each frame: looks for Hex, follows Hex's thread, and puts Hex's words at the caret.
pub fn poll(host: &mut dyn DictationHost, now: f64, tx: &mut Tx) -> bool {
    let mut presence_changed = false;
    // Last observed presence once the toolbar has joined: no filesystem I/O, written only when it
    // moved. Nothing else runs until a recording starts.
    if host.dictation().watching.get().is_some() {
        let presence = resolve_backend(&*host).presence();
        if presence != host.dictation().presence {
            host.dictation_mut().presence = presence;
            presence_changed = true;
        }
    }
    if let Phase::Failed { until: Some(t), .. } = host.dictation().phase {
        let dismissed = now + 1e-9 >= t && dismiss_error(host);
        if dismissed {
            tx.animated();
            tx.follow_edge();
        }
        sync_wake(host.dictation(), now, tx);
        meter::poll(host, now, tx);
        return presence_changed || dismissed;
    }
    let mut changed = cancel_stale(host);
    if host.dictation().recording() {
        changed |= cover(host, now, tx);
    }
    if host.dictation().rec().is_some() {
        changed |= poll_recording(host, now);
    }
    let delivered = delivery::deliver(host, tx);
    sync_wake(host.dictation(), now, tx);
    meter::poll(host, now, tx);
    if changed && !delivered {
        tx.animated();
        tx.follow_edge();
    }
    presence_changed || changed || delivered
}

/// A cover can swallow key-up even if it closes immediately. Finish a held take
/// on interruption; a tapped mic gets one deadline per continuous cover.
fn cover(host: &mut dyn DictationHost, now: f64, tx: &Tx) -> bool {
    let Some(rec) = host.dictation().rec() else { return false };
    let hidden = owner_covered(host, tx);
    let held = matches!(host.dictation().phase, Phase::Starting { hold: Some(_), .. } | Phase::Listening { hold: Some(_), .. });
    if hidden && (held || rec.covered_until.is_some_and(|end| now >= end)) {
        return run(host, Event::Stop { now });
    }
    if hidden != rec.covered_until.is_some()
        && let Phase::Starting { rec, .. } | Phase::Listening { rec, .. } = &mut host.dictation_mut().phase
    {
        rec.covered_until = hidden.then_some(now + COVER_LIMIT);
    }
    false
}

fn poll_recording(host: &mut dyn DictationHost, now: f64) -> bool {
    if host.dictation().rec().is_some_and(Rec::needs_waker) {
        if host.dictation().waker.get().is_none()
            && let Some(wake) = host.dictation_waker()
        {
            drop(host.dictation().waker.set(wake));
        }
        if host.dictation().waker.get().is_some() {
            step(host.dictation_mut(), Event::WakerReady);
        }
    }
    let (attempt, since, fake, starting, prepare, words_due, mut heard) = {
        let d = host.dictation();
        let Some(rec) = d.rec() else { return false };
        let (attempt, since, fake) = (rec.attempt, rec.since, rec.is_fake());
        let mut guard = d.heard.lock().unwrap_or_else(|e| e.into_inner());
        let heard: Vec<Heard> = guard
            .drain(..)
            .filter(|(a, _)| *a == attempt)
            .map(|(_, h)| h)
            .collect();
        drop(guard);
        let starting = matches!(d.phase, Phase::Starting { .. });
        // The fake answers on its own clock: ready after `prepare`, words `FAKE_TRANSCRIBE` after
        // the stop.
        let words_due = match &d.phase {
            Phase::Finishing { stopped, .. } if fake && !d.stall => Some(stopped + FAKE_TRANSCRIBE),
            _ => None,
        };
        (attempt, since, fake, starting, d.prepare, words_due, heard)
    };
    if fake && starting && now - since >= prepare {
        heard.push(Heard::Ready);
    }
    if words_due.is_some_and(|t| now >= t) {
        heard.push(Heard::Words(fake_words().to_owned()));
    }
    let mut changed = false;
    if machine::tick_due(host.dictation(), now, heard.is_empty()) {
        changed |= run(host, Event::Tick { now, heard_empty: heard.is_empty() });
    }
    for h in heard {
        changed |= run(host, Event::Heard { attempt, heard: h, now });
    }
    changed
}

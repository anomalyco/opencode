//! Non-generic toast pulse state machine, timer/key formatting, and stack effect helpers compiled
//! once inside `opencode-ui`.

use std::cell::Cell;
use std::sync::OnceLock;

use rune::{Anim, Curve, Easing, Icon, Key, KeyEvent, LiveRegion, Tx, WakeKey};
use rune_kit::{ToastEffect, ToastPage, ToastStackState, ToastTimer};

use super::super::{DURATION, FailureNotice, MOVE, STACK};

/// `pulseToast`'s length and peak.
const PULSE_SECS: f32 = 0.16;
const PULSE_PEAK: f32 = 1.025;
/// How long a pulse asked for in a change waits, so it rises in a later frame's commit: the
/// change that asked may land at once (a tab closed, a page opened), and its rise with it.
const PULSE_WAIT: f64 = 0.012;
/// Unique even ASCII `WakeKey` (`b"ui_toast"`, LSB `0`) for toast pulse and expiry timers.
const TOAST_WAKE_KEY: WakeKey = WakeKey::new(0x7569_5f74_6f61_7374);

/// Desktop's `pulseToast`: a toast shown again while it's in front grows 2.5% and back over
/// 160 ms on one ease-out (`element.animate([{ scale: 1 }, { scale: 1.025 }, { scale: 1 }], {
/// duration: 160, easing: "ease-out" })`), as two tweens that meet at the peak.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::toast) enum Pulse {
    #[default]
    Still,
    /// Asked for at `at`: it rises once a later frame polls.
    Pending { id: u64, at: f64 },
    /// Growing to the peak, which it reaches at `until`.
    Rising { id: u64, until: f64 },
    /// Back to its size, which it reaches at `until`.
    Falling { id: u64, until: f64 },
}

enum PulseEvent {
    Start {
        id: u64,
        now: f64,
    },
    Tick {
        now: f64,
    },
}

impl Pulse {
    /// Steps the pulse to its next phase.
    #[inline(never)]
    fn step(&mut self, event: PulseEvent) {
        let (rise, fall) = pulse_phases();
        *self = match (*self, event) {
            (_, PulseEvent::Start { id, now }) => Pulse::Rising {
                id,
                until: now + f64::from(rise),
            },
            (Pulse::Pending { id, at }, PulseEvent::Tick { now })
                if now + 1e-3 >= at + PULSE_WAIT =>
            {
                Pulse::Rising {
                    id,
                    until: now + f64::from(rise),
                }
            }
            (Pulse::Rising { id, until }, PulseEvent::Tick { now }) if now + 1e-3 >= until => {
                Pulse::Falling {
                    id,
                    until: until + f64::from(fall),
                }
            }
            (Pulse::Falling { until, .. }, PulseEvent::Tick { now }) if now + 1e-3 >= until => {
                Pulse::Still
            }
            (pulse, PulseEvent::Tick { .. }) => pulse,
        };
    }

    pub(super) fn due(&self) -> Option<f64> {
        match *self {
            Pulse::Still => None,
            Pulse::Pending { at, .. } => Some(at + PULSE_WAIT),
            Pulse::Rising { until, .. } | Pulse::Falling { until, .. } => Some(until),
        }
    }

    /// Toast `id`'s scale and how it moves there while it pulses.
    #[inline(never)]
    pub(in crate::toast) fn of(&self, id: u64) -> Option<(f32, Anim)> {
        let (rise, fall) = pulse_phases();
        match *self {
            Pulse::Rising { id: at, .. } if at == id => Some((
                PULSE_PEAK,
                Anim::new(Curve::tween(rise, pulse_easing(true))),
            )),
            Pulse::Falling { id: at, .. } if at == id => {
                Some((1.0, Anim::new(Curve::tween(fall, pulse_easing(false)))))
            }
            _ => None,
        }
    }
}

/// Seconds to the peak and back: the peak is halfway through the eased progress, which
/// `ease-out` reaches early.
fn pulse_phases() -> (f32, f32) {
    static SPLIT: OnceLock<f32> = OnceLock::new();
    let half = *SPLIT.get_or_init(|| {
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..40 {
            let mid = (lo + hi) / 2.0;
            if Easing::EASE_OUT.eval(mid) < 0.5 {
                lo = mid
            } else {
                hi = mid
            }
        }
        (lo + hi) / 2.0
    });
    (PULSE_SECS * half, PULSE_SECS * (1.0 - half))
}

/// Each phase's share of the one ease-out, as a tween from its start to its end value.
fn pulse_easing(rising: bool) -> Easing {
    static STOPS: OnceLock<[&'static [[f32; 2]]; 2]> = OnceLock::new();
    let stops = STOPS.get_or_init(|| {
        let (rise, _) = pulse_phases();
        let split = rise / PULSE_SECS;
        let phase = |from: f32, to: f32| -> &'static [[f32; 2]] {
            let points: Vec<[f32; 2]> = (0..=32)
                .map(|i| {
                    let x = i as f32 / 32.0;
                    let p = Easing::EASE_OUT.eval(from + (to - from) * x);
                    let start = Easing::EASE_OUT.eval(from);
                    let end = Easing::EASE_OUT.eval(to);
                    [x, (p - start) / (end - start)]
                })
                .collect();
            Box::leak(points.into_boxed_slice())
        };
        [phase(0.0, split), phase(split, 1.0)]
    });
    Easing::Piecewise(if rising { stops[0] } else { stops[1] })
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn start_pulse(pulse: &mut Pulse, id: u64, now: f64) {
    pulse.step(PulseEvent::Start { id, now });
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn start_pulse(pulse: &mut Pulse, id: u64, now: f64) {
    super::super::split::pulse_start(pulse, id, now);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline(never)]
pub(super) fn pulse_start_ready(pulse: &mut Pulse, id: u64, now: f64) {
    pulse.step(PulseEvent::Start { id, now });
}

pub(super) fn earliest_due(pulse: Option<f64>, timer: Option<f64>) -> Option<f64> {
    let mut earliest: Option<f64> = None;
    for due in [pulse, timer].into_iter().flatten().filter(|d| d.is_finite()) {
        earliest = Some(earliest.map_or(due, |prev| prev.min(due)));
    }
    earliest
}

#[inline]
pub(super) fn disarm_wake(armed: &Cell<Option<f64>>, tx: &mut Tx) {
    if armed.take().is_some() {
        tx.cancel_wake(TOAST_WAKE_KEY);
    }
}

#[inline(never)]
pub(super) fn sync_wake(armed: &Cell<Option<f64>>, due: Option<f64>, tx: &mut Tx) {
    let clock = tx.clock();
    if clock.is_finite()
        && let Some(at) = due.filter(|d| d.is_finite())
    {
        if armed
            .get()
            .is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits())
        {
            return;
        }
        armed.set(Some(at));
        tx.wake_at_key(TOAST_WAKE_KEY, at);
        return;
    }
    disarm_wake(armed, tx);
}

#[inline(never)]
pub(super) fn apply_toast_effects(
    effects: rune::machine::Effects<ToastEffect>,
    pulse: &mut Pulse,
    reduced_motion: bool,
    now: f64,
    closed: &mut Vec<u64>,
) {
    for effect in effects {
        match effect {
            ToastEffect::WakeAt(_) => {}
            // A toast shown again in front pulses (`pulseToast`), unless motion is reduced.
            ToastEffect::Pulse(id) if !reduced_motion => start_pulse(pulse, id, now),
            ToastEffect::Closed(id) => closed.push(id),
            ToastEffect::Pulse(_) => {}
        }
    }
}

#[inline(never)]
pub(super) fn format_entry_key(
    title: &str,
    parts: [&str; 3],
    secs: Option<f64>,
    action: Option<&str>,
    buttons: &[(&str, &str, bool)],
) -> String {
    format!(
        "{title}\u{1f}{}\u{1f}{secs:?}\u{1f}{action:?}\u{1f}{buttons:?}",
        parts.join("\u{1f}")
    )
}

#[inline(never)]
pub(super) fn format_announcement(
    title: &str,
    desc: Option<&str>,
    quote: Option<&str>,
    next: Option<&str>,
) -> String {
    let parts = [desc, quote, next].map(|p| p.unwrap_or(""));
    std::iter::once(title)
        .chain(parts)
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .fold(String::new(), |mut out, w| {
            match out.chars().next_back() {
                None => {}
                Some('.' | ':' | '!' | '?') => out.push(' '),
                Some(_) => out.push_str(". "),
            }
            out.push_str(w);
            out
        })
}

#[inline(never)]
pub(super) fn replace_key_title(key: &mut String, title: &str) {
    // The key is `{title}{rest}`: swap the title in place, keeping `rest` and its buffer.
    match key.find('\u{1f}') {
        Some(i) => key.replace_range(..i, title),
        None => title.clone_into(key),
    }
}

#[inline(never)]
pub(super) fn reset_toast_timer(timer: &mut ToastTimer, now: f64, secs: f64) {
    *timer = match *timer {
        ToastTimer::Forever => ToastTimer::Forever,
        ToastTimer::Paused { .. } => ToastTimer::Paused { left: secs },
        ToastTimer::Running { .. } => ToastTimer::Running { due: now + secs },
    };
}

pub(super) struct RetitleTiming {
    pub(super) id: u64,
    pub(super) now: f64,
    pub(super) secs: f64,
    pub(super) reduced_motion: bool,
}

#[inline(never)]
pub(super) fn apply_retitle_meta(
    key: &mut String,
    timer: &mut ToastTimer,
    pulse: &mut Pulse,
    title: &str,
    timing: RetitleTiming,
) -> String {
    replace_key_title(key, title);
    reset_toast_timer(timer, timing.now, timing.secs);
    maybe_pulse_later(pulse, timing.id, timing.now, timing.reduced_motion);
    title.to_owned()
}

#[inline(never)]
pub(super) fn maybe_pulse_later(pulse: &mut Pulse, id: u64, now: f64, reduced_motion: bool) {
    if !reduced_motion {
        *pulse = Pulse::Pending { id, at: now };
    }
}

#[inline(never)]
pub(super) fn make_toast_timer(secs: Option<f64>, held: bool, now: f64) -> ToastTimer {
    match secs {
        None => ToastTimer::Forever,
        Some(left) if held => ToastTimer::Paused { left },
        Some(left) => ToastTimer::Running { due: now + left },
    }
}

#[inline(never)]
pub(super) fn format_status_line(title: &str, desc: Option<&str>) -> String {
    match desc {
        Some(d) => [title, ": ", d].concat(),
        None => title.to_owned(),
    }
}

#[inline(never)]
pub(super) fn prepare_update_meta(
    title: &str,
    desc: Option<&str>,
    same_words: bool,
    secs: Option<f64>,
    held: bool,
    now: f64,
) -> (ToastTimer, Option<String>) {
    let timer = make_toast_timer(secs, held, now);
    let status = (!same_words).then(|| format_status_line(title, desc));
    (timer, status)
}

#[inline(never)]
pub(super) fn cut_240(t: &str) -> String {
    t.trim().chars().take(240).collect()
}

#[inline(never)]
pub(super) fn prepare_noted(title: String, desc: &str) -> (String, String, Option<String>) {
    let trimmed = desc.trim();
    let status = if trimmed.is_empty() {
        title.clone()
    } else {
        [title.as_str(), ": ", trimmed].concat()
    };
    let description = (!trimmed.is_empty()).then(|| trimmed.chars().take(240).collect());
    (status, title, description)
}

pub(super) struct PreparedFailure {
    pub(super) status: String,
    pub(super) title: String,
    pub(super) why: String,
    pub(super) quote: Option<String>,
    pub(super) next: Option<String>,
    pub(super) details: String,
}

#[inline(never)]
pub(super) fn prepare_failure(notice: FailureNotice<'_>) -> PreparedFailure {
    let (status, title, _) =
        prepare_noted(notice.what.to_owned(), notice.status_summary);
    PreparedFailure {
        status,
        title,
        why: cut_240(notice.why),
        quote: notice.quote.map(cut_240),
        next: notice.next.map(cut_240),
        details: notice.details.to_owned(),
    }
}

#[inline(never)]
pub(super) fn config_reloaded_title(e: &str) -> Option<&'static str> {
    (e == "Configuration reloaded").then(|| opencode_i18n::t!("command.config.reload.done"))
}

/// Desktop's titles for a failed write (`prompt.toast.*`, `session.delete.failed.title`…).
pub fn write_title(method: &str, path: &str) -> &'static str {
    let path = path.split('?').next().unwrap_or(path);
    let last = path.rsplit('/').next().unwrap_or("");
    let session_only = path
        .strip_prefix("/api/session/")
        .is_some_and(|rest| !rest.contains('/'));
    match (method, last) {
        ("POST", "prompt" | "agent" | "model") => {
            opencode_i18n::t!("prompt.toast.promptSendFailed.title")
        }
        ("POST", "command") => opencode_i18n::t!("prompt.toast.commandSendFailed.title"),
        ("POST", "shell") => opencode_i18n::t!("prompt.toast.shellSendFailed.title"),
        ("POST", "session") => opencode_i18n::t!("prompt.toast.sessionCreateFailed.title"),
        ("POST", "reload") => opencode_i18n::t!("command.config.reload.failed"),
        ("PATCH", _) if session_only => opencode_i18n::t!("rune.toast.renameFailed"),
        ("DELETE", _) if session_only => opencode_i18n::t!("session.delete.failed.title"),
        // Desktop's ⌃B move, and anything else, says only this.
        _ => opencode_i18n::t!("common.requestFailed"),
    }
}

/// An error's words without the OS's code: "No such file or directory".
pub fn plain(e: &str) -> String {
    let e = e.trim();
    let e = match e.rfind(" (os error ") {
        Some(i) if e.ends_with(')') => &e[..i],
        _ => e,
    };
    opencode_kit::plain_error::plain_error(e)
}

#[inline(never)]
pub(super) fn pulse_due_ready(due: Option<f64>, now: f64) -> bool {
    now.is_finite() && due.is_some_and(|d| d.is_finite() && now + 1e-3 >= d)
}

#[inline(never)]
pub(super) fn step_pulse_tick(pulse: &mut Pulse, now: f64) {
    pulse.step(PulseEvent::Tick { now });
}

#[inline(never)]
pub(super) fn should_expand_for_focus(expanded: bool, empty: bool, tx: &Tx) -> bool {
    !expanded && !empty && tx.focused().is_some_and(|k| k.starts_with("toast-"))
}

#[inline(never)]
pub(super) fn check_timer_due(due: Option<f64>, now: f64, tx: &mut Tx) -> bool {
    let Some(due) = due.filter(|d| d.is_finite()) else {
        return false;
    };
    if now.is_finite() && now + 1e-3 >= due {
        tx.animated();
        return true;
    }
    false
}

#[inline(never)]
pub(super) fn is_toast_hotkey(ev: &KeyEvent, tx: &Tx) -> bool {
    let t = |c: char| c.eq_ignore_ascii_case(&'t');
    let on_t = tx.key_base().is_some_and(t)
        || matches!(&ev.key, Key::Command(c) if t(*c))
        || matches!(&ev.key, Key::Text(x) if x.chars().eq(['t']) || x.chars().eq(['T']));
    ev.mods.alt && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.shift && !ev.mods.logo && on_t
}

#[inline(never)]
pub(super) fn finish_hotkey_focus(tx: &mut Tx) {
    tx.motion_curve(MOVE);
    tx.focus(STACK, false);
}

#[inline(never)]
pub(super) fn is_plain_escape(ev: &KeyEvent) -> bool {
    ev.key == Key::Escape && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift
}

/// Stack event variants that do not carry a host-specific custom toast payload.
pub(super) enum PlainEvent {
    ShowUploads { key: String, now: f64 },
    Dismissed { id: Option<u64>, now: f64 },
    Hotkey { now: f64 },
    Escape { now: f64 },
    Tick { now: f64 },
    Page { page: ToastPage, now: f64 },
}

/// Status toast fields free of the host's custom action payload.
pub(super) struct PlainToast {
    pub(super) title: String,
    pub(super) description: Option<String>,
    pub(super) quote: Option<String>,
    pub(super) next: Option<String>,
    pub(super) details: Option<String>,
    pub(super) icon: Option<&'static Icon>,
    pub(super) persistent: bool,
}

impl PlainToast {
    fn new(title: String, description: Option<String>, persistent: bool) -> Self {
        Self {
            title,
            description,
            quote: None,
            next: None,
            details: None,
            icon: None,
            persistent,
        }
    }
}

/// Non-generic host operations for toast stack transitions compiled once inside `opencode-ui`.
///
/// Read-only methods must inspect `ToastHost::toast` without calling `ToastHost::toast_mut` so
/// `Tracked`-backed hosts stay clean until state actually mutates.
pub(super) trait ToastOps {
    fn clock(&self) -> f64;
    fn reduced_motion(&self) -> bool;
    fn has_uploads(&self) -> bool;
    fn set_status(&mut self, status: String);
    fn announce(&mut self, words: String, region: LiveRegion);
    fn announce_urgent(&mut self);
    fn on_focus_taken(&mut self);
    fn on_dismissed(&mut self, id: u64, tx: &mut Tx);
    fn on_closed(&mut self, id: u64);
    fn pulse_due(&self) -> Option<f64>;
    fn pulse_mut(&mut self) -> &mut Pulse;
    fn armed_wake(&self) -> &Cell<Option<f64>>;
    fn stack_state(&self) -> ToastStackState;
    fn is_empty(&self) -> bool;
    fn next_due(&self) -> Option<f64>;
    fn current_id(&self) -> Option<u64>;
    fn uploads_id(&self) -> Option<u64>;
    fn has_id(&self, id: u64) -> bool;
    fn dismissible_current_id(&self) -> Option<u64>;
    fn promote_entry(
        &mut self,
        id: u64,
        title: Option<&str>,
    ) -> Option<(&mut String, &mut ToastTimer, &mut Pulse)>;
    fn step_plain(&mut self, event: PlainEvent, tx: Option<&mut Tx>);
    fn show_plain(&mut self, toast: PlainToast, secs: Option<f64>) -> u64;
}

#[inline(never)]
pub(super) fn notify_closed(s: &mut dyn ToastOps, closed: Vec<u64>) {
    for id in closed {
        s.on_closed(id);
    }
}

#[inline(never)]
pub(super) fn announce_entry(
    s: &mut dyn ToastOps,
    title: &str,
    desc: Option<&str>,
    quote: Option<&str>,
    next: Option<&str>,
) -> f64 {
    let now = s.clock();
    let words = format_announcement(title, desc, quote, next);
    s.announce(words, LiveRegion::Polite);
    now
}

#[inline(never)]
pub(super) fn retitle(s: &mut dyn ToastOps, id: u64, title: &str, secs: f64) -> bool {
    let (now, reduced) = (s.clock(), s.reduced_motion());
    let Some((key, timer, pulse)) = s.promote_entry(id, Some(title)) else {
        return false;
    };
    let owned = apply_retitle_meta(
        key,
        timer,
        pulse,
        title,
        RetitleTiming {
            id,
            now,
            secs,
            reduced_motion: reduced,
        },
    );
    s.set_status(owned.clone());
    s.announce(owned, LiveRegion::Polite);
    true
}

#[inline(never)]
pub(super) fn raise_id(s: &mut dyn ToastOps, id: u64) -> bool {
    let (now, reduced) = (s.clock(), s.reduced_motion());
    let Some((_, _, pulse)) = s.promote_entry(id, None) else {
        return false;
    };
    maybe_pulse_later(pulse, id, now, reduced);
    true
}

#[inline(never)]
pub(super) fn noted(s: &mut dyn ToastOps, title: String, desc: String) -> (String, Option<String>) {
    let (status, title, description) = prepare_noted(title, &desc);
    s.set_status(status);
    (title, description)
}

#[inline(never)]
pub(super) fn say(s: &mut dyn ToastOps, title: String, description: String) {
    let (title, description) = noted(s, title, description);
    s.show_plain(PlainToast::new(title, description, false), Some(DURATION));
}

#[inline(never)]
pub(super) fn succeed(s: &mut dyn ToastOps, title: String, description: String) {
    let (title, description) = noted(s, title, description);
    let toast = PlainToast {
        icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
        ..PlainToast::new(title, description, false)
    };
    s.show_plain(toast, Some(DURATION));
}

#[inline(never)]
pub(super) fn from_server(s: &mut dyn ToastOps, e: String) {
    if let Some(title) = config_reloaded_title(&e) {
        s.set_status(String::new());
        return succeed(s, title.to_owned(), String::new());
    }
    s.set_status(e);
}

#[inline(never)]
pub(super) fn fail_details(s: &mut dyn ToastOps, notice: FailureNotice<'_>) -> u64 {
    let prep = prepare_failure(notice);
    s.set_status(prep.status);
    let toast = PlainToast {
        quote: prep.quote,
        next: prep.next,
        details: Some(prep.details),
        ..PlainToast::new(prep.title, Some(prep.why), true)
    };
    let id = s.show_plain(toast, None);
    s.announce_urgent();
    id
}

#[inline(never)]
pub(super) fn waiting(s: &mut dyn ToastOps, title: &str) -> u64 {
    let (title, description) = noted(s, title.to_owned(), String::new());
    s.show_plain(PlainToast::new(title, description, true), None)
}

#[inline(never)]
pub(super) fn fail(s: &mut dyn ToastOps, title: String, description: String) -> u64 {
    let (title, description) = noted(s, title, description);
    let id = s.show_plain(PlainToast::new(title, description, true), None);
    // A failure interrupts what a reader is saying (`role="alert"`).
    s.announce_urgent();
    id
}

#[inline(never)]
pub(super) fn uploads_shown(s: &mut dyn ToastOps) {
    if s.uploads_id().is_some() {
        return;
    }
    let now = s.clock();
    s.step_plain(
        PlainEvent::ShowUploads {
            key: "\u{1}uploads".into(),
            now,
        },
        None,
    );
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !s.is_empty() {
        super::super::split::request_load_or_retry();
    }
}

#[inline(never)]
pub(super) fn dismiss(s: &mut dyn ToastOps) -> bool {
    let Some(id) = s.current_id() else {
        return false;
    };
    let now = s.clock();
    s.step_plain(PlainEvent::Dismissed { id: Some(id), now }, None);
    true
}

#[inline(never)]
pub(super) fn dismiss_id(s: &mut dyn ToastOps, id: u64) {
    if s.has_id(id) {
        let now = s.clock();
        s.step_plain(PlainEvent::Dismissed { id: Some(id), now }, None);
    }
}

#[inline(never)]
pub(super) fn poll(s: &mut dyn ToastOps, now: f64, tx: &mut Tx) -> bool {
    if s.is_empty() {
        if s.pulse_due().is_some() {
            *s.pulse_mut() = Pulse::Still;
        }
        disarm_wake(s.armed_wake(), tx);
        return false;
    }
    if !now.is_finite() {
        disarm_wake(s.armed_wake(), tx);
        return false;
    }
    let pulsed = if pulse_due_ready(s.pulse_due(), now) {
        step_pulse_tick(s.pulse_mut(), now);
        true
    } else {
        false
    };
    let changed = toast_timers(s, now, tx) || pulsed;
    let due = if s.is_empty() {
        None
    } else {
        earliest_due(s.pulse_due(), s.next_due())
    };
    sync_wake(s.armed_wake(), due, tx);
    changed
}

#[inline(never)]
pub(super) fn visibility(s: &mut dyn ToastOps, shown: bool, tx: &mut Tx) {
    let page = if shown {
        ToastPage::Shown
    } else {
        ToastPage::Hidden
    };
    // The host's clock moves on in polls, which a hidden window may not have run.
    let now = tx.clock();
    s.step_plain(PlainEvent::Page { page, now }, Some(tx));
}

#[inline(never)]
fn toast_timers(s: &mut dyn ToastOps, now: f64, tx: &mut Tx) -> bool {
    // Keyboard focus on a toast spreads the stack and holds its timers, as the hotkey does, so
    // a toast never closes under the control a keyboard user is about to press.
    if should_expand_for_focus(s.stack_state().expanded(), s.is_empty(), tx) {
        s.step_plain(PlainEvent::Hotkey { now }, Some(tx));
        tx.motion_curve(MOVE);
    }
    if let Some(id) = s.uploads_id().filter(|_| !s.has_uploads()) {
        tx.animated();
        s.step_plain(PlainEvent::Dismissed { id: Some(id), now }, Some(tx));
        return true;
    }
    if check_timer_due(s.next_due(), now, tx) {
        s.step_plain(PlainEvent::Tick { now }, Some(tx));
        return true;
    }
    false
}

#[inline(never)]
pub(super) fn hotkey(s: &mut dyn ToastOps, ev: &KeyEvent, tx: &mut Tx) {
    if !is_toast_hotkey(ev, tx) || s.is_empty() || s.stack_state().expanded() {
        return;
    }
    let now = s.clock();
    s.step_plain(PlainEvent::Hotkey { now }, Some(tx));
    // The list takes focus from the field typed in, as `listRef.current.focus()` does.
    s.on_focus_taken();
    finish_hotkey_focus(tx);
}

#[inline(never)]
pub(super) fn stack_key(s: &mut dyn ToastOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape && s.stack_state() == ToastStackState::Expanded {
        let now = tx.clock();
        s.step_plain(PlainEvent::Escape { now }, Some(tx));
        tx.motion_curve(MOVE);
    }
    false
}

#[inline(never)]
pub(super) fn key(s: &mut dyn ToastOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_plain_escape(ev) {
        return false;
    }
    let Some(id) = s.dismissible_current_id() else {
        return false;
    };
    tx.instant();
    let now = s.clock();
    s.step_plain(PlainEvent::Dismissed { id: Some(id), now }, Some(tx));
    // Escape is the person closing it, as its × is (`ToastOptions.onDismiss`).
    s.on_dismissed(id, tx);
    true
}

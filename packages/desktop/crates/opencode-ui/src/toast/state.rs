//! Toast stack transitions, pulse state machine, timers, visibility, keyboard shortcuts, and
//! high-level toast builders.

use std::sync::OnceLock;

use rune::{Anim, Curve, Easing, Key, KeyEvent, LiveRegion, Tx};
use rune_kit::{ToastEffect, ToastEvent, ToastPage, ToastStack, ToastStackState, ToastTimer};

use super::{DURATION, Entry, FailureNotice, MOVE, STACK, Shown, ToastAction, ToastHost};

/// `pulseToast`'s length and peak.
const PULSE_SECS: f32 = 0.16;
const PULSE_PEAK: f32 = 1.025;
/// How long a pulse asked for in a change waits, so it rises in a later frame's commit: the
/// change that asked may land at once (a tab closed, a page opened), and its rise with it.
const PULSE_WAIT: f64 = 0.012;

/// Desktop's `pulseToast`: a toast shown again while it's in front grows 2.5% and back over
/// 160 ms on one ease-out (`element.animate([{ scale: 1 }, { scale: 1.025 }, { scale: 1 }], {
/// duration: 160, easing: "ease-out" })`), as two tweens that meet at the peak.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Pulse {
    #[default]
    Still,
    /// Asked for at `at`: it rises once a later frame polls.
    Pending { id: u64, at: f64 },
    /// Growing to the peak, which it reaches at `until`.
    Rising { id: u64, until: f64 },
    /// Back to its size, which it reaches at `until`.
    Falling { id: u64, until: f64 },
}

pub(super) enum PulseEvent {
    Start {
        id: u64,
        now: f64,
    },
    /// Start in a later frame (`Pulse::Pending`).
    Later {
        id: u64,
        now: f64,
    },
    Tick {
        now: f64,
    },
}

impl Pulse {
    /// Steps the pulse; returns when to wake for its next phase.
    pub(super) fn step(&mut self, event: PulseEvent) -> Option<f64> {
        let (rise, fall) = pulse_phases();
        *self = match (*self, event) {
            (_, PulseEvent::Start { id, now }) => Pulse::Rising {
                id,
                until: now + f64::from(rise),
            },
            (_, PulseEvent::Later { id, now }) => Pulse::Pending { id, at: now },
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
        self.due()
    }

    pub(super) fn due(&self) -> Option<f64> {
        match *self {
            Pulse::Still => None,
            Pulse::Pending { at, .. } => Some(at + PULSE_WAIT),
            Pulse::Rising { until, .. } | Pulse::Falling { until, .. } => Some(until),
        }
    }

    /// Toast `id`'s scale and how it moves there while it pulses.
    pub(super) fn of(&self, id: u64) -> Option<(f32, Anim)> {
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

/// Toast ids that `event` removes from `stack` without `ToastStack::step` emitting
/// [`ToastEffect::Closed`]: explicit dismissals (`Dismissed`) and a new toast displacing a
/// buried toast with the same key (`Shown`).
fn removed_by<O>(stack: &ToastStack<O>, event: &ToastEvent<O>) -> Vec<u64> {
    match event {
        ToastEvent::Dismissed { id: Some(id), .. } => stack
            .entries()
            .iter()
            .filter(|e| e.id == *id)
            .map(|e| e.id)
            .collect(),
        ToastEvent::Dismissed { id: None, .. } => stack.entries().iter().map(|e| e.id).collect(),
        ToastEvent::Shown { key, .. } => {
            // A matching front toast updates in place (keeping its id); a buried match is
            // dropped silently when the new entry is pushed.
            if stack.front().is_some_and(|f| f.key == *key) {
                Vec::new()
            } else {
                stack
                    .entries()
                    .iter()
                    .filter(|e| e.key == *key)
                    .map(|e| e.id)
                    .collect()
            }
        }
        _ => Vec::new(),
    }
}

#[inline(never)]
fn apply_toast_effects(
    effects: rune::machine::Effects<ToastEffect>,
    pulse: &mut Pulse,
    reduced_motion: bool,
    now: f64,
    mut tx: Option<&mut Tx>,
    closed: &mut Vec<u64>,
) {
    for effect in effects {
        let wake = match effect {
            ToastEffect::WakeAt(due) => Some(due),
            // A toast shown again in front pulses (`pulseToast`), unless motion is reduced.
            ToastEffect::Pulse(id) if !reduced_motion => pulse.step(PulseEvent::Start { id, now }),
            ToastEffect::Closed(id) => {
                closed.push(id);
                None
            }
            ToastEffect::Pulse(_) => None,
        };
        // Without a `Tx`, the next poll wakes for it.
        if let (Some(due), Some(tx)) = (wake, tx.as_deref_mut()) {
            tx.wake_at(due);
        }
    }
}

/// Steps the stack, applies non-close effects, and returns every toast id that left the stack
/// (via `ToastEffect::Closed`, explicit dismissal, or buried-toast replacement) so callers can
/// finish binding front state before notifying [`ToastHost::on_closed`].
fn step_stack<S: ToastHost>(
    s: &mut S,
    event: ToastEvent<Shown<S::CustomAction>>,
    tx: Option<&mut Tx>,
) -> Vec<u64> {
    let mut closed = removed_by(&s.toast().stack, &event);
    let effects = s.toast_mut().stack.step(event);
    let (reduced, now) = (s.reduced_motion(), s.clock());
    apply_toast_effects(
        effects,
        &mut s.toast_mut().pulse,
        reduced,
        now,
        tx,
        &mut closed,
    );
    closed
}

/// Steps the stack and carries out what it asks.
pub(super) fn step<S: ToastHost>(
    s: &mut S,
    event: ToastEvent<Shown<S::CustomAction>>,
    tx: Option<&mut Tx>,
) {
    for id in step_stack(s, event, tx) {
        s.on_closed(id);
    }
}

#[inline(never)]
fn format_entry_key(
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

/// The stack key `show` gives `entry` (`showToast`'s key): its title first, then the rest.
fn entry_key<S: ToastHost>(s: &S, entry: &Entry<S::CustomAction>, secs: Option<f64>) -> String {
    let action = entry.action.as_ref().map(|a| match a {
        ToastAction::Reveal(label, _) => label.clone(),
        ToastAction::CopyDetails(_) => "details".to_owned(),
        ToastAction::Custom(c) => s.custom_action_meta(c).dedup,
    });
    let buttons: Vec<(&str, &str, bool)> = entry
        .buttons
        .iter()
        .map(|b| (b.key.unwrap_or(""), b.label.as_str(), b.secondary))
        .collect();
    let parts = [
        entry.description.as_deref(),
        entry.quote.as_deref(),
        entry.next.as_deref(),
    ]
    .map(|p| p.unwrap_or(""));
    format_entry_key(&entry.title, parts, secs, action.as_deref(), &buttons)
}

#[inline(never)]
fn format_announcement(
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

/// Shows `entry` in front, for `secs` or until dismissed; returns its stack id. A copy still in
/// front updates in place, and a buried one comes to the front (`showToast`'s key).
pub fn show<S: ToastHost>(s: &mut S, entry: Entry<S::CustomAction>, secs: Option<f64>) -> u64 {
    let key = entry_key(s, &entry, secs);
    let now = s.clock();
    let words = format_announcement(
        &entry.title,
        entry.description.as_deref(),
        entry.quote.as_deref(),
        entry.next.as_deref(),
    );
    s.announce(words, LiveRegion::Polite);
    let closed = step_stack(
        s,
        ToastEvent::Shown {
            key,
            options: Shown::Status(Box::new(entry)),
            secs,
            now,
        },
        None,
    );
    // A toast shown from a handler or a poll times out on the next poll's wake.
    let front = s.toast().stack.front().map(|f| f.id);
    if let Some(id) = front
        && let Some(e) = s.toast_mut().current_mut()
    {
        e.id = id;
    }
    for id in closed {
        s.on_closed(id);
    }
    front.unwrap_or(0)
}

#[inline(never)]
fn replace_key_title(key: &mut String, title: &str) {
    // The key is `{title}{rest}`: swap the title in place, keeping `rest` and its buffer.
    match key.find('\u{1f}') {
        Some(i) => key.replace_range(..i, title),
        None => title.clone_into(key),
    }
}

#[inline(never)]
fn reset_toast_timer(timer: &mut ToastTimer, now: f64, secs: f64) {
    *timer = match *timer {
        ToastTimer::Forever => ToastTimer::Forever,
        ToastTimer::Paused { .. } => ToastTimer::Paused { left: secs },
        ToastTimer::Running { .. } => ToastTimer::Running { due: now + secs },
    };
}

/// Toast `id`, if it still shows, says `title` now, comes to the front and starts its `secs`
/// again, pulsing as a toast shown again in front does: a count that grows while it shows ("3
/// sessions archived") changes in place instead of stacking a toast per step. Its key follows its
/// title, as `show` makes it. The pulse rises in a later frame (`Pulse::Pending`). Whether it
/// still showed.
pub fn retitle<S: ToastHost>(s: &mut S, id: u64, title: &str, secs: f64) -> bool {
    let now = s.clock();
    let entries = s.toast_mut().stack.entries_mut();
    let Some(at) = entries.iter().position(|e| e.id == id) else {
        return false;
    };
    // The front is the last entry.
    entries[at..].rotate_left(1);
    let Some(e) = entries.last_mut() else {
        return false;
    };
    if let Shown::Status(entry) = &mut e.options {
        title.clone_into(&mut entry.title);
    }
    replace_key_title(&mut e.key, title);
    reset_toast_timer(&mut e.timer, now, secs);
    s.set_status(title.to_owned());
    s.announce(title.to_owned(), LiveRegion::Polite);
    if !s.reduced_motion() {
        s.toast_mut().pulse.step(PulseEvent::Later { id, now });
    }
    true
}

#[inline(never)]
fn make_toast_timer(secs: Option<f64>, held: bool, now: f64) -> ToastTimer {
    match secs {
        None => ToastTimer::Forever,
        Some(left) if held => ToastTimer::Paused { left },
        Some(left) => ToastTimer::Running { due: now + left },
    }
}

#[inline(never)]
fn format_status_line(title: &str, desc: Option<&str>) -> String {
    match desc {
        Some(d) => format!("{title}: {d}"),
        None => title.to_owned(),
    }
}

/// Toast `id`, if it still shows, says what `entry` says now, where it stands in the stack and
/// without a pulse: a progress toast's words, loader, bar and buttons move on in place, and its
/// time turns to `secs` (`None` stays until dismissed) from now. It keeps its id and handle.
/// Whether it still showed.
pub fn update_id<S: ToastHost>(
    s: &mut S,
    id: u64,
    mut entry: Entry<S::CustomAction>,
    secs: Option<f64>,
) -> bool {
    let Some(at) = s.toast().stack.entries().iter().position(|e| e.id == id) else {
        return false;
    };
    let key = entry_key(s, &entry, secs);
    let now = s.clock();
    // The stack holds every toast's time while spread out or hidden; a new time waits with them.
    let held = s.toast().stack.stack().expanded() || s.toast().stack.page() == ToastPage::Hidden;
    let timer = make_toast_timer(secs, held, now);
    let status = match &s.toast().stack.entries()[at].options {
        Shown::Status(old) if old.title == entry.title && old.description == entry.description => {
            None
        }
        _ => Some(format_status_line(
            &entry.title,
            entry.description.as_deref(),
        )),
    };
    let e = &mut s.toast_mut().stack.entries_mut()[at];
    if let Shown::Status(old) = &e.options {
        entry.handle = old.handle;
    }
    entry.id = id;
    entry.persistent = secs.is_none();
    e.key = key;
    e.timer = timer;
    e.options = Shown::Status(Box::new(entry));
    // New words only: a bar moving on is no news for the status line.
    if let Some(status) = status {
        s.set_status(status);
    }
    true
}

/// Toast `id`, if it still shows, comes to the front and pulses, as a toast shown again in front
/// does (`pulseToast`): asking again for work it already shows. Whether it still showed.
pub fn raise_id<S: ToastHost>(s: &mut S, id: u64) -> bool {
    let now = s.clock();
    let entries = s.toast_mut().stack.entries_mut();
    let Some(at) = entries.iter().position(|e| e.id == id) else {
        return false;
    };
    // The front is the last entry.
    entries[at..].rotate_left(1);
    if !s.reduced_motion() {
        s.toast_mut().pulse.step(PulseEvent::Later { id, now });
    }
    true
}

/// Shows a message that leaves after [`DURATION`] s.
pub fn say<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    let (title, description) = noted(s, title.into(), description.into());
    show(s, Entry::new(title, description, false), Some(DURATION));
}

/// A success (`variant: "success"`): a message that leaves after [`DURATION`] s, after Desktop's
/// `circle-check`.
pub fn succeed<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    let (title, description) = noted(s, title.into(), description.into());
    let e = Entry {
        icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
        ..Entry::new(title, description, false)
    };
    show(s, e, Some(DURATION));
}

/// A line from the server's worker threads (`Incoming::Status`) that isn't a failure: an export
/// saved, the configuration reloaded, or the event stream's own line.
pub fn from_server<S: ToastHost>(s: &mut S, e: String) {
    if e == "Configuration reloaded" {
        s.set_status(String::new());
        return succeed(
            s,
            opencode_i18n::t!("command.config.reload.done"),
            String::new(),
        );
    }
    s.set_status(e);
}

#[inline(never)]
fn cut_240(t: &str) -> String {
    t.trim().chars().take(240).collect()
}

/// Shows a structured failure toast (what happened, why, optional server quote and next step, plus
/// a Copy details action) until dismissed, interrupting screen-reader speech.
pub fn fail_details<S: ToastHost>(s: &mut S, notice: FailureNotice<'_>) -> u64 {
    let (title, _) = noted(s, notice.what.to_owned(), notice.status_summary.to_owned());
    let entry = Entry {
        quote: notice.quote.map(cut_240),
        next: notice.next.map(cut_240),
        action: Some(ToastAction::CopyDetails(notice.details.to_owned())),
        ..Entry::new(title, Some(cut_240(notice.why)), true)
    };
    let id = show(s, entry, None);
    s.announce_urgent();
    id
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

/// The calm line for a server that has stayed silent: stays until [`dismiss_id`] clears it and
/// is not a failure. Returns its stack id.
pub fn waiting<S: ToastHost>(s: &mut S, title: &str) -> u64 {
    let (title, description) = noted(s, title.to_owned(), String::new());
    show(s, Entry::new(title, description, true), None)
}

/// Shows a failure toast that waits until dismissed, and records the message on the host status.
pub fn fail<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    let (title, description) = noted(s, title.into(), description.into());
    show(s, Entry::new(title, description, true), None);
    // A failure interrupts what a reader is saying (`role="alert"`).
    s.announce_urgent();
}

#[inline(never)]
fn prepare_noted(title: String, desc: String) -> (String, String, Option<String>) {
    let trimmed = desc.trim();
    let status = if trimmed.is_empty() {
        title.clone()
    } else {
        [title.as_str(), ": ", trimmed].concat()
    };
    let description = (!trimmed.is_empty()).then(|| trimmed.chars().take(240).collect());
    (status, title, description)
}

/// Records a toast's words on the host status; returns its title and its description, trimmed and
/// cut at 240 characters, or `None`.
pub fn noted<S: ToastHost>(s: &mut S, title: String, desc: String) -> (String, Option<String>) {
    let (status, title, description) = prepare_noted(title, desc);
    s.set_status(status);
    (title, description)
}

/// Shows the upload toast (when a first upload starts), in front of existing toasts.
pub fn uploads_shown<S: ToastHost>(s: &mut S) {
    if s.toast()
        .stack
        .entries()
        .iter()
        .any(|e| matches!(e.options, Shown::Uploads))
    {
        return;
    }
    let now = s.clock();
    step(
        s,
        ToastEvent::Shown {
            key: "\u{1}uploads".into(),
            options: Shown::Uploads,
            secs: None,
            now,
        },
        None,
    );
}

/// Dismisses the newest status toast, if any.
pub fn dismiss<S: ToastHost>(s: &mut S) -> bool {
    let Some(id) = s.toast().current().map(|e| e.id) else {
        return false;
    };
    let now = s.clock();
    step(s, ToastEvent::Dismissed { id: Some(id), now }, None);
    true
}

/// Dismisses toast `id` if it is still showing.
pub fn dismiss_id<S: ToastHost>(s: &mut S, id: u64) {
    if s.toast().stack.entries().iter().any(|e| e.id == id) {
        let now = s.clock();
        step(s, ToastEvent::Dismissed { id: Some(id), now }, None);
    }
}

#[inline(never)]
fn step_pulse_tick(pulse: &mut Pulse, now: f64, tx: &mut Tx) {
    if let Some(next) = pulse.step(PulseEvent::Tick { now }) {
        tx.wake_at(next);
    }
}

/// Closes toasts whose time ran out, and the upload toast once no upload is left; wakes for the
/// next timer.
pub fn poll<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let pulsed = match s.toast().pulse.due() {
        Some(due) if now + 1e-3 >= due => {
            step_pulse_tick(&mut s.toast_mut().pulse, now, tx);
            true
        }
        Some(due) => {
            tx.wake_at(due);
            false
        }
        None => false,
    };
    toast_timers(s, now, tx) || pulsed
}

/// The window went off screen or came back: toasts' timers pause while hidden, as Sonner pauses
/// them while `document.hidden`.
pub fn visibility<S: ToastHost>(s: &mut S, shown: bool, tx: &mut Tx) {
    let page = if shown {
        ToastPage::Shown
    } else {
        ToastPage::Hidden
    };
    // The host's clock moves on in polls, which a hidden window may not have run.
    let now = tx.clock();
    step(s, ToastEvent::Page { page, now }, Some(tx));
}

fn toast_timers<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    // Keyboard focus on a toast spreads the stack and holds its timers, as the hotkey does, so
    // a toast never closes under the control a keyboard user is about to press.
    if !s.toast().stack.stack().expanded()
        && !s.toast().stack.entries().is_empty()
        && tx.focused().is_some_and(|k| k.starts_with("toast-"))
    {
        step(s, ToastEvent::Hotkey { now }, Some(tx));
        tx.motion_curve(MOVE);
    }
    let uploads = s
        .toast()
        .stack
        .entries()
        .iter()
        .find(|e| matches!(e.options, Shown::Uploads))
        .map(|e| e.id);
    if let Some(id) = uploads.filter(|_| !s.has_uploads()) {
        tx.animated();
        step(s, ToastEvent::Dismissed { id: Some(id), now }, Some(tx));
        return true;
    }
    let Some(due) = s.toast().stack.next_due() else {
        return false;
    };
    if now + 1e-3 >= due {
        tx.animated();
        step(s, ToastEvent::Tick { now }, Some(tx));
        return true;
    }
    tx.wake_at(due);
    false
}

#[inline(never)]
fn is_toast_hotkey(ev: &KeyEvent, tx: &Tx) -> bool {
    let t = |c: char| c.eq_ignore_ascii_case(&'t');
    let on_t = tx.key_base().is_some_and(t)
        || matches!(&ev.key, Key::Command(c) if t(*c))
        || matches!(&ev.key, Key::Text(x) if x.chars().eq(['t']) || x.chars().eq(['T']));
    ev.mods.alt && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.shift && !ev.mods.logo && on_t
}

/// Sonner's hotkey, Alt+T wherever focus is, spreads the stack and focuses it (its document
/// `keydown`, which takes nothing from the field typed in).
pub fn hotkey<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) {
    if !is_toast_hotkey(ev, tx)
        || s.toast().stack.entries().is_empty()
        || s.toast().stack.stack().expanded()
    {
        return;
    }
    let now = s.clock();
    step(s, ToastEvent::Hotkey { now }, Some(tx));
    tx.motion_curve(MOVE);
    // The list takes focus from the field typed in, as `listRef.current.focus()` does.
    s.on_focus_taken();
    tx.focus(STACK, false);
}

/// Escape with focus in the stack puts a spread-out stack back (Sonner's `keydown`: Escape while
/// `document.activeElement` is the list or inside it), and lets whatever else hears it continue.
pub(super) fn stack_key<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape && s.toast().stack.stack() == ToastStackState::Expanded {
        let now = tx.clock();
        step(s, ToastEvent::Escape { now }, Some(tx));
        tx.motion_curve(MOVE);
    }
    false
}

#[inline(never)]
fn is_plain_escape(ev: &KeyEvent) -> bool {
    ev.key == Key::Escape && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift
}

/// Escape dismisses a persistent failure toast in front when no higher overlay owns the key.
pub fn key<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_plain_escape(ev) {
        return false;
    }
    let dismissible = s.toast().current().is_some_and(|e| {
        e.persistent
            && !e.action.as_ref().is_some_and(
                |a| matches!(a, ToastAction::Custom(c) if s.custom_action_blocks_escape(c)),
            )
    });
    if dismissible {
        tx.instant();
        let id = s.toast().current().map(|e| e.id);
        dismiss(s);
        // Escape is the person closing it, as its × is (`ToastOptions.onDismiss`).
        if let Some(id) = id {
            s.on_dismissed(id, tx);
        }
        return true;
    }
    false
}

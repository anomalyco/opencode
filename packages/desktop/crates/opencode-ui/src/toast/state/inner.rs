//! Non-generic toast pulse state machine, timer/key formatting, and stack effect helpers compiled
//! once inside `opencode-ui`.

use std::sync::OnceLock;

use rune::{Anim, Curve, Easing, Key, KeyEvent, Tx};
use rune_kit::{ToastEffect, ToastTimer};

use super::super::{FailureNotice, MOVE, STACK};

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
    #[inline(never)]
    fn step(&mut self, event: PulseEvent) -> Option<f64> {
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

#[inline(never)]
pub(super) fn apply_toast_effects(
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
        pulse.step(PulseEvent::Later { id, now });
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
        Some(d) => format!("{title}: {d}"),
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
pub(super) fn prepare_noted(title: String, desc: String) -> (String, String, Option<String>) {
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
        prepare_noted(notice.what.to_owned(), notice.status_summary.to_owned());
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
pub(super) fn pulse_due_ready(due: Option<f64>, now: f64, tx: &mut Tx) -> bool {
    match due {
        Some(due) if now + 1e-3 >= due => true,
        Some(due) => {
            tx.wake_at(due);
            false
        }
        None => false,
    }
}

#[inline(never)]
pub(super) fn step_pulse_tick(pulse: &mut Pulse, now: f64, tx: &mut Tx) {
    if let Some(next) = pulse.step(PulseEvent::Tick { now }) {
        tx.wake_at(next);
    }
}

#[inline(never)]
pub(super) fn should_expand_for_focus(expanded: bool, empty: bool, tx: &Tx) -> bool {
    !expanded && !empty && tx.focused().is_some_and(|k| k.starts_with("toast-"))
}

#[inline(never)]
pub(super) fn check_timer_due(due: Option<f64>, now: f64, tx: &mut Tx) -> bool {
    let Some(due) = due else {
        return false;
    };
    if now + 1e-3 >= due {
        tx.animated();
        return true;
    }
    tx.wake_at(due);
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

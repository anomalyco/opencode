//! Toast stack transitions, pulse state machine, timers, visibility, keyboard shortcuts, and
//! high-level toast builders.

mod inner;

use rune::{Key, KeyEvent, LiveRegion, Tx};
use rune_kit::{ToastEvent, ToastPage, ToastStack, ToastStackState};

pub(super) use self::inner::Pulse;
use self::inner::{
    RetitleTiming, apply_retitle_meta, apply_toast_effects, check_timer_due, config_reloaded_title,
    finish_hotkey_focus, format_announcement, format_entry_key, is_plain_escape, is_toast_hotkey,
    maybe_pulse_later, prepare_failure, prepare_noted, prepare_update_meta, pulse_due_ready,
    should_expand_for_focus, step_pulse_tick,
};
pub use self::inner::{plain, write_title};
use super::{DURATION, Entry, FailureNotice, MOVE, Shown, ToastAction, ToastHost};

/// Toast ids that `event` removes from `stack` without `ToastStack::step` emitting
/// [`rune_kit::ToastEffect::Closed`]: explicit dismissals (`Dismissed`) and a new toast displacing a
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

/// Steps the stack, applies non-close effects, and returns every toast id that left the stack
/// (via `ToastEffect::Closed`, explicit dismissal, or buried-toast replacement) so callers can
/// finish binding front state before notifying [`ToastHost::on_closed`].
#[inline(never)]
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
#[inline(never)]
pub(super) fn step<S: ToastHost>(
    s: &mut S,
    event: ToastEvent<Shown<S::CustomAction>>,
    tx: Option<&mut Tx>,
) {
    for id in step_stack(s, event, tx) {
        s.on_closed(id);
    }
}

/// The stack key `show` gives `entry` (`showToast`'s key): its title first, then the rest.
#[inline(never)]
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

/// Shows `entry` in front, for `secs` or until dismissed; returns its stack id. A copy still in
/// front updates in place, and a buried one comes to the front (`showToast`'s key).
#[inline(never)]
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

/// Toast `id`, if it still shows, says `title` now, comes to the front and starts its `secs`
/// again, pulsing as a toast shown again in front does: a count that grows while it shows ("3
/// sessions archived") changes in place instead of stacking a toast per step. Its key follows its
/// title, as `show` makes it. The pulse rises in a later frame (`Pulse::Pending`). Whether it
/// still showed.
#[inline(never)]
pub fn retitle<S: ToastHost>(s: &mut S, id: u64, title: &str, secs: f64) -> bool {
    let (now, reduced) = (s.clock(), s.reduced_motion());
    let owned = {
        let toast = s.toast_mut();
        let entries = toast.stack.entries_mut();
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
        apply_retitle_meta(
            &mut e.key,
            &mut e.timer,
            &mut toast.pulse,
            title,
            RetitleTiming {
                id,
                now,
                secs,
                reduced_motion: reduced,
            },
        )
    };
    s.set_status(owned.clone());
    s.announce(owned, LiveRegion::Polite);
    true
}

/// Toast `id`, if it still shows, says what `entry` says now, where it stands in the stack and
/// without a pulse: a progress toast's words, loader, bar and buttons move on in place, and its
/// time turns to `secs` (`None` stays until dismissed) from now. It keeps its id and handle.
/// Whether it still showed.
#[inline(never)]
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
    let same_words = matches!(
        &s.toast().stack.entries()[at].options,
        Shown::Status(old) if old.title == entry.title && old.description == entry.description
    );
    let (timer, status) = prepare_update_meta(
        &entry.title,
        entry.description.as_deref(),
        same_words,
        secs,
        held,
        now,
    );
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
#[inline(never)]
pub fn raise_id<S: ToastHost>(s: &mut S, id: u64) -> bool {
    let (now, reduced) = (s.clock(), s.reduced_motion());
    let toast = s.toast_mut();
    let entries = toast.stack.entries_mut();
    let Some(at) = entries.iter().position(|e| e.id == id) else {
        return false;
    };
    // The front is the last entry.
    entries[at..].rotate_left(1);
    maybe_pulse_later(&mut toast.pulse, id, now, reduced);
    true
}

#[inline(never)]
fn say_str<S: ToastHost>(s: &mut S, title: String, description: String) {
    let (title, description) = noted(s, title, description);
    show(s, Entry::new(title, description, false), Some(DURATION));
}

/// Shows a message that leaves after [`DURATION`] s.
pub fn say<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    say_str(s, title.into(), description.into());
}

#[inline(never)]
fn succeed_str<S: ToastHost>(s: &mut S, title: String, description: String) {
    let (title, description) = noted(s, title, description);
    let e = Entry {
        icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
        ..Entry::new(title, description, false)
    };
    show(s, e, Some(DURATION));
}

/// A success (`variant: "success"`): a message that leaves after [`DURATION`] s, after Desktop's
/// `circle-check`.
pub fn succeed<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    succeed_str(s, title.into(), description.into());
}

/// A line from the server's worker threads (`Incoming::Status`) that isn't a failure: an export
/// saved, the configuration reloaded, or the event stream's own line.
#[inline(never)]
pub fn from_server<S: ToastHost>(s: &mut S, e: String) {
    if let Some(title) = config_reloaded_title(&e) {
        s.set_status(String::new());
        return succeed_str(s, title.to_owned(), String::new());
    }
    s.set_status(e);
}

/// Shows a structured failure toast (what happened, why, optional server quote and next step, plus
/// a Copy details action) until dismissed, interrupting screen-reader speech.
#[inline(never)]
pub fn fail_details<S: ToastHost>(s: &mut S, notice: FailureNotice<'_>) -> u64 {
    let prep = prepare_failure(notice);
    s.set_status(prep.status);
    let entry = Entry {
        quote: prep.quote,
        next: prep.next,
        action: Some(ToastAction::CopyDetails(prep.details)),
        ..Entry::new(prep.title, Some(prep.why), true)
    };
    let id = show(s, entry, None);
    s.announce_urgent();
    id
}

/// The calm line for a server that has stayed silent: stays until [`dismiss_id`] clears it and
/// is not a failure. Returns its stack id.
#[inline(never)]
pub fn waiting<S: ToastHost>(s: &mut S, title: &str) -> u64 {
    let (title, description) = noted(s, title.to_owned(), String::new());
    show(s, Entry::new(title, description, true), None)
}

#[inline(never)]
fn fail_str<S: ToastHost>(s: &mut S, title: String, description: String) {
    let (title, description) = noted(s, title, description);
    show(s, Entry::new(title, description, true), None);
    // A failure interrupts what a reader is saying (`role="alert"`).
    s.announce_urgent();
}

/// Shows a failure toast that waits until dismissed, and records the message on the host status.
pub fn fail<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    fail_str(s, title.into(), description.into());
}

/// Records a toast's words on the host status; returns its title and its description, trimmed and
/// cut at 240 characters, or `None`.
#[inline(never)]
pub fn noted<S: ToastHost>(s: &mut S, title: String, desc: String) -> (String, Option<String>) {
    let (status, title, description) = prepare_noted(title, desc);
    s.set_status(status);
    (title, description)
}

/// Shows the upload toast (when a first upload starts), in front of existing toasts.
#[inline(never)]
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
#[inline(never)]
pub fn dismiss<S: ToastHost>(s: &mut S) -> bool {
    let Some(id) = s.toast().current().map(|e| e.id) else {
        return false;
    };
    let now = s.clock();
    step(s, ToastEvent::Dismissed { id: Some(id), now }, None);
    true
}

/// Dismisses toast `id` if it is still showing.
#[inline(never)]
pub fn dismiss_id<S: ToastHost>(s: &mut S, id: u64) {
    if s.toast().stack.entries().iter().any(|e| e.id == id) {
        let now = s.clock();
        step(s, ToastEvent::Dismissed { id: Some(id), now }, None);
    }
}

/// Closes toasts whose time ran out, and the upload toast once no upload is left; wakes for the
/// next timer.
#[inline(never)]
pub fn poll<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let pulsed = if pulse_due_ready(s.toast().pulse.due(), now, tx) {
        step_pulse_tick(&mut s.toast_mut().pulse, now, tx);
        true
    } else {
        false
    };
    toast_timers(s, now, tx) || pulsed
}

/// The window went off screen or came back: toasts' timers pause while hidden, as Sonner pauses
/// them while `document.hidden`.
#[inline(never)]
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

#[inline(never)]
fn toast_timers<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    // Keyboard focus on a toast spreads the stack and holds its timers, as the hotkey does, so
    // a toast never closes under the control a keyboard user is about to press.
    let stack = &s.toast().stack;
    if should_expand_for_focus(stack.stack().expanded(), stack.entries().is_empty(), tx) {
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
    if check_timer_due(s.toast().stack.next_due(), now, tx) {
        step(s, ToastEvent::Tick { now }, Some(tx));
        return true;
    }
    false
}

/// Sonner's hotkey, Alt+T wherever focus is, spreads the stack and focuses it (its document
/// `keydown`, which takes nothing from the field typed in).
#[inline(never)]
pub fn hotkey<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) {
    if !is_toast_hotkey(ev, tx)
        || s.toast().stack.entries().is_empty()
        || s.toast().stack.stack().expanded()
    {
        return;
    }
    let now = s.clock();
    step(s, ToastEvent::Hotkey { now }, Some(tx));
    // The list takes focus from the field typed in, as `listRef.current.focus()` does.
    s.on_focus_taken();
    finish_hotkey_focus(tx);
}

/// Escape with focus in the stack puts a spread-out stack back (Sonner's `keydown`: Escape while
/// `document.activeElement` is the list or inside it), and lets whatever else hears it continue.
#[inline(never)]
pub(super) fn stack_key<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape && s.toast().stack.stack() == ToastStackState::Expanded {
        let now = tx.clock();
        step(s, ToastEvent::Escape { now }, Some(tx));
        tx.motion_curve(MOVE);
    }
    false
}

/// Escape dismisses a persistent failure toast in front when no higher overlay owns the key.
#[inline(never)]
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

//! Toast stack transitions, pulse state machine, timers, visibility, keyboard shortcuts, and
//! high-level toast builders.

mod inner;

use std::borrow::Cow;
use std::cell::Cell;

use rune::{KeyEvent, LiveRegion, Tx};
use rune_kit::{ToastEvent, ToastPage, ToastStack, ToastStackState, ToastTimer};

pub(super) use self::inner::Pulse;
use self::inner::{
    PlainEvent, PlainToast, apply_toast_effects, format_entry_key, prepare_update_meta,
};
pub use self::inner::{plain, write_title};
use super::{Entry, FailureNotice, Shown, ToastAction, ToastHost};

impl<S: ToastHost> inner::ToastOps for S {
    fn clock(&self) -> f64 {
        ToastHost::clock(self)
    }

    fn reduced_motion(&self) -> bool {
        ToastHost::reduced_motion(self)
    }

    fn has_uploads(&self) -> bool {
        ToastHost::has_uploads(self)
    }

    fn set_status(&mut self, status: String) {
        ToastHost::set_status(self, status);
    }

    fn announce(&mut self, words: String, region: LiveRegion) {
        ToastHost::announce(self, words, region);
    }

    fn announce_urgent(&mut self) {
        ToastHost::announce_urgent(self);
    }

    fn on_focus_taken(&mut self) {
        ToastHost::on_focus_taken(self);
    }

    fn on_dismissed(&mut self, id: u64, tx: &mut Tx) {
        ToastHost::on_dismissed(self, id, tx);
    }

    fn on_closed(&mut self, id: u64) {
        ToastHost::on_closed(self, id);
    }

    fn pulse_due(&self) -> Option<f64> {
        ToastHost::toast(self).pulse.due()
    }

    fn pulse_mut(&mut self) -> &mut Pulse {
        &mut ToastHost::toast_mut(self).pulse
    }

    fn armed_wake(&self) -> &Cell<Option<f64>> {
        &ToastHost::toast(self).armed_wake
    }

    fn stack_state(&self) -> ToastStackState {
        ToastHost::toast(self).stack.stack()
    }

    fn is_empty(&self) -> bool {
        ToastHost::toast(self).stack.entries().is_empty()
    }

    fn next_due(&self) -> Option<f64> {
        ToastHost::toast(self).stack.next_due()
    }

    fn current_id(&self) -> Option<u64> {
        ToastHost::toast(self).current().map(|e| e.id)
    }

    fn uploads_id(&self) -> Option<u64> {
        ToastHost::toast(self)
            .stack
            .entries()
            .iter()
            .find(|e| matches!(e.options, Shown::Uploads))
            .map(|e| e.id)
    }

    fn has_id(&self, id: u64) -> bool {
        ToastHost::toast(self)
            .stack
            .entries()
            .iter()
            .any(|e| e.id == id)
    }

    fn dismissible_current_id(&self) -> Option<u64> {
        let e = ToastHost::toast(self).current()?;
        if !e.persistent {
            return None;
        }
        let blocked = e.action.as_ref().is_some_and(|a| {
            matches!(a, ToastAction::Custom(c) if ToastHost::custom_action_blocks_escape(self, c))
        });
        (!blocked).then_some(e.id)
    }

    fn promote_entry(
        &mut self,
        id: u64,
        title: Option<&str>,
    ) -> Option<(&mut String, &mut ToastTimer, &mut Pulse)> {
        let at = ToastHost::toast(self)
            .stack
            .entries()
            .iter()
            .position(|e| e.id == id)?;
        let toast = ToastHost::toast_mut(self);
        let entries = toast.stack.entries_mut();
        // The front is the last entry.
        entries[at..].rotate_left(1);
        let e = entries.last_mut()?;
        if let Some(title) = title
            && let Shown::Status(entry) = &mut e.options
        {
            title.clone_into(&mut entry.title);
        }
        Some((&mut e.key, &mut e.timer, &mut toast.pulse))
    }

    fn step_plain(&mut self, event: PlainEvent, tx: Option<&mut Tx>) {
        let event = match event {
            PlainEvent::ShowUploads { key, now } => ToastEvent::Shown {
                key,
                options: Shown::Uploads,
                secs: None,
                now,
            },
            PlainEvent::Dismissed { id, now } => ToastEvent::Dismissed { id, now },
            PlainEvent::Hotkey { now } => ToastEvent::Hotkey { now },
            PlainEvent::Escape { now } => ToastEvent::Escape { now },
            PlainEvent::Tick { now } => ToastEvent::Tick { now },
            PlainEvent::Page { page, now } => ToastEvent::Page { page, now },
        };
        step(self, event, tx);
    }

    fn show_plain(&mut self, toast: PlainToast, secs: Option<f64>) -> u64 {
        let entry = Entry {
            quote: toast.quote,
            next: toast.next,
            action: toast.details.map(ToastAction::CopyDetails),
            icon: toast.icon,
            ..Entry::new(toast.title, toast.description, toast.persistent)
        };
        show(self, entry, secs)
    }
}

enum RemovalEvent<'a> {
    Dismissed(Option<u64>),
    Shown(&'a str),
    Other,
}

#[inline(never)]
fn removed_by_in(
    entries: &mut dyn Iterator<Item = (u64, &str)>,
    front_key: Option<&str>,
    event: RemovalEvent<'_>,
) -> Vec<u64> {
    match event {
        RemovalEvent::Dismissed(Some(id)) => entries
            .filter(|(eid, _)| *eid == id)
            .map(|(eid, _)| eid)
            .collect(),
        RemovalEvent::Dismissed(None) => entries.map(|(eid, _)| eid).collect(),
        RemovalEvent::Shown(key) => {
            // A matching front toast updates in place (keeping its id); a buried match is
            // dropped silently when the new entry is pushed.
            if front_key.is_some_and(|f| f == key) {
                Vec::new()
            } else {
                entries
                    .filter(|(_, k)| *k == key)
                    .map(|(eid, _)| eid)
                    .collect()
            }
        }
        RemovalEvent::Other => Vec::new(),
    }
}

/// Toast ids that `event` removes from `stack` without `ToastStack::step` emitting
/// [`rune_kit::ToastEffect::Closed`]: explicit dismissals (`Dismissed`) and a new toast displacing a
/// buried toast with the same key (`Shown`).
#[inline]
fn removed_by<O>(stack: &ToastStack<O>, event: &ToastEvent<O>) -> Vec<u64> {
    let kind = match event {
        ToastEvent::Dismissed { id, .. } => RemovalEvent::Dismissed(*id),
        ToastEvent::Shown { key, .. } => RemovalEvent::Shown(key.as_str()),
        _ => RemovalEvent::Other,
    };
    let mut entries = stack.entries().iter().map(|e| (e.id, e.key.as_str()));
    removed_by_in(&mut entries, stack.front().map(|f| f.key.as_str()), kind)
}

/// Keeps queued toast timers in `ToastTimer::Paused { left }` while `status_toasts` is unloaded:
/// `ToastStack` skips `retime` and stores `Paused { left }` when `now` is non-finite, while still
/// applying admission, replacement, dismissal, and `ToastPage` visibility updates synchronously.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn defer_event_timers<O>(event: ToastEvent<O>) -> ToastEvent<O> {
    if super::split::is_ready() {
        return event;
    }
    match event {
        ToastEvent::Shown { key, options, secs, .. } => {
            ToastEvent::Shown { key, options, secs, now: f64::NAN }
        }
        ToastEvent::Dismissed { id, .. } => ToastEvent::Dismissed { id, now: f64::NAN },
        ToastEvent::PointerOver { .. } => ToastEvent::PointerOver { now: f64::NAN },
        ToastEvent::PointerLeft { .. } => ToastEvent::PointerLeft { now: f64::NAN },
        ToastEvent::Pressed { .. } => ToastEvent::Pressed { now: f64::NAN },
        ToastEvent::Released { .. } => ToastEvent::Released { now: f64::NAN },
        ToastEvent::Hotkey { .. } => ToastEvent::Hotkey { now: f64::NAN },
        ToastEvent::Escape { .. } => ToastEvent::Escape { now: f64::NAN },
        ToastEvent::Tick { .. } => ToastEvent::Tick { now: f64::NAN },
        ToastEvent::Page { page, .. } => ToastEvent::Page { page, now: f64::NAN },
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
    let (reduced, now) = (s.reduced_motion(), s.clock());
    let toast = s.toast_mut();
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let event = defer_event_timers(event);
    let effects = toast.stack.step(event);
    apply_toast_effects(effects, &mut toast.pulse, reduced, now, &mut closed);
    if toast.stack.entries().is_empty() {
        toast.pulse = Pulse::Still;
    }
    if let Some(tx) = tx {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let ready = super::split::is_ready();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let ready = true;
        let due = ready
            .then(|| inner::earliest_due(toast.pulse.due(), toast.stack.next_due()))
            .flatten();
        inner::sync_wake(&toast.armed_wake, due, tx);
    }
    closed
}

/// Steps the stack and carries out what it asks.
#[inline(never)]
pub(super) fn step<S: ToastHost>(
    s: &mut S,
    event: ToastEvent<Shown<S::CustomAction>>,
    tx: Option<&mut Tx>,
) {
    let closed = step_stack(s, event, tx);
    inner::notify_closed(s, closed);
}

#[inline(never)]
fn entry_key_in(
    title: &str,
    parts: [Option<&str>; 3],
    secs: Option<f64>,
    action: Option<Cow<'_, str>>,
    buttons: &mut dyn Iterator<Item = (Option<&str>, &str, bool)>,
) -> String {
    let buttons: Vec<(&str, &str, bool)> = buttons
        .map(|(key, label, secondary)| (key.unwrap_or(""), label, secondary))
        .collect();
    let parts = parts.map(|p| p.unwrap_or(""));
    format_entry_key(title, parts, secs, action.as_deref(), &buttons)
}

/// The stack key `show` gives `entry` (`showToast`'s key): its title first, then the rest.
#[inline]
fn entry_key<S: ToastHost>(s: &S, entry: &Entry<S::CustomAction>, secs: Option<f64>) -> String {
    let action = entry.action.as_ref().map(|a| match a {
        ToastAction::Reveal(label, _) => Cow::Borrowed(label.as_str()),
        ToastAction::CopyDetails(_) => Cow::Borrowed("details"),
        ToastAction::Custom(c) => Cow::Owned(s.custom_action_meta(c).dedup),
    });
    let parts = [
        entry.description.as_deref(),
        entry.quote.as_deref(),
        entry.next.as_deref(),
    ];
    let mut buttons = entry
        .buttons
        .iter()
        .map(|b| (b.key, b.label.as_str(), b.secondary));
    entry_key_in(&entry.title, parts, secs, action, &mut buttons)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn next_deferred_key_seq() -> u64 {
    thread_local! {
        static SEQ: Cell<u64> = const { Cell::new(0) };
    }
    let next = SEQ.get().wrapping_add(1);
    SEQ.set(next);
    next
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn has_custom_action<C>(entry: &Entry<C>) -> bool {
    matches!(entry.action, Some(ToastAction::Custom(_))) || !entry.buttons.is_empty()
}

/// Disambiguates colliding stack keys for host-actionable toasts (`ToastAction::Custom` or
/// `buttons`) while `status_toasts` is unloaded or failed to load, so `ToastStack::shown` neither
/// reuses an unseen front toast's id (which commits a prior deferred offer in `Undos::step`) nor
/// evicts an unseen buried toast (which invokes `ToastHost::on_closed`) before first render.
/// Plain, `CopyDetails`, and `Reveal` toasts that do not collide with a custom toast keep normal
/// key deduplication.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn keep_unseen_distinct<S: ToastHost>(
    s: &S,
    entry: &Entry<S::CustomAction>,
    key: String,
) -> String {
    if super::split::is_ready() {
        return key;
    }
    let entries = s.toast().stack.entries();
    let incoming_custom = has_custom_action(entry);
    let collides_custom = entries.iter().any(|e| {
        e.key == key
            && (incoming_custom
                || matches!(&e.options, Shown::Status(old) if has_custom_action(old)))
    });
    if !collides_custom {
        return key;
    }
    disambiguate_unseen_key(key, &|candidate: &str| entries.iter().any(|e| e.key.as_str() == candidate))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline(never)]
fn disambiguate_unseen_key(key: String, has_key: &dyn Fn(&str) -> bool) -> String {
    loop {
        let candidate = format!("{key}\u{1e}{}", next_deferred_key_seq());
        if !has_key(&candidate) {
            return candidate;
        }
    }
}

/// Shows `entry` in front, for `secs` or until dismissed; returns its stack id. A copy still in
/// front updates in place, and a buried one comes to the front (`showToast`'s key).
#[inline(never)]
pub fn show<S: ToastHost>(s: &mut S, entry: Entry<S::CustomAction>, secs: Option<f64>) -> u64 {
    let key = entry_key(s, &entry, secs);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let key = keep_unseen_distinct(s, &entry, key);
    let now = inner::announce_entry(
        s,
        &entry.title,
        entry.description.as_deref(),
        entry.quote.as_deref(),
        entry.next.as_deref(),
    );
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
    inner::notify_closed(s, closed);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !s.toast().stack.entries().is_empty() {
        super::split::request_load_or_retry();
    }
    front.unwrap_or(0)
}

/// Toast `id`, if it still shows, says `title` now, comes to the front and starts its `secs`
/// again, pulsing as a toast shown again in front does: a count that grows while it shows ("3
/// sessions archived") changes in place instead of stacking a toast per step. Its key follows its
/// title, as `show` makes it. The pulse rises in a later frame (`Pulse::Pending`). Whether it
/// still showed.
pub fn retitle<S: ToastHost>(s: &mut S, id: u64, title: &str, secs: f64) -> bool {
    inner::retitle(s, id, title, secs)
}

#[inline(never)]
fn prepare_update_in<'a>(
    s: &dyn inner::ToastOps,
    title: &str,
    description: Option<&str>,
    page: &dyn Fn() -> ToastPage,
    old: &dyn Fn() -> Option<(&'a str, Option<&'a str>)>,
    secs: Option<f64>,
) -> (ToastTimer, Option<String>) {
    let now = s.clock();
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let unloaded = !super::split::is_ready();
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let unloaded = false;
    // Hold each toast's full time while spread out, hidden, or awaiting the split chunk.
    let held = s.stack_state().expanded() || page() == ToastPage::Hidden || unloaded;
    let same_words = old() == Some((title, description));
    prepare_update_meta(title, description, same_words, secs, held, now)
}

#[inline(never)]
fn finish_update(s: &mut dyn inner::ToastOps, status: Option<String>) -> bool {
    // New words only: a bar moving on is no news for the status line.
    if let Some(status) = status {
        s.set_status(status);
    }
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
    let s_ref: &S = s;
    let (timer, status) = prepare_update_in(
        s_ref,
        &entry.title,
        entry.description.as_deref(),
        &|| s_ref.toast().stack.page(),
        &|| match &s_ref.toast().stack.entries()[at].options {
            Shown::Status(old) => Some((old.title.as_str(), old.description.as_deref())),
            Shown::Uploads => None,
        },
        secs,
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
    finish_update(s, status)
}

/// Toast `id`, if it still shows, comes to the front and pulses, as a toast shown again in front
/// does (`pulseToast`): asking again for work it already shows. Whether it still showed.
pub fn raise_id<S: ToastHost>(s: &mut S, id: u64) -> bool {
    inner::raise_id(s, id)
}

/// Shows a message that leaves after [`super::DURATION`] s.
pub fn say<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    inner::say(s, title.into(), description.into());
}

/// A success (`variant: "success"`): a message that leaves after [`super::DURATION`] s, after Desktop's
/// `circle-check`.
pub fn succeed<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    inner::succeed(s, title.into(), description.into());
}

/// A line from the server's worker threads (`Incoming::Status`) that isn't a failure: an export
/// saved, the configuration reloaded, or the event stream's own line.
pub fn from_server<S: ToastHost>(s: &mut S, e: String) {
    inner::from_server(s, e);
}

/// Shows a structured failure toast (what happened, why, optional server quote and next step, plus
/// a Copy details action) until dismissed, interrupting screen-reader speech.
pub fn fail_details<S: ToastHost>(s: &mut S, notice: FailureNotice<'_>) -> u64 {
    inner::fail_details(s, notice)
}

/// The calm line for a server that has stayed silent: stays until [`dismiss_id`] clears it and
/// is not a failure. Returns its stack id.
pub fn waiting<S: ToastHost>(s: &mut S, title: &str) -> u64 {
    inner::waiting(s, title)
}

/// Shows a failure toast that waits until dismissed, and records the message on the host status.
pub fn fail<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) {
    let _ = inner::fail(s, title.into(), description.into());
}

/// Like [`fail`], returning the toast's stack id so a caller can dismiss it if the request lands late.
pub fn fail_id<S: ToastHost>(s: &mut S, title: impl Into<String>, description: impl Into<String>) -> u64 {
    inner::fail(s, title.into(), description.into())
}

/// Records a toast's words on the host status; returns its title and its description, trimmed and
/// cut at 240 characters, or `None`.
pub fn noted<S: ToastHost>(s: &mut S, title: String, desc: String) -> (String, Option<String>) {
    inner::noted(s, title, desc)
}

/// Shows the upload toast (when a first upload starts), in front of existing toasts.
pub fn uploads_shown<S: ToastHost>(s: &mut S) {
    inner::uploads_shown(s);
}

/// Dismisses the newest status toast, if any.
pub fn dismiss<S: ToastHost>(s: &mut S) -> bool {
    inner::dismiss(s)
}

/// Dismisses toast `id` if it is still showing.
pub fn dismiss_id<S: ToastHost>(s: &mut S, id: u64) {
    inner::dismiss_id(s, id);
}

#[inline(never)]
fn sync_wake_in(s: &dyn inner::ToastOps, tx: &mut Tx) {
    let due = if s.is_empty() {
        None
    } else {
        inner::earliest_due(s.pulse_due(), s.next_due())
    };
    inner::sync_wake(s.armed_wake(), due, tx);
}

/// Reconciles `TOAST_WAKE_KEY` with the earliest pending pulse or expiry deadline on `s`.
#[inline]
pub(super) fn sync_wake<S: ToastHost>(s: &S, tx: &mut Tx) {
    sync_wake_in(s, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn cancel_wake_host<S: ToastHost>(s: &S, tx: &mut Tx) {
    inner::disarm_wake(&s.toast().armed_wake, tx);
}

/// Anchors queued `Paused { left }` toast timers and pending pulses at `now` once
/// `status_toasts` finishes loading, leaving timers paused if the stack is hidden or expanded.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn resume_deferred<S: ToastHost>(s: &mut S, now: f64) {
    if s.toast().stack.entries().is_empty() {
        return;
    }
    let anchor = if now.is_finite() { now } else { s.clock() };
    if !anchor.is_finite() {
        return;
    }
    let toast = s.toast_mut();
    if let Pulse::Pending { id, .. } = toast.pulse {
        toast.pulse = Pulse::Pending { id, at: anchor };
    }
    let page = toast.stack.page();
    if page == ToastPage::Shown && !toast.stack.stack().expanded() {
        let _effects = toast.stack.step(ToastEvent::Page { page, now: anchor });
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn pulse_start_ready(pulse: &mut Pulse, id: u64, now: f64) {
    inner::pulse_start_ready(pulse, id, now);
}

/// Closes toasts whose time ran out, and the upload toast once no upload is left; wakes for the
/// next timer.
pub fn poll<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        inner::poll(s, now, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    super::split::poll(s, now, tx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn poll_ready<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    inner::poll(s, now, tx)
}

/// The window went off screen or came back: toasts' timers pause while hidden, as Sonner pauses
/// them while `document.hidden`.
pub fn visibility<S: ToastHost>(s: &mut S, shown: bool, tx: &mut Tx) {
    inner::visibility(s, shown, tx);
}

/// Sonner's hotkey, Alt+T wherever focus is, spreads the stack and focuses it (its document
/// `keydown`, which takes nothing from the field typed in).
pub fn hotkey<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    inner::hotkey(s, ev, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    super::split::hotkey(s, ev, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn hotkey_ready<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) {
    inner::hotkey(s, ev, tx);
}

/// Escape with focus in the stack puts a spread-out stack back (Sonner's `keydown`: Escape while
/// `document.activeElement` is the list or inside it), and lets whatever else hears it continue.
pub(super) fn stack_key<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    inner::stack_key(s, ev, tx)
}

/// Escape dismisses a persistent failure toast in front when no higher overlay owns the key.
pub fn key<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        inner::key(s, ev, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    super::split::key(s, ev, tx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn key_ready<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    inner::key(s, ev, tx)
}

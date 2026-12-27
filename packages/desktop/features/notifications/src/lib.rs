//! System notifications, as OpenCode Desktop posts them (`shell/notifications/notification.tsx` and
//! the desktop platform's `notify`): when an agent finishes (off by default), when a permission is
//! asked (on), when the agent asks a question or an MCP server asks for input (on) and when a run
//! fails (off), for a session with an open tab (or a listed session in list-based navigation layouts), and only while the window isn't focused. A click
//! brings the app forward and opens that session. At most 40 stay in the system's list; posting
//! another takes the oldest out.
//!
//! Only a live window with a person at it posts (`NotificationsHost::persists`), through
//! `rune_notify`: Notification Center on macOS, toasts on Windows (`identify` gives the app its
//! name and icon there), `org.freedesktop.Notifications` on Linux (`identify` registers the
//! display name and the build's desktop entry), and the browser `Notification` API on `wasm32`
//! (with an optional Service Worker fallback hook for PWAs where `new Notification` throws).
//! Where `rune_notify::available()` is `false`,
//! platform calls are safe no-ops.

#![forbid(unsafe_code)]

pub mod actions;
mod events;
mod extensions;
pub mod host;
pub mod plugin;
pub mod preview;

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, Weak};

use opencode_kit::servers::ServerKey;
use rune::{Tx, Waker};

pub use actions::{Ask, Choice, Outcome, WaitState, has_ready_wait};
pub use events::{notify_event, notify_resync_request, notify_resync_session};
pub use extensions::{
    EXT_CAP, clear_all_extensions, clear_extension, extension_notifications_allowed,
    has_extension_notifications, post_extension, strip_bidi, take_extension_evicted,
};
pub use host::{NotificationReply, NotificationsHost};
pub use plugin::{PLUGIN_CAP, PluginNotice, claim_plugin_notice, clear_plugin_notifications, post_plugin_os};
pub use opencode_runtime::{NotifyKind, NotifyKind as Kind, NotifyKinds, NotifyKinds as Kinds};

/// Desktop's `MAX_ACTIVE_NOTIFICATIONS`.
pub const CAP: usize = 40;
/// Permission requests already posted, so a repeated `permission.asked` doesn't post twice.
const ASKED: usize = 500;
/// Maximum OS notification IDs remembered as already cleared so repeated `seen` / `answered`
/// calls avoid redundant synchronous OS removal RPCs while still clearing pre-restart toasts once.
const CLEARED_OS_CAP: usize = 1024;

/// One notification to post: what it says and the session a click opens.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// The same for the same request (`req-<id>`) or the same session's run (`run-<id>`), so a
    /// repeat replaces it and an answer anywhere takes it out ([`answered`]).
    pub id: String,
    pub kind: Kind,
    /// Desktop's title for what asked: usually `kind`'s, "Input requested" for an MCP server's form.
    pub title: &'static str,
    pub body: String,
    pub session: String,
    /// Original asking child session when `session` collapsed to its parent/root tab.
    pub route_session: Option<String>,
    /// What its buttons answer ([`actions`]): a permission's decisions or a question's answers.
    pub ask: Option<actions::Ask>,
    /// The window that posted it, which its buttons' answers go to.
    pub window: String,
}

/// Where notifications go: the system, or a custom sink.
pub trait Sink {
    /// Whether the window is focused right now; nothing posts while it is.
    fn focused(&self) -> bool;
    fn post(&mut self, note: &Note, server: &str);
    fn remove(&mut self, id: &str);
    /// Posts a raw OS notification (used by browser extensions' `chrome.notifications`, titled with
    /// the extension's name so it never impersonates the app).
    fn post_raw(&mut self, _id: &str, _title: &str, _body: &str, _info: &[(&str, &str)]) -> bool {
        false
    }
}

/// Notification sink initialization lifecycle.
#[derive(Default)]
enum SinkState {
    /// System notification support has not been probed yet.
    #[default]
    Uninitialized,
    /// No active notification sink right now (probe in flight, daemon absent, or unsupported).
    /// Non-terminal: re-probed whenever backend readiness changes or on subsequent notification
    /// calls so an initial async probe (such as Linux D-Bus startup) never permanently disables
    /// notifications.
    Unavailable,
    /// Connected to the system notification center or a custom sink.
    Ready(Box<dyn Sink>),
}

enum SinkEvent {
    Probe { available: bool },
}

enum SinkEffect {
    None,
    ConnectSystem,
    LostSystem,
}

fn step_sink(state: &mut SinkState, event: SinkEvent) -> SinkEffect {
    match event {
        SinkEvent::Probe { available: true } => {
            if matches!(state, SinkState::Ready(_)) {
                SinkEffect::None
            } else {
                *state = SinkState::Ready(Box::new(System));
                SinkEffect::ConnectSystem
            }
        }
        SinkEvent::Probe { available: false } => {
            let lost = matches!(state, SinkState::Ready(_));
            if !matches!(state, SinkState::Unavailable) {
                *state = SinkState::Unavailable;
            }
            if lost { SinkEffect::LostSystem } else { SinkEffect::None }
        }
    }
}

type WeakWaker = Weak<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub struct Notifier {
    state: SinkState,
    /// Last [`STATUS_EPOCH`] observed when syncing `state` with `rune_notify::available()`.
    observed_epoch: u64,
    /// Registered `(id, waker)` keeping this window's weak entry in [`WAKERS`] alive for the
    /// lifetime of the window and unregistered on [`Drop`].
    waker: Option<(u64, Waker)>,
    /// Currently armed keyed wait wake `(due, due_clock)` (`Cell` avoids dirtying `notifier_mut`).
    wait_wake_armed: std::cell::Cell<Option<(rune::time::Instant, f64)>>,
}

impl Drop for Notifier {
    fn drop(&mut self) {
        if let Some((id, _)) = self.waker.take() {
            let mut all = WAKERS.lock().unwrap_or_else(|e| e.into_inner());
            all.retain(|(entry_id, weak)| *entry_id != id && weak.strong_count() > 0);
            drop(all);
            if actions::has_queued_clicks() {
                wake_all();
            }
        }
    }
}

/// Live window wakers as weak references, pruned on [`Notifier::drop`] and during wakeups so
/// closed windows never retain strong wakers or accumulate entries.
static WAKERS: Mutex<Vec<(u64, WeakWaker)>> = Mutex::new(Vec::new());
static NEXT_WAKER_ID: AtomicU64 = AtomicU64::new(1);
/// Monotonic counter bumped whenever the platform notification backend's readiness may have
/// changed (Linux `rune_notify::on_permission_change` transitions or Windows identity adoption).
static STATUS_EPOCH: AtomicU64 = AtomicU64::new(0);

pub(crate) fn wake_all() {
    let live: Vec<Waker> = {
        let mut all = WAKERS.lock().unwrap_or_else(|e| e.into_inner());
        let mut live = Vec::with_capacity(all.len());
        all.retain(|(_, weak)| match weak.upgrade() {
            Some(w) => {
                live.push(w);
                true
            }
            None => false,
        });
        live
    };
    for wake in live {
        wake();
    }
}

fn note_status_change() {
    STATUS_EPOCH.fetch_add(1, Ordering::Release);
    wake_all();
}

/// Installs the process-wide `rune_notify::on_permission_change` observer once (which on Linux
/// also starts the background D-Bus probe and `NameOwnerChanged` watcher without blocking).
fn ensure_observer() {
    static OBSERVER: Once = Once::new();
    OBSERVER.call_once(|| {
        rune_notify::on_permission_change(|_| note_status_change());
    });
}

/// Bounded set of OS notification IDs already confirmed cleared in this process (via
/// `sink.remove` or never posted since the last clear), avoiding redundant synchronous OS
/// removal RPCs on repeated `seen` / `answered` calls while still clearing pre-restart toasts on
/// first view.
#[derive(Default)]
struct ClearedOsIds {
    set: HashSet<Arc<str>>,
    order: VecDeque<Arc<str>>,
}

impl ClearedOsIds {
    /// Marks `id` as cleared. Returns `true` when `id` was not yet in the cleared set (caller
    /// should issue one OS removal), or `false` when already cleared.
    fn mark_cleared(&mut self, id: &str) -> bool {
        if self.set.contains(id) {
            return false;
        }
        while self.set.len() >= CLEARED_OS_CAP {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.set.remove(&oldest);
        }
        let owned: Arc<str> = Arc::from(id);
        self.set.insert(Arc::clone(&owned));
        self.order.push_back(owned);
        true
    }

    /// Removes `id` from the cleared set when a new OS notification with that ID is posted or
    /// clicked so the next clear issues an OS removal.
    fn forget(&mut self, id: &str) {
        if self.set.remove(id) {
            self.order.retain(|existing| &**existing != id);
        }
    }
}

/// What every window and every server's events share, as Desktop's one `NotificationCoordinator`
/// for all its servers (`shell/notifications/coordinator.ts`, `runtime/server/runtime.tsx:55`):
/// the requests already posted, claimed as `<server>\0<request id>`, and the notifications
/// posted this run, oldest first, at most [`CAP`] in the system's list.
#[derive(Default)]
pub struct Coordinator {
    /// Posted ids, oldest first, with the server they're from.
    shown: VecDeque<(String, String)>,
    asked: VecDeque<String>,
    /// Bounded set of OS notification IDs already cleared in this process.
    cleared_os: ClearedOsIds,
    /// Browser-extension toasts, oldest first: `(os id, extension id, its notification id, the
    /// window whose engine posted it)`. Kept apart from `shown` so an extension can never push one
    /// of OpenCode's own toasts out.
    ext_shown: VecDeque<(String, String, String, String)>,
    /// Extension toasts the cap pushed out, (window, extension id, notification id), until that window's poll.
    ext_evicted: Vec<(String, String, String)>,
    /// Plugin OS notifications, oldest first: `(os_id, plugin_id, window_id)`.
    pub(crate) plugin_shown: VecDeque<(String, String, String)>,
    /// Deduplication keys claimed by `Notifications:Notify({ id = ... })` across windows/repeats.
    pub(crate) plugin_claimed: VecDeque<String>,
    /// Sequence counter for plugin notifications without an explicit `id`.
    pub(crate) plugin_seq: u64,
}

thread_local! {
    static COORDINATOR: std::cell::RefCell<Coordinator> = std::cell::RefCell::default();
}

impl Coordinator {
    /// Claims request `id` of `server` for one notification; false when some window already did.
    fn claim(&mut self, server: &str, id: &str) -> bool {
        let key = [server, "\0", id].concat();
        if self.asked.contains(&key) {
            return false;
        }
        if self.asked.len() >= ASKED {
            self.asked.pop_front();
        }
        self.asked.push_back(key);
        true
    }
}

impl Notifier {
    /// Whether this window posts to the system's notifications.
    pub fn shows(&self) -> bool {
        matches!(self.state, SinkState::Ready(_))
    }

    /// Whether this window has an armed timer waiting for an actionable click's request.
    pub fn has_waiting_action(&self) -> bool {
        self.wait_wake_armed.get().is_some()
    }

    /// A click on a notification, from any thread: it waits for its window's poll.
    fn click(click: rune_notify::Click) {
        actions::push_queued(actions::QueuedClick::new(click));
        wake_all();
    }

    fn post(&mut self, note: Note, server: &str, host_focused: bool) {
        let SinkState::Ready(sink) = &mut self.state else {
            return;
        };
        if host_focused || sink.focused() {
            return;
        }
        COORDINATOR.with_borrow_mut(|c| {
            // The same id replaces its toast in place: it isn't counted twice.
            c.shown.retain(|(id, _)| *id != note.id);
            if c.shown.len() >= CAP
                && let Some((oldest, _)) = c.shown.pop_front()
            {
                sink.remove(&oldest);
                c.cleared_os.mark_cleared(&oldest);
            }
            c.cleared_os.forget(&note.id);
            sink.post(&note, server);
            c.shown.push_back((note.id, server.to_owned()));
        });
    }

    /// Takes notification `id` out of the system's list, if this run posted it.
    fn take_out(&mut self, id: &str) {
        let mut sink = match &mut self.state {
            SinkState::Ready(sink) => Some(sink.as_mut()),
            _ => None,
        };
        COORDINATOR.with_borrow_mut(|c| {
            let shown_before = c.shown.len();
            let other_before = c.ext_shown.len() + c.plugin_shown.len();
            c.shown.retain(|(shown, _)| shown != id);
            c.ext_shown.retain(|(shown, ..)| shown != id);
            c.plugin_shown.retain(|(shown, ..)| shown != id);
            let removed_shown = c.shown.len() != shown_before;
            let removed_other = c.ext_shown.len() + c.plugin_shown.len() != other_before;
            if removed_shown || removed_other {
                if let Some(sink) = sink.as_mut() {
                    sink.remove(id);
                }
                if removed_shown {
                    c.cleared_os.mark_cleared(id);
                }
            }
        });
    }

    /// Removes notification `id` from this process's coordinator and asks the OS notification
    /// center to clear any delivered or pending copy at most once per unposted ID (clearing any
    /// pre-restart toast on first view, then skipping redundant synchronous OS RPCs until another
    /// notification with `id` is posted).
    fn remove_delivered(&mut self, id: &str) {
        let SinkState::Ready(sink) = &mut self.state else {
            return;
        };
        let needs_os_remove = COORDINATOR.with_borrow_mut(|c| {
            let before = c.shown.len() + c.ext_shown.len() + c.plugin_shown.len();
            c.shown.retain(|(shown, _)| shown != id);
            c.ext_shown.retain(|(shown, ..)| shown != id);
            c.plugin_shown.retain(|(shown, ..)| shown != id);
            let was_shown = c.shown.len() + c.ext_shown.len() + c.plugin_shown.len() != before;
            let newly_cleared = c.cleared_os.mark_cleared(id);
            was_shown || newly_cleared
        });
        if needs_os_remove {
            sink.remove(id);
        }
    }

    /// Unconditionally removes `id` from the OS notification center (used when a toast click
    /// proves a copy is still present in the OS list), then marks `id` cleared so subsequent
    /// `seen` calls on the same open remain O(1) no-ops.
    fn force_remove_delivered(&mut self, id: &str) {
        COORDINATOR.with_borrow_mut(|c| c.cleared_os.forget(id));
        self.remove_delivered(id);
    }
}

/// Connects or updates the system notification sink on a persisted window before posting or
/// clearing notifications, re-probing `Unavailable` on platforms where availability can transition
/// asynchronously (e.g. Linux D-Bus worker startup / daemon restart or Windows identity adoption).
pub(crate) fn ensure_sink(host: &mut dyn NotificationsHost) {
    sync_sink(
        host,
        !cfg!(any(target_os = "macos", target_arch = "wasm32")),
    );
}

/// Keeps the window's notification sink in sync with `rune_notify::available()` without dirtying
/// `host.notifier_mut()` on steady-state no-op polls.
fn sync_sink(host: &mut dyn NotificationsHost, recheck_unavailable: bool) {
    if !host.persists() || host.is_headless() {
        return;
    }
    ensure_observer();
    if host.notifier().waker.is_none()
        && let Some(waker) = host.waker()
    {
        let id = NEXT_WAKER_ID.fetch_add(1, Ordering::Relaxed);
        let weak = Arc::downgrade(&waker);
        {
            let mut all = WAKERS.lock().unwrap_or_else(|e| e.into_inner());
            all.retain(|(_, existing)| existing.strong_count() > 0);
            all.push((id, weak));
        }
        host.notifier_mut().waker = Some((id, waker));
    }
    // Load STATUS_EPOCH before probing available() so a readiness transition that finishes right
    // after our probe still leaves STATUS_EPOCH != observed_epoch for the next wakeup.
    let epoch = STATUS_EPOCH.load(Ordering::Acquire);
    let needs_probe = {
        let n = host.notifier();
        match n.state {
            SinkState::Uninitialized => true,
            SinkState::Ready(_) => n.observed_epoch != epoch,
            SinkState::Unavailable => n.observed_epoch != epoch || recheck_unavailable,
        }
    };
    if !needs_probe {
        return;
    }
    let available = rune_notify::available();
    let unchanged = {
        let n = host.notifier();
        n.observed_epoch == epoch
            && matches!(
                (&n.state, available),
                (SinkState::Ready(_), true) | (SinkState::Unavailable, false)
            )
    };
    if unchanged {
        return;
    }
    let effect = {
        let n = host.notifier_mut();
        n.observed_epoch = epoch;
        step_sink(&mut n.state, SinkEvent::Probe { available })
    };
    match effect {
        SinkEffect::None => {}
        SinkEffect::ConnectSystem => connect_system(),
        SinkEffect::LostSystem => extensions::on_sink_lost(host),
    }
}

/// Builds a deterministic OS notification ID for `(prefix, server, id)`.
///
/// Sidecar (and empty legacy) keys stay `"{prefix}-{id}"` so pre-restart sidecar toasts still
/// clear; non-sidecar servers include a 64-bit FNV-1a hash while keeping `req-` / `run-` prefixes.
pub(crate) fn note_os_id(prefix: &str, server: &str, id: &str) -> String {
    if server.is_empty() || server == ServerKey::SIDECAR {
        return format!("{prefix}-{id}");
    }
    let hash = server.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{prefix}-{hash:016x}-{id}")
}

fn clear_os_note(host: &mut dyn NotificationsHost, prefix: &str, server: &ServerKey, id: &str, remove: fn(&mut Notifier, &str)) {
    if id.is_empty() {
        return;
    }
    ensure_sink(host);
    if !host.notifier().shows() {
        return;
    }
    let os_id = note_os_id(prefix, server.as_str(), id);
    remove(host.notifier_mut(), &os_id);
}

/// Request `id` was answered on the active server: its notification goes, as the dock's does.
pub fn answered(host: &mut dyn NotificationsHost, id: &str) {
    let server = host.active_server_key();
    answered_on(host, &server, id);
}

/// Like [`answered`], targeting `server` explicitly.
pub fn answered_on(host: &mut dyn NotificationsHost, server: &ServerKey, id: &str) {
    actions::forget_request(host, server, id);
    clear_os_note(host, "req", server, id, Notifier::remove_delivered);
}

/// Like [`answered_on`], for an actionable toast button click that proves the request toast is
/// still present in the OS notification list (symmetric with `run-` click dismissal in [`poll`]).
pub(crate) fn answered_click_on(host: &mut dyn NotificationsHost, server: &ServerKey, id: &str) {
    clear_os_note(host, "req", server, id, Notifier::force_remove_delivered);
}

/// A session's run notification on the active server goes once the session has been looked at.
pub fn seen(host: &mut dyn NotificationsHost, session: &str) {
    let server = host.active_server_key();
    seen_on(host, &server, session);
}

/// Like [`seen`], targeting `server` explicitly.
pub fn seen_on(host: &mut dyn NotificationsHost, server: &ServerKey, session: &str) {
    clear_os_note(host, "run", server, session, Notifier::remove_delivered);
}

/// Clears a session's run notification on the active server only when this process's coordinator
/// already tracks it (used during rapid held-key tab scrubbing before the final target settles).
pub fn seen_if_shown(host: &mut dyn NotificationsHost, session: &str) {
    let server = host.active_server_key();
    seen_if_shown_on(host, &server, session);
}

/// Like [`seen_if_shown`], targeting `server` explicitly.
pub fn seen_if_shown_on(host: &mut dyn NotificationsHost, server: &ServerKey, session: &str) {
    clear_os_note(host, "run", server, session, Notifier::take_out);
}

/// The app quits: the requests of its own server and extension toasts end with it, so their notifications go.
pub fn quitting(host: &mut dyn NotificationsHost) {
    let own_base = host.own_server_base();
    let SinkState::Ready(sink) = &mut host.notifier_mut().state else {
        return;
    };
    let own = ServerKey::sidecar();
    COORDINATOR.with_borrow_mut(|c| {
        c.shown.retain(|(id, server)| {
            let ends = id.starts_with("req-") && click_server(own_base.as_deref(), server) == own;
            if ends {
                sink.remove(id);
            }
            !ends
        });
        for (id, ..) in c.ext_shown.drain(..) {
            sink.remove(&id);
        }
        for (id, ..) in c.plugin_shown.drain(..) {
            sink.remove(&id);
        }
    });
}

/// Drops queued actionable clicks (and their wait state) targeting `server`.
pub fn forget_server(host: &dyn NotificationsHost, server: &ServerKey) {
    actions::forget_server(host, server);
}

/// Answers an actionable toast click (`permission` decision or `question` reply) against `host`,
/// advancing `wait` across polls.
pub fn on_action(host: &mut dyn NotificationsHost, click: &rune_notify::Click, wait: &mut WaitState) -> actions::Outcome {
    actions::act(host, click, wait)
}

/// Opens clicked notifications' sessions and keeps the system notification sink synced with
/// backend readiness.
pub fn poll(host: &mut dyn NotificationsHost, tx: &mut Tx) -> bool {
    sync_sink(host, false);
    let mut opened = false;
    let mut earliest_due: Option<rune::time::Instant> = None;
    for mut queued in actions::take_and_wake(host) {
        let click = &queued.click;
        if click.get("kind") == Some("plugin") {
            let plugin_id = click.get("plugin_id").unwrap_or("").to_owned();
            let callback_id = click.get("callback_id").unwrap_or("").to_owned();
            let session = click.get("session").unwrap_or("").to_owned();
            let from = click.get("server").unwrap_or("").to_owned();
            let orphaned_window_cb = callback_id.starts_with("w:")
                && click.get("window") != Some(host.window_id());
            if host.is_live() && !(session.is_empty() && orphaned_window_cb) {
                host.activate_window(click.activation_token());
            }
            host.notifier_mut().take_out(&click.id);
            if !session.is_empty() {
                let own_base = host.own_server_base();
                let server = click_server(own_base.as_deref(), &from);
                host.open_session_from_notification(&server, &session, tx);
            }
            if !plugin_id.is_empty() && !callback_id.is_empty() {
                host.on_plugin_notification_clicked(&plugin_id, &callback_id, tx);
            }
            opened = true;
            continue;
        }
        if click.get("kind") == Some("extension") {
            let ext_id = click.get("ext_id").unwrap_or("").to_owned();
            let notif_id = click.get("ext_notif_id").unwrap_or("").to_owned();
            if !ext_id.is_empty() && !notif_id.is_empty() {
                if host.is_live() {
                    host.activate_window(click.activation_token());
                }
                host.notifier_mut().take_out(&click.id);
                host.on_extension_notification_clicked(&ext_id, &notif_id);
                opened = true;
            }
            continue;
        }
        // A button answers where the app is, without bringing it forward.
        match on_action(host, &queued.click, &mut queued.wait) {
            actions::Outcome::Answered => {
                opened = true;
                continue;
            }
            actions::Outcome::Wait(due) => {
                actions::push_queued(queued);
                earliest_due = Some(earliest_due.map_or(due, |prev| prev.min(due)));
                continue;
            }
            actions::Outcome::Open => {}
        }
        let session = queued.click.get("session").unwrap_or("").to_owned();
        if session.is_empty() {
            continue;
        }
        let from = queued.click.get("server").unwrap_or("").to_owned();
        let own_base = host.own_server_base();
        let server = click_server(own_base.as_deref(), &from);
        let Some(queued) = actions::reroute_open(host, &server, &session, queued) else { continue };
        if queued.click.id.starts_with("run-") {
            host.notifier_mut().force_remove_delivered(&queued.click.id);
        }
        if host.is_live() {
            host.activate_window(queued.click.activation_token());
        }
        let open_id = queued.click.get("route_session").filter(|rs| !rs.is_empty() && *rs != session && host.shows_session_on(&server, rs)).unwrap_or(session.as_str());
        host.open_session_from_notification(&server, open_id, tx);
        opened = true;
    }
    actions::sync_wait_wake(&host.notifier().wait_wake_armed, earliest_due, tx);
    opened
}

/// The server a click's notification came from: its key, or, from a build that named servers by
/// address, the app's own server's address.
pub(crate) fn click_server(own_base: Option<&str>, from: &str) -> ServerKey {
    if from.is_empty() || own_base == Some(from) {
        return ServerKey::sidecar();
    }
    ServerKey::new(from)
}

fn connect_system() {
    static CLICK_HANDLER: Once = Once::new();
    CLICK_HANDLER.call_once(|| {
        rune_notify::on_click(Notifier::click);
    });
}

#[cfg(target_arch = "wasm32")]
type WebFallback = (fn(&str, &str, &str, &[(&str, &str)]) -> bool, fn(&str));
#[cfg(target_arch = "wasm32")]
static WEB_FALLBACK: std::sync::OnceLock<WebFallback> = std::sync::OnceLock::new();

/// Registers the `wasm32` Service Worker notification fallback used when `rune_notify::post`
/// returns `false` (for example Android/iOS PWAs where `new Notification(...)` throws).
#[cfg(target_arch = "wasm32")]
pub fn set_web_fallback(post: fn(&str, &str, &str, &[(&str, &str)]) -> bool, remove: fn(&str)) {
    let _ = WEB_FALLBACK.set((post, remove));
}

struct System;

impl Sink for System {
    fn focused(&self) -> bool {
        rune_notify::app_focused()
    }

    fn post(&mut self, note: &Note, server: &str) {
        let n = actions::build_notification(note, server);
        let posted = rune_notify::post(&n);
        #[cfg(target_arch = "wasm32")]
        if !posted && let Some((fallback, _)) = WEB_FALLBACK.get() {
            let mut info = vec![("session", note.session.as_str()), ("server", server), ("window", note.window.as_str())];
            if let Some(rs) = note.route_session.as_deref().filter(|s| !s.is_empty() && *s != note.session) {
                info.push(("route_session", rs));
            }
            let _ = fallback(&note.id, note.title, &note.body, &info);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = posted;
    }

    fn remove(&mut self, id: &str) {
        rune_notify::remove(&[id]);
        #[cfg(target_arch = "wasm32")]
        if let Some((_, remove_fallback)) = WEB_FALLBACK.get() {
            remove_fallback(id);
        }
    }

    fn post_raw(&mut self, id: &str, title: &str, body: &str, info: &[(&str, &str)]) -> bool {
        let mut n = rune_notify::Notification::new(id, title).body(body);
        for &(k, v) in info {
            n = n.info(k, v);
        }
        if rune_notify::post(&n) {
            return true;
        }
        #[cfg(target_arch = "wasm32")]
        if let Some((fallback, _)) = WEB_FALLBACK.get() {
            return fallback(id, title, body, info);
        }
        false
    }
}

/// A notification's link, opened with the app (`deep_links`): its session opens as a click's
/// does. On Windows every click comes this way, also the one that starts the app after it quit.
pub fn clicked(click: &rune_notify::Click) {
    Notifier::click(click.clone());
}

/// Gives a windowed run the app's identity before its window opens, writing nothing: on Windows
/// the `AppUserModelID` its taskbar button groups under (the Start menu shortcut carries it too)
/// and its toasts carry; on Linux the display name and `desktop-entry` hint matching the
/// installed `.desktop` file and `rune::set_app_id` so the notification daemon resolves
/// the app's name and icon. On Windows, the setup registered the toasts' name and icon and the
/// app's URL scheme for the install (`win_install::register`), and [`settle_identity`] finds out
/// after the first frame whether this is that install. macOS takes all of it from the bundle.
#[cfg(not(target_arch = "wasm32"))]
pub fn identify(product: &win_install::Product, headless: bool) {
    if headless {
        return;
    }
    #[cfg(target_os = "windows")]
    match rune_notify::adopt(&rune_notify::Identity::new(product.id(), product.name())) {
        Ok(()) => note_status_change(),
        Err(e) => opencode_kernel::diag_eprintln!("notifications: {e}"),
    }
    #[cfg(target_os = "linux")]
    {
        if let Err(e) = rune_notify::register(&rune_notify::Identity::new(product.linux_id(), product.name())) {
            opencode_kernel::diag_eprintln!("notifications: {e}");
        }
        // Install the permission-change observer and start the non-blocking D-Bus backend probe
        // early so readiness settles before the first notification or poll.
        ensure_observer();
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let _ = product;
}

/// After the first frame, off the UI thread: the registered install's toasts open the app's
/// scheme, so a toast left in the notification center starts it again; another copy (a zip, a
/// build folder, a harness run) reads only, and its clicks reach it while it runs. Only the
/// registered install writes, and only its own scheme when it went missing (`repair_scheme`). Then the toast activator is served (`rune_notify::serve_activations`).
#[cfg(target_os = "windows")]
pub fn settle_identity(product: &win_install::Product, headless: bool) {
    static SETTLED: std::sync::Once = std::sync::Once::new();
    if headless {
        return;
    }
    let product = product.clone();
    SETTLED.call_once(move || settle_once(product));
}

#[cfg(target_os = "windows")]
fn settle_once(product: win_install::Product) {
    let spawned = std::thread::Builder::new().name("opencode-identity".into()).spawn(move || {
        let started = rune::time::Instant::now();
        let Some(root) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(std::path::Path::to_path_buf)) else {
            return;
        };
        let found = win_install::settle_identity(&product, &root);
        // The registered install keeps its scheme pointed at itself; another copy, the exe renamed
        // or a scratch `RUNE_DIRS_ROOT` run writes nothing (`repair_scheme` checks each).
        if let Some(done) = win_install::repair_scheme(&product, &root) {
            opencode_kernel::diag_eprintln!("notifications: {done}");
        }
        if found == win_install::Identity::Installed {
            match rune_notify::adopt(&rune_notify::Identity::new(product.id(), product.name()).activation(product.scheme())) {
                Ok(()) => note_status_change(),
                Err(e) => opencode_kernel::diag_eprintln!("notifications: {e}"),
            }
        }
        // A toast's button reaches this process straight away where the install registered the
        // activator; elsewhere the registration is inert and buttons act through the toast's event.
        if let Err(e) = rune_notify::serve_activations(&product.toast_activator()) {
            opencode_kernel::diag_eprintln!("notifications: toast activator: {e}");
        }
        opencode_kernel::diag_eprintln!("notifications: {} ({found:?}), settled in {} µs off the UI thread", product.id(), started.elapsed().as_micros());
    });
    if let Err(e) = spawned {
        opencode_kernel::diag_eprintln!("notifications: {e}");
    }
}

#[cfg(not(any(target_os = "windows", target_arch = "wasm32")))]
pub fn settle_identity(product: &win_install::Product, headless: bool) {
    let _ = (product, headless);
}

/// A launch COM made for a toast's button after the app quit (`LocalServer32 ... --toast-activated`,
/// which the install registers with the activator; COM adds `-Embedding`): it takes the
/// activation (a few ms after the class is up) and starts as the app does, its first window
/// answering the click. The app's own server ended with it, so its requests did too; a request
/// the window no longer finds opens its session instead.
#[cfg(target_os = "windows")]
pub fn take_activation(args: &[String], product: &win_install::Product) {
    if !args.iter().any(|a| a == "--toast-activated" || a.eq_ignore_ascii_case("-Embedding")) {
        return;
    }
    if let Some(click) = rune_notify::wait_activation(&product.toast_activator(), std::time::Duration::from_secs(5)) {
        Notifier::click(click);
    }
}

#[cfg(not(any(target_os = "windows", target_arch = "wasm32")))]
pub fn take_activation(args: &[String], product: &win_install::Product) {
    let _ = (args, product);
}

//! "Session location unavailable": the card that stands in for the composer while the open
//! session's folder is gone, as a removed worktree leaves it
//! (`packages/app/src/session/composer/location-missing.tsx`, `region.tsx`). The person picks
//! where the session goes on: another worktree of its project (or a new one), or any directory.
//! Nothing is written into a folder they didn't choose.
//!
//! Three parts: whether the folder is gone ([`sync`], the server's answer, asked off this thread),
//! the card's own steps ([`card`]), and what it draws ([`view`]). A question or a permission
//! stands in front of it, as it does of the composer (`session-composer-region.tsx`).
//!
//! Beyond Desktop, where a subagent's page has no composer and so never shows the card: this
//! app's subagent pages take replies, so theirs gives way to the card too.

mod card;
pub(crate) mod split;
mod sync;
mod view;

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use opencode_ui::palette::Pal;
use rune::{El, Tracked, Tx, WakeKey};
use rune::machine::{Attempt, Effects, Seq};

#[cfg(not(target_arch = "wasm32"))]
use split::location::mount;
use split::location::{choose_directory, choose_worktree, current, move_to, retry, retry_state};
use crate::jobs::Apply;
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

/// Renders `SessionLocationMissing`, routing across `#[rune::split("composer_guards")]` on split web.
pub(crate) fn panel(s: &App, p: &Pal) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (split::eager_module().location_panel)(s, p)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::lazy::ready_tracked(s) {
        (m.location_panel)(s, p)
    } else {
        split::lazy::render_location_panel(s, p)
    }
}

pub(crate) static LOCATION_MISSING: Slot<LocationMissing> = Slot::new();

/// Running moves kept after their card leaves the screen, oldest first.
const RUNNING_MAX: usize = 32;

/// The buttons' keys: Choose worktree, Choose directory, Move to the project's own checkout,
/// and (on a draft) Choose project and Try again.
const WORKTREE: &str = "session-location-worktree";
const CHOOSE: &str = "session-location-choose";
const ROOT: &str = "session-location-root";
const PROJECT: &str = "draft-location-project";
const RETRY: &str = "session-location-retry";

fn same_server_str(a: &str, b: &ServerKey) -> bool {
    a == b.as_str() || (cfg!(target_arch = "wasm32") && same_peer_key(&ServerKey::new(a), b))
}

fn same_location(loc: &sync::Location, kind: sync::Kind, id: &str, server: &ServerKey, directory: &str) -> bool {
    loc.matches(kind, id, server.as_str(), directory)
        || (cfg!(target_arch = "wasm32") && loc.kind == kind && loc.id == id && loc.directory == directory && same_server_str(&loc.server, server))
}

/// What the card is for (`region.tsx`'s `missing`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Subject {
    pub kind: sync::Kind,
    pub server: ServerKey,
    pub id: String,
    pub directory: String,
    /// The session's or draft's project, once this window knows it.
    pub project: Option<String>,
}

impl Subject {
    fn same_target(&self, kind: sync::Kind, server: &ServerKey, id: &str) -> bool {
        self.kind == kind && self.id == id && same_peer_key(&self.server, server)
    }
    fn matches(&self, kind: sync::Kind, server: &ServerKey, id: &str, directory: &str) -> bool {
        self.same_target(kind, server, id) && self.directory == directory
    }
}

/// Collision-free stamp covering every input read by [`poll`] while [`sync::State::Synced`],
/// `card` is `None`, and `running` is empty (`gone`, `project_at`, and `dialog_open` are unused).
#[derive(Clone, Copy, PartialEq, Eq)]
struct LocationPollStamp {
    /// `(route, checkout, tabs, queue.starts, server_links, LOCATION_MISSING)` versions.
    versions: (u64, u64, u64, u64, u64, u64),
    source: (u64, u64),
    sessions_lineage: (u64, u64),
    draft_servers: (u64, u64),
}

impl LocationPollStamp {
    fn capture(s: &App) -> Self {
        let draft_servers = if matches!(Tracked::untracked(&s.route), Route::Draft(_)) {
            (crate::servers::runtime::version(), crate::servers::health::version())
        } else { (0, 0) };
        Self {
            versions: (
                Tracked::version(&s.route), s.checkout.version(), Tracked::version(&s.tabs),
                Tracked::version(&s.queue.starts), Tracked::version(&s.services.server_links),
                s.kernel.slots.version(&LOCATION_MISSING),
            ),
            source: (Tracked::id(&s.source), Tracked::version(&s.source)),
            sessions_lineage: crate::session_cost::sessions_lineage_version(s),
            draft_servers,
        }
    }
}

/// Per-instance even `WakeKey` allocator (`0x0700_0300_...`, step `+2`) for sync/move timeouts.
static NEXT_LOCATION_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0700_0300_0000_0000);

pub struct LocationMissing {
    /// The open session's folder and where asking about it stands; none off a session's page.
    sync: Option<sync::Check>,
    /// Window-wide fencing sequence so unmounting or switching sessions never reuses an `Attempt`.
    issued: Seq,
    /// The card's steps while it shows, and what it shows for.
    card: Option<(Subject, card::Card)>,
    /// Running moves whose card left the screen before finishing, oldest first (`<= RUNNING_MAX`).
    running: Vec<(Subject, card::Card)>,
    /// Cached [`LocationPollStamp`] while settled (`Synced`, no card, no running moves).
    poll_stamp: Cell<Option<LocationPollStamp>>,
    wake_key: WakeKey,
    wake_armed: Cell<bool>,
}

impl Default for LocationMissing {
    fn default() -> Self {
        Self {
            sync: None,
            issued: Seq::default(),
            card: None,
            running: Vec::new(),
            poll_stamp: Cell::new(None),
            wake_key: WakeKey::new(NEXT_LOCATION_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
            wake_armed: Cell::new(false),
        }
    }
}

fn card_due(card: &card::Card) -> Option<f64> {
    match card.state {
        card::State::Creating { due, .. }
        | card::State::Moving { due, .. }
        | card::State::Moved { due, .. } => due.is_finite().then_some(due),
        card::State::Idle { .. } | card::State::Picking { .. } => None,
    }
}

impl LocationMissing {
    fn steady_synced(&self, s: &App) -> bool {
        let Some(check) = self.sync.as_ref() else { return false };
        if check.state != sync::State::Synced || self.card.is_some() || !self.running.is_empty() { return false; }
        #[cfg(target_arch = "wasm32")] // Alias maps can shift off-key; stamp only exact-key sessions.
        if check.location.server != s.checkout.active_untracked().as_str()
            || !matches!(Tracked::untracked(&s.route), Route::Session { server, .. } if server == s.checkout.active_untracked())
        { return false; }
        let _ = s;
        true
    }

    fn earliest_due(&self) -> Option<f64> {
        let sync_due = self.sync.as_ref().and_then(|c| match c.state {
            sync::State::Syncing { deadline, .. } | sync::State::WaitingRetry { due: deadline, .. } => {
                deadline.is_finite().then_some(deadline)
            }
            sync::State::Offline { .. } | sync::State::Synced | sync::State::Missing | sync::State::Failed => None,
        });
        let mounted_due = self.card.as_ref().and_then(|(_, c)| card_due(c));
        self.running.iter().filter_map(|(_, c)| card_due(c)).chain(sync_due).chain(mounted_due).reduce(f64::min)
    }

    fn sync_wake(&self, extra: Option<f64>, tx: &mut Tx) {
        let due = [self.earliest_due(), extra.filter(|d| d.is_finite())].into_iter().flatten().reduce(f64::min);
        match due {
            Some(at) => {
                self.wake_armed.set(true);
                tx.wake_at_key(self.wake_key, at);
            }
            None if self.wake_armed.get() => {
                self.wake_armed.set(false);
                tx.cancel_wake(self.wake_key);
            }
            None => {}
        }
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn is_active(&self) -> bool {
        self.card.is_some()
            || !self.running.is_empty()
            || self.sync.as_ref().is_some_and(sync::Check::missing)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn location_matches_active_page(s: &App, loc: &sync::Location) -> bool {
    let _paused = rune::tracked::Paused::new();
    !off_page_server(s)
        && folder(s).is_some_and(|(k, id, srv, d)| same_location(loc, k, id, srv, d))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_missing_ignoring_dock(s: &App) -> bool {
    let Some((kind, id, server, directory)) = folder(s) else { return false };
    s.kernel
        .slots
        .get(&LOCATION_MISSING)
        .sync
        .as_ref()
        .is_some_and(|check| same_location(&check.location, kind, id, server, directory) && check.missing())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn has_card_or_running(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&LOCATION_MISSING)
        .is_some_and(|st| st.card.is_some() || !st.running.is_empty())
}

fn dispatch_recover(s: &mut App, location: &sync::Location) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (split::eager_module().location_recover)(s, location);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.location_recover)(s, location);
    } else {
        split::lazy::enqueue_location_recover(s, location.clone());
    }
}

/// The open session or draft and its folder: a session's info (or what its tab saved while its
/// server hasn't listed it on launch), or a draft tab's folder (skipping projectless scratch dirs
/// and drafts already covered by a server-unavailable screen). None for a session still starting:
/// its worktree may not be made yet.
fn folder(s: &App) -> Option<(sync::Kind, &str, &ServerKey, &str)> {
    match &*s.route {
        Route::Session { id, server } => {
            if s.queue.starts.has_for(server, id) { return None; }
            let directory = match s.session_untracked(id) {
                Some(info) if same_peer_key(server, s.checkout.active_untracked()) => info.directory.as_str(),
                _ => s.tabs.iter().find(|t| t.id == *id && t.kind == crate::tabs::TabKind::Session && same_peer_key(&t.server, server)).map(|t| t.directory.as_str())?,
            };
            (!directory.is_empty()).then_some((sync::Kind::Session, id.as_str(), server, directory))
        }
        Route::Draft(id) => {
            let tab = s.tabs.iter().find(|t| t.is_draft() && t.id == *id)?;
            if crate::view::server_unavailable::cover(&tab.server).is_some() { return None; }
            let directory = tab.directory.as_str();
            (!directory.is_empty() && !opencode_kit::path::is_scratch(directory))
                .then_some((sync::Kind::Draft, id.as_str(), &tab.server, directory))
        }
        Route::Home | Route::Automations => None,
    }
}

/// The session or draft whose folder the server says is gone, with that folder: the open one,
/// unless a question or permission stands in the composer's place.
fn gone(s: &App) -> Option<(sync::Kind, &str, &ServerKey, &str)> {
    let (kind, id, server, directory) = folder(s)?;
    let check = s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref()?;
    (same_location(&check.location, kind, id, server, directory) && check.missing() && !s.dock_shown()).then_some((kind, id, server, directory))
}

/// Whether the card stands in the composer's place (`region.tsx`: `missing()`).
pub(crate) fn replaces_composer(s: &App) -> bool { gone(s).is_some() }

fn subject_ref(s: &App) -> Option<(sync::Kind, &str, &ServerKey, &str, Option<&str>)> {
    let (kind, id, server, directory) = gone(s)?;
    let project = match kind {
        sync::Kind::Session => s.session_untracked(id).map(|i| i.project.as_str()).filter(|p| !p.is_empty()).or_else(|| s.project_at(directory).map(|p| p.id.as_str())),
        sync::Kind::Draft => s.project_at(directory).map(|p| p.id.as_str()),
    };
    Some((kind, id, server, directory, project))
}

fn subject(s: &App) -> Option<Subject> {
    let (kind, id, server, directory, project) = subject_ref(s)?;
    Some(Subject { kind, server: server.clone(), id: id.to_owned(), directory: directory.to_owned(), project: project.map(str::to_owned) })
}

/// Whether the server's event stream is up (`connection.status() === "connected"`).
fn connected(s: &App, server: &str) -> bool {
    use opencode_kit::servers::link::Link;
    s.live() && matches!(crate::reconnect::link_of(s, server), Link::Online | Link::Suspect { .. })
}

/// The page's folder or the stream changed (`location.tsx`'s effect on `ref()` and `connected()`).
fn retarget(s: &mut App, connected: Option<bool>) -> Effects<sync::Effect> {
    let now = *s.clock;
    let st = s.kernel.slots.get(&LOCATION_MISSING);
    let Some((kind, id, server, directory)) = folder(s) else {
        if st.sync.is_some() {
            s.kernel.slots.get_mut(&LOCATION_MISSING).sync = None;
        }
        return Effects::none();
    };
    let connected = connected.unwrap_or_else(|| self::connected(s, server.as_str()));
    let current = st.sync.as_ref().filter(|check| same_location(&check.location, kind, id, server, directory));
    if current.is_some_and(|check| check.connected() == connected) { return Effects::none(); }
    let new = current.is_none().then(|| sync::Location {
        kind,
        id: id.to_owned(),
        server: server.as_str().to_owned(),
        directory: directory.to_owned(),
    });
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    if let Some(location) = new {
        st.sync = Some(sync::Check::new(location));
    }
    let Some(check) = st.sync.as_mut() else { return Effects::none() };
    sync::step(check, &mut st.issued, sync::Event::Connection { connected, now })
}

/// Desktop's location provider uses the page's server (`packages/app/src/workspaces/location.tsx`).
/// Here `s.job` uses the current checkout, which can differ during navigation or a background
/// server's turn. Wait for the page's checkout before consuming a target change or retry.
fn off_page_server(s: &App) -> bool {
    let active = s.checkout.active_untracked();
    match &*s.route {
        Route::Session { server, .. } => !same_peer_key(server, active),
        Route::Draft(id) => s.tabs.iter().find(|t| t.is_draft() && t.id == *id).is_some_and(|t| !same_peer_key(&t.server, active)),
        Route::Home | Route::Automations => false,
    }
}

/// The stream came back (`Incoming::Reconnected`): the folder is asked about again, the card
/// staying meanwhile. Told as the stream dropping and returning, which one poll may miss.
///
/// Every listed server's stream reports back here, each while the window is checked out on it.
/// Only the page's own server is asked: another one would answer about its own disk (a remote
/// server has no such folder of this computer), and its `LocationNotFoundError` would show the
/// card over a folder that is there until the next check.
pub(crate) fn reconnected(s: &mut App, tx: &mut Tx) {
    if off_page_server(s) || folder(s).is_none() {
        return;
    }
    let _ = retarget(s, Some(false));
    let effects = retarget(s, None);
    run_sync(s, effects, tx);
}

fn wake(s: &App, at: f64, tx: &mut Tx) {
    s.kernel.slots.untracked(&LOCATION_MISSING).sync_wake(Some(at), tx);
}

enum Answer {
    Found,
    Missing,
    Failed,
}

fn run_sync(s: &mut App, effects: Effects<sync::Effect>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            sync::Effect::WakeAt(at) => wake(s, at, tx),
            // Off this thread: the server looks at its disk, which a dead network drive can hold.
            sync::Effect::Ask { attempt, location } => s.job_async(move |srv| async move {
                // `LOCATION_SYNC_TIMEOUT = 30_000` (`packages/app/src/session/composer/location-missing-machine.ts`).
                let answer = match srv.get_within(
                    &format!("/api/location?location%5Bdirectory%5D={}", crate::switcher::encode(&location.directory)),
                    Duration::from_secs(30),
                ).await {
                    Ok(_) => Answer::Found,
                    Err(WireError { kind: WireKind::Status { tag: Some(tag), .. }, .. }) if tag == "LocationNotFoundError" => Answer::Missing,
                    Err(_) => Answer::Failed,
                };
                Box::new(move |s: &mut App, tx: &mut Tx| answered(s, &location, attempt, answer, tx)) as Apply
            }),
        }
    }
}

fn answered(s: &mut App, location: &sync::Location, attempt: Attempt, answer: Answer, tx: &mut Tx) {
    // Server jobs can drain after navigation, before poll has retargeted the window's check.
    if !folder(s).is_some_and(|(kind, id, server, directory)| same_location(location, kind, id, server, directory)) {
        return;
    }
    let was_missing = matches!(answer, Answer::Found)
        && s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref().is_some_and(|check| check.missing());
    let now = *s.clock;
    let event = match answer {
        Answer::Found => sync::Event::Found { attempt },
        Answer::Missing => sync::Event::Missing { attempt },
        Answer::Failed => sync::Event::Failed { attempt, now },
    };
    if step_sync(s, event, tx) && was_missing && !off_page_server(s) {
        dispatch_recover(s, location);
    }
}

/// Feeds the folder's check `event` and runs what it asks for.
fn step_sync(s: &mut App, event: sync::Event, tx: &mut Tx) -> bool {
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let Some(check) = st.sync.as_mut() else { return false };
    let before = check.state;
    let effects = sync::step(check, &mut st.issued, event);
    if check.state == before {
        return false;
    }
    tx.instant();
    run_sync(s, effects, tx);
    let st = s.kernel.slots.untracked(&LOCATION_MISSING);
    if st.wake_armed.get() {
        st.sync_wake(None, tx);
    }
    true
}

/// The server validates the destination before accepting the move
/// (`packages/core/src/session/move.ts`). Re-selecting the original folder is a successful
/// recovery too: waiting for a different path, as in Desktop's location-missing.tsx, leaves
/// the old warning over the composer indefinitely. Either the event or the HTTP reply can win.
pub(crate) fn moved(s: &mut App, session: &str, directory: &str) -> bool {
    let server = s.checkout.active_untracked();
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let Some(check) = st.sync.as_mut() else { return false };
    if !same_location(&check.location, sync::Kind::Session, session, server, directory) || check.state == sync::State::Synced {
        return false;
    }
    let recovered = check.missing().then(|| check.location.clone());
    let _ = sync::step(check, &mut st.issued, sync::Event::Moved);
    if let Some(loc) = recovered && !off_page_server(s) && folder(s).is_some_and(|(k, id, srv, d)| same_location(&loc, k, id, srv, d)) {
        dispatch_recover(s, &loc);
    }
    true
}

/// Drops missing-location sync, mounted card, and background move state for `server`.
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::lazy::cancel_for_server(app, server);
    let has = app.kernel.slots.try_untracked(&LOCATION_MISSING).is_some_and(|st| {
        st.sync.as_ref().is_some_and(|c| same_server_str(&c.location.server, server))
            || st.card.as_ref().is_some_and(|(sub, _)| same_peer_key(&sub.server, server))
            || st.running.iter().any(|(sub, _)| same_peer_key(&sub.server, server))
    });
    if !has { return; }
    let st = app.kernel.slots.get_mut(&LOCATION_MISSING);
    if st.sync.as_ref().is_some_and(|c| same_server_str(&c.location.server, server)) { st.sync = None; }
    if st.card.as_ref().is_some_and(|(sub, _)| same_peer_key(&sub.server, server)) { st.card = None; }
    st.running.retain(|(sub, _)| !same_peer_key(&sub.server, server));
    if st.running.is_empty() { st.running = Vec::new(); }
}

/// Each tick: polls the shared `composer_guards` split loader on split `wasm32`, checks the
/// page's folder (asked about when it changes or its server's stream comes up), and advances card
/// timers once the recovery chunk is active.
fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let split_changed = split::lazy::poll(s, tx);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let split_changed = false;
    let st = s.kernel.slots.untracked(&LOCATION_MISSING);
    if st.steady_synced(s) && st.poll_stamp.get() == Some(LocationPollStamp::capture(s)) {
        if st.wake_armed.get() {
            st.wake_armed.set(false);
            tx.cancel_wake(st.wake_key);
        }
        return split_changed;
    }
    if off_page_server(s) {
        if st.wake_armed.get() && st.earliest_due().is_none() {
            st.wake_armed.set(false);
            tx.cancel_wake(st.wake_key);
        }
        return split_changed;
    }
    let effects = retarget(s, None);
    let mut changed = split_changed || !effects.is_empty();
    run_sync(s, effects, tx);
    let now = *s.clock;
    if s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref().is_some_and(|y| y.due(now)) {
        changed |= step_sync(s, sync::Event::Tick { now }, tx);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        changed |= (split::eager_module().location_poll_card)(s, now, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        changed |= (m.location_poll_card)(s, now, tx);
    } else if has_card_or_running(s) || gone(s).is_some() {
        if gone(s).is_some() {
            let focused = Tracked::untracked(&s.composer).focused;
            if focused || tx.focused() == Some("prompt") {
                tx.blur();
            }
            if focused {
                s.composer.focused = false;
            }
        }
        split::lazy::request_background_load(s, tx);
    } else {
        let st = s.kernel.slots.untracked(&LOCATION_MISSING);
        st.poll_stamp.set(st.steady_synced(s).then(|| LocationPollStamp::capture(s)));
    }
    let st = s.kernel.slots.untracked(&LOCATION_MISSING);
    if st.wake_armed.get() {
        st.sync_wake(None, tx);
    }
    changed
}

/// `picker.settled`: the folder picked, or none.
pub(crate) fn picker_settled(s: &mut App, attempt: Attempt, directory: Option<String>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (split::eager_module().location_picker_settled)(s, attempt, directory, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.location_picker_settled)(s, attempt, directory, tx);
    } else if is_missing_ignoring_dock(s) || has_card_or_running(s) {
        split::lazy::enqueue_picker_settled(s, attempt, directory, tx);
    }
}

/// The dialog's row: New worktree moves the session into a new one; the project's own checkout
/// and a worktree are their folders (`chooseWorktree`'s `onSelect`).
pub(crate) fn worktree_picked(s: &mut App, pick: crate::project_switcher::WorktreePick, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (split::eager_module().location_worktree_picked)(s, pick, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.location_worktree_picked)(s, pick, tx);
    } else if is_missing_ignoring_dock(s) || has_card_or_running(s) {
        split::lazy::enqueue_worktree_picked(s, pick, tx);
    }
}

/// Kernel feature registration for the card.
pub struct LocationMissingFeature;

impl Feature<App> for LocationMissingFeature {
    fn id(&self) -> &'static str {
        "feature.location_missing"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&LOCATION_MISSING);
        builder.register_slot(&split::COMPOSER_GUARDS_SPLIT);
        builder.add_setup("composer_guards.waker", split::setup_waker);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        builder.add_close("composer_guards.close", split::on_close);
        builder.schedule(crate::tick::stage::DERIVE_COMPOSER, "location_missing.poll", poll);
    }
}

/// What a scene shows the card doing.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub(crate) enum Shown {
    Idle,
    /// Moving back to the project's checkout.
    Moving,
    /// The last move got no reply.
    Failed,
}

/// A scene's session with its folder gone, in a Git project with three other worktrees.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn scene(s: &mut App, shown: Shown) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    crate::status_toast::dismiss(s);
    let Route::Session { id, server } = (*s.route).clone() else { return };
    let Some(info) = s.session(&id).cloned() else { return };
    let (root, name) = s.project_for_session(&info).map(|p| (p.directory.clone(), p.name.clone())).unwrap_or_default();
    let directory = format!("{}/.worktrees/removed-worktree", root.trim_end_matches('/'));
    if let Some(x) = s.sessions.iter_mut().find(|x| x.id == id) {
        x.directory = opencode_kit::model::intern_directory(&directory);
    }
    // The project is a Git checkout, so Choose worktree shows.
    let _ = opencode_kit::model::parse_project(&serde_json::json!({ "id": info.project, "canonical": root, "name": name, "vcs": "git" }));
    let made: Vec<String> = (1..=3).map(|n| format!("{}/.worktrees/feature-{n:02}", root.trim_end_matches('/'))).collect();
    s.worktrees_listed(info.project.as_str().to_owned(), made.clone(), made);
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    st.running = Vec::new();
    st.card = None;
    st.sync = Some(sync::Check {
        location: sync::Location { kind: sync::Kind::Session, id, server: server.as_str().to_owned(), directory },
        state: sync::State::Offline { missing: true },
    });
    let _ = mount(s);
    s.composer.focused = false;
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let state = match shown {
        Shown::Idle | Shown::Failed => card::State::Idle { restore_focus: None },
        Shown::Moving => card::State::Moving { attempt: st.issued.next(), source: card::Source::Root, due: f64::MAX },
    };
    if let Some((_, card)) = st.card.as_mut() {
        card.state = state;
    }
    if matches!(shown, Shown::Failed) {
        crate::status_toast::fail(s, t!("session.location.moveFailed"), t!("rune.location.noReply"));
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("location-missing", |s| scene(s, Shown::Idle)),
    ("location-missing-moving", |s| scene(s, Shown::Moving)),
    ("location-missing-failed", |s| scene(s, Shown::Failed)),
]);

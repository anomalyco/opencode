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
mod sync;
mod view;

use std::cell::Cell;
use std::time::Duration;

use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use rune::{Tracked, Tx};
use rune::machine::{Attempt, Effects, Seq};

use crate::jobs::Apply;
use crate::projects::ProjectsHost;
use crate::projects::remote_picker::{OnCancel, OnPick};
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

pub(crate) use view::panel;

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

#[derive(Default)]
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

/// Retry availability for the open page's missing-folder check.
pub(super) fn retry_state(s: &App) -> sync::RetryState {
    let Some((kind, id, server, directory)) = folder(s) else { return sync::RetryState::Unavailable };
    s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref()
        .filter(|check| same_location(&check.location, kind, id, server, directory))
        .map_or(sync::RetryState::Unavailable, |check| check.retry_state())
}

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

/// What the open page's card draws, even on a frame before [`poll`] mounts it.
pub(super) fn current(s: &App) -> Option<(Subject, card::Card)> {
    let st = s.kernel.slots.get(&LOCATION_MISSING);
    let subject = subject(s)?;
    if let Some((_, card)) = st.card.as_ref().filter(|(k, _)| k.matches(subject.kind, &subject.server, &subject.id, &subject.directory)) {
        return Some((subject, card.clone()));
    }
    if subject.kind == sync::Kind::Session
        && let Some((_, card)) = st.running.iter().find(|(k, _)| k.matches(subject.kind, &subject.server, &subject.id, &subject.directory))
    {
        return Some((subject, card.clone()));
    }
    Some((subject, card::Card::default()))
}

fn active_session(s: &App) -> Option<(ServerKey, String)> {
    let active = s.checkout.active_untracked();
    s.kernel.slots.get(&LOCATION_MISSING).card.as_ref()
        .filter(|(sub, _)| sub.kind == sync::Kind::Session && same_peer_key(&sub.server, active))
        .map(|(sub, _)| (sub.server.clone(), sub.id.clone()))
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
    tx.wake_after(Duration::from_secs_f64((at - *s.clock).max(0.0)));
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
        recover_location(s, location);
    }
}

/// Refreshes active catalogs (including integrations) and directory-scoped metadata after
/// `location` resolves again, superseding any in-flight pre-recovery reads and failed slots
/// without waiting for a reconnect (matching `Incoming::Reconnected`).
fn recover_location(s: &mut App, location: &sync::Location) {
    let dir = (!location.directory.is_empty()).then_some(location.directory.as_str());
    if let crate::Source::Live { server, .. } = rune::Tracked::untracked(&s.source) {
        server.invalidate_inflight_gets();
        if let Some(d) = dir { opencode_kit::servers::fs::invalidate_dir(&server.base, d, ""); }
    }
    if s.live() {
        crate::connect::picker_reads::refresh(s);
        if s.settings_open() {
            crate::connect::invalidate_catalogs(s, dir);
        }
    }
    let server = crate::servers::runtime::active(s).clone();
    s.sidebar_inbox.branches.enqueue(&server, [location.directory.clone()]);
    s.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.invalidate(&server, dir);
    s.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_catalog(&server, dir, crate::servers::runtime::same_peer_key);
    if location.kind == sync::Kind::Draft {
        s.forget_refreshed_worktrees();
    } else if location.kind == sync::Kind::Session && s.files_visible() {
        s.refresh_workspace_tree(&location.id, true);
    }
}

/// Re-checks the open missing folder on explicit user request ("Try again").
pub(super) fn retry(s: &mut App, tx: &mut Tx) {
    if off_page_server(s) || gone(s).is_none() {
        return;
    }
    let now = *s.clock;
    let _ = step_sync(s, sync::Event::Retry { now }, tx);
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
        recover_location(s, &loc);
    }
    true
}

/// Drops missing-location sync, mounted card, and background move state for `server`.
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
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

enum Mounted {
    Came,
    Updated,
    Went { same_page: bool },
}

/// The card's steps start when it takes the composer's place and end when it leaves, except that
/// a running move stays alive off-screen so switching away (or a permission dock standing in
/// front) neither loses its progress nor orphans a worktree being made.
fn mount(s: &mut App) -> Option<Mounted> {
    let target = subject_ref(s);
    let st = s.kernel.slots.get(&LOCATION_MISSING);
    match (&st.card, target) {
        (None, None) => return None,
        (Some((cur, _)), Some((kind, id, server, directory, project))) if cur.matches(kind, server, id, directory) => {
            if cur.project.as_deref() == project { return None; }
            let project = project.map(str::to_owned);
            if let Some((cur, _)) = s.kernel.slots.get_mut(&LOCATION_MISSING).card.as_mut() { cur.project = project; }
            return Some(Mounted::Updated);
        }
        _ => {}
    }
    let next = target.map(|(kind, id, server, directory, project)| Subject {
        kind, server: server.clone(), id: id.to_owned(), directory: directory.to_owned(), project: project.map(str::to_owned),
    });
    let active_page = match &*s.route {
        Route::Session { server, id } => Some((sync::Kind::Session, server.clone(), id.clone())),
        Route::Draft(id) => s.tabs.iter().find(|t| t.is_draft() && t.id == *id).map(|t| (sync::Kind::Draft, t.server.clone(), id.clone())),
        Route::Home | Route::Automations => None,
    };
    let active = s.checkout.active_untracked();
    let keep_old = st.card.as_ref().is_some_and(|(old, card)| {
        old.kind == sync::Kind::Session && card.running()
            && (!same_peer_key(&old.server, active) || s.session(&old.id).is_none_or(|i| i.directory == old.directory))
    });
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let mut same_page = false;
    if let Some((old_sub, old_card)) = st.card.take() {
        same_page = active_page.as_ref().is_some_and(|(k, srv, id)| old_sub.same_target(*k, srv, id));
        if keep_old {
            st.running.retain(|(k, _)| !k.same_target(old_sub.kind, &old_sub.server, &old_sub.id));
            st.running.push((old_sub, old_card));
            let over = st.running.len().saturating_sub(RUNNING_MAX);
            st.running.drain(..over);
        }
    }
    st.card = next.map(|subject| {
        let card = if subject.kind == sync::Kind::Session {
            match st.running.iter().position(|(k, _)| k.same_target(subject.kind, &subject.server, &subject.id)) {
                Some(at) => {
                    let (saved, card) = st.running.remove(at);
                    if st.running.is_empty() {
                        st.running = Vec::new();
                    }
                    if saved.directory == subject.directory { card } else { card::Card::default() }
                }
                None => card::Card::default(),
            }
        } else {
            card::Card::default()
        };
        (subject, card)
    });
    Some(if st.card.is_some() { Mounted::Came } else { Mounted::Went { same_page } })
}

/// Each tick: the page's folder (asked about when it changes or its server's stream comes up),
/// the timers, and the card coming and going.
fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    let st = s.kernel.slots.untracked(&LOCATION_MISSING);
    if st.steady_synced(s) && st.poll_stamp.get() == Some(LocationPollStamp::capture(s)) { return false; }
    if off_page_server(s) {
        return false;
    }
    let effects = retarget(s, None);
    let mut changed = !effects.is_empty();
    run_sync(s, effects, tx);
    let now = *s.clock;
    if s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref().is_some_and(|y| y.due(now)) {
        changed |= step_sync(s, sync::Event::Tick { now }, tx);
    }
    let active = s.checkout.active_untracked();
    if s.kernel.slots.get(&LOCATION_MISSING).running.iter().any(|(sub, _)| same_peer_key(&sub.server, active) && s.session(&sub.id).is_some_and(|i| i.directory != sub.directory)) {
        let settled: Vec<String> = s.kernel.slots.get(&LOCATION_MISSING).running.iter()
            .filter(|(sub, _)| same_peer_key(&sub.server, active) && s.session(&sub.id).is_some_and(|i| i.directory != sub.directory))
            .map(|(sub, _)| sub.id.clone()).collect();
        let active = active.clone();
        let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
        st.running.retain(|(sub, _)| !(same_peer_key(&sub.server, &active) && settled.contains(&sub.id)));
        if st.running.is_empty() { st.running = Vec::new(); }
    }
    match mount(s) {
        Some(Mounted::Came) => {
            tx.instant();
            // No composer under the card takes keys: the focus it had goes with it, to nothing
            // (Desktop unmounts the composer), not to the control before it.
            if s.composer.focused || tx.focused() == Some("prompt") {
                tx.blur();
            }
            s.composer.focused = false;
            changed = true;
        }
        Some(Mounted::Updated) => {
            changed = true;
        }
        Some(Mounted::Went { same_page }) => {
            tx.instant();
            if same_page && !s.dock_shown() && s.has_composer() && !dialog_open(s) && crate::auto_focus_composer(tx) {
                // The session moved, the draft switched folders, or the folder is back: its
                // composer takes the keys, as a page that opens does. Another page opened instead
                // keeps its own focus.
                s.composer.focused = true;
            }
            changed = true;
        }
        None => {}
    }
    let due_running: Vec<(ServerKey, String)> = if s.kernel.slots.get(&LOCATION_MISSING).running.iter().any(|(_, c)| c.due(now)) {
        s.kernel.slots.get(&LOCATION_MISSING).running.iter().filter(|(_, c)| c.due(now)).map(|(sub, _)| (sub.server.clone(), sub.id.clone())).collect()
    } else { Vec::new() };
    for (server, session) in due_running {
        let open = dialog_open(s);
        changed |= dispatch(s, &server, &session, card::Event::Tick { now, dialog_open: open }, tx);
    }
    let open = dialog_open(s);
    let (due, restores, target) = match s.kernel.slots.get(&LOCATION_MISSING).card.as_ref() {
        Some((sub, c)) if sub.kind == sync::Kind::Session => {
            let due = c.due(now);
            let restores = !open && matches!(c.state, card::State::Idle { restore_focus: Some(_) });
            (due, restores, (due || restores).then(|| (sub.server.clone(), sub.id.clone())))
        }
        _ => {
            let st = s.kernel.slots.untracked(&LOCATION_MISSING);
            st.poll_stamp.set(st.steady_synced(s).then(|| LocationPollStamp::capture(s)));
            return changed;
        }
    };
    let Some((server, session)) = target else { return changed };
    if due { changed |= dispatch(s, &server, &session, card::Event::Tick { now, dialog_open: open }, tx); }
    if restores { changed |= dispatch(s, &server, &session, card::Event::DialogChanged { open: false }, tx); }
    changed
}

/// Whether a dialog is open over the card (`dialog.active`).
fn dialog_open(s: &App) -> bool {
    s.settings_open() || !s.kernel.overlays.is_empty()
}

/// Feeds `(server, session)`'s card `event` and runs what it asks for. True when it changed.
fn dispatch(s: &mut App, server: &ServerKey, session: &str, event: card::Event, tx: &mut Tx) -> bool {
    let (mounted, subject, before, mut issued) = {
        let st = s.kernel.slots.get(&LOCATION_MISSING);
        if let Some((sub, card)) = st.card.as_ref().filter(|(sub, _)| sub.same_target(sync::Kind::Session, server, session)) {
            (true, sub.clone(), card.clone(), st.issued)
        } else if let Some((sub, card)) = st.running.iter().find(|(sub, _)| sub.same_target(sync::Kind::Session, server, session)) {
            (false, sub.clone(), card.clone(), st.issued)
        } else { return false; }
    };
    let mut next = before.clone();
    let effects = card::step(&mut next, &mut issued, event);
    if next == before && effects.is_empty() { return false; }
    {
        let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
        st.issued = issued;
        if let Some((_, card)) = st.card.as_mut().filter(|(sub, _)| sub.same_target(sync::Kind::Session, server, session)) {
            *card = next;
        } else if let Some(at) = st.running.iter().position(|(sub, _)| sub.same_target(sync::Kind::Session, server, session)) {
            if next.running() {
                st.running[at].1 = next;
            } else {
                st.running.remove(at);
                if st.running.is_empty() {
                    st.running = Vec::new();
                }
            }
        }
    }
    tx.instant();
    for effect in effects {
        match effect {
            card::Effect::WakeAt(at) => wake(s, at, tx),
            card::Effect::Focus(source) => {
                if mounted && same_peer_key(&subject.server, s.checkout.active_untracked()) {
                    let key = match source {
                        card::Source::Worktree if subject.project.as_deref().is_some_and(opencode_kit::model::project_git) => WORKTREE,
                        card::Source::Root if view::root(s, &subject).is_some() => ROOT,
                        _ => CHOOSE,
                    };
                    tx.focus(key, tx.focus_visible());
                }
            }
            card::Effect::ToastMoveFailed { failure } => {
                let error = match failure {
                    card::Failure::Said(m) => m,
                    card::Failure::NoReply => t!("rune.location.noReply").to_owned(),
                };
                crate::status_toast::fail(s, t!("session.location.moveFailed"), error);
            }
            card::Effect::CreateWorktree { attempt } => run_create(s, &subject, attempt),
            card::Effect::PickerOpen { attempt } => {
                let server = subject.server.clone();
                let picked: OnPick = std::rc::Rc::new(move |h: &mut dyn ProjectsHost, directory: String, tx: &mut Tx| h.session_location_picked(attempt, Some(directory), tx));
                let cancelled: OnCancel = std::rc::Rc::new(move |h: &mut dyn ProjectsHost, tx: &mut Tx| h.session_location_picked(attempt, None, tx));
                // The server's own folders for a server that isn't this computer's (`useDirectoryPicker`).
                crate::projects::remote_picker::pick_settling(s, &server, t!("session.location.choose").to_owned(), tx, picked, Some(cancelled));
            }
            card::Effect::MoveRun { attempt, directory } => run_move(s, &subject, attempt, directory),
        }
    }
    true
}

/// `move.run`, a new worktree's half: made from the project's saved checkout, since the missing
/// worktree can't resolve its own project. The move into it follows (`WorktreeMade`).
fn run_create(s: &mut App, subject: &Subject, attempt: Attempt) {
    let (server, session) = (subject.server.clone(), subject.id.clone());
    let checkout = subject.project.as_ref().and_then(|id| s.project(id)).map(|p| (p.id.clone(), p.directory.clone()));
    if !s.live() || !same_peer_key(&server, s.checkout.active_untracked()) {
        return fail_later(s, server, session, attempt);
    }
    s.job_async(move |srv| async move {
        let made = match checkout.as_ref() {
            Some((project, from)) => srv.create_worktree(project, from, None).await,
            // The project hasn't loaded yet, so there is no checkout to make the worktree from.
            None => Err(WireError::new("POST", "/api/worktree", WireKind::Other(t!("common.requestFailed").to_owned()))),
        };
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let event = match made {
                Ok(directory) => {
                    if let Some((project, _)) = &checkout { s.worktree_updated(project); }
                    card::Event::WorktreeMade { attempt, directory, now: *s.clock }
                }
                Err(e) => card::Event::MoveFailed { attempt, failure: failure(e), dialog_open: dialog_open(s) },
            };
            dispatch(s, &server, &session, event, tx);
        }) as Apply
    });
}

/// `move.run`: the session moves (`POST /api/session/:id/move`), and its info is read again so
/// the card gives way even when the server's event lags. The card goes as soon as the session's
/// folder changes here, or the server accepts the very same folder again.
fn run_move(s: &mut App, subject: &Subject, attempt: Attempt, directory: String) {
    let (server, session) = (subject.server.clone(), subject.id.clone());
    if !s.live() || !same_peer_key(&server, s.checkout.active_untracked()) {
        return fail_later(s, server, session, attempt);
    }
    s.job_async(move |srv| async move {
        let result = srv.move_session_within(&session, &directory, Duration::from_secs_f64(card::MOVE_TIMEOUT)).await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let event = match result {
                Ok(()) => {
                    moved(s, &session, &directory);
                    s.fetch_info(&session);
                    card::Event::MoveSucceeded { attempt, now: *s.clock }
                }
                Err(e) => card::Event::MoveFailed { attempt, failure: failure(e), dialog_open: dialog_open(s) },
            };
            dispatch(s, &server, &session, event, tx);
        }) as Apply
    });
}

/// Nothing to ask (a fixture): the move fails as a request would.
fn fail_later(s: &App, server: ServerKey, session: String, attempt: Attempt) {
    s.later(Box::new(move |s: &mut App, tx: &mut Tx| {
        let failure = card::Failure::Said(t!("common.requestFailed").to_owned());
        dispatch(s, &server, &session, card::Event::MoveFailed { attempt, failure, dialog_open: dialog_open(s) }, tx);
    }));
}

/// The server's own words when it gave them, else what the client knows. A request that ran out
/// of time may still finish on the server.
fn failure(e: WireError) -> card::Failure {
    match e.kind {
        WireKind::TimedOut => card::Failure::NoReply,
        WireKind::Status { message: Some(m), .. } | WireKind::Other(m) => card::Failure::Said(m),
        _ => card::Failure::Said(e.to_string()),
    }
}

/// Move to `directory`, the project's own checkout (`chooseWorktree` on it).
pub(super) fn move_to(s: &mut App, directory: String, tx: &mut Tx) {
    if let Some((server, session)) = active_session(s) {
        let now = *s.clock;
        dispatch(s, &server, &session, card::Event::MoveRoot { directory, now }, tx);
    }
}

/// Choose directory: the folder picker opens (`choose.requested`).
pub(super) fn choose_directory(s: &mut App, tx: &mut Tx) {
    if let Some((server, session)) = active_session(s) {
        dispatch(s, &server, &session, card::Event::ChooseRequested, tx);
    }
}

/// `picker.settled`: the folder picked, or none.
pub(crate) fn picker_settled(s: &mut App, attempt: Attempt, directory: Option<String>, tx: &mut Tx) {
    if let Some((server, session)) = active_session(s) {
        let (dialog_open, now) = (dialog_open(s), *s.clock);
        dispatch(s, &server, &session, card::Event::PickerSettled { attempt, directory, dialog_open, now }, tx);
    }
}

/// Choose worktree: the new-session location dialog's worktree step on its own, the session's
/// missing folder left out (`useWorktreeDialog`). Nothing while the project hasn't loaded.
pub(super) fn choose_worktree(s: &mut App, tx: &mut Tx) {
    let Some((subject, card)) = s.kernel.slots.get(&LOCATION_MISSING).card.clone() else { return };
    if subject.kind != sync::Kind::Session || !same_peer_key(&subject.server, s.checkout.active_untracked()) { return; }
    let Some(project) = subject.project.filter(|id| !card.disabled() && s.project(id).is_some()) else { return };
    crate::project_switcher::open_worktree_dialog(s, &project, subject.directory, tx);
}

/// The dialog's row: New worktree moves the session into a new one; the project's own checkout
/// and a worktree are their folders (`chooseWorktree`'s `onSelect`).
pub(crate) fn worktree_picked(s: &mut App, pick: crate::project_switcher::WorktreePick, tx: &mut Tx) {
    use crate::project_switcher::WorktreePick;
    let Some((server, session)) = active_session(s) else { return };
    let directory = match pick { WorktreePick::Create => None, WorktreePick::Directory(directory) => Some(directory) };
    let now = *s.clock;
    dispatch(s, &server, &session, card::Event::MoveWorktree { directory, now }, tx);
}

/// Kernel feature registration for the card.
pub struct LocationMissingFeature;

impl Feature<App> for LocationMissingFeature {
    fn id(&self) -> &'static str {
        "feature.location_missing"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&LOCATION_MISSING);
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

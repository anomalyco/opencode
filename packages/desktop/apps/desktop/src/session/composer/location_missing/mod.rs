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
pub(crate) mod faces;
mod sync;
mod view;

use std::time::Duration;

use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::wire_error::{WireError, WireKind};
use rune::Tx;
use rune::machine::{Attempt, Effects, Seq};
use serde_json::{Value, json};

use crate::jobs::Apply;
use crate::projects::ProjectsHost;
use crate::projects::remote_picker::{OnCancel, OnPick};
use crate::{App, Route};

pub(crate) use view::panel;

pub(crate) static LOCATION_MISSING: Slot<LocationMissing> = Slot::new();

/// Desktop's global storage name: every window's, all of it in the boot record, so a launch has
/// it before its first frame with no read of its own.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.location.missing";
/// The folders (and background moves) kept; the oldest goes first.
const KNOWN_MAX: usize = 32;

/// The buttons' keys: Choose worktree, and Choose directory, which takes focus back; the compact
/// faces' Move to (the project's checkout) and Cancel.
const WORKTREE: &str = "session-location-worktree";
const CHOOSE: &str = "session-location-choose";
const ROOT: &str = "session-location-root";
const CANCEL: &str = "session-location-cancel";

/// What the card is for (`region.tsx`'s `missing`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Subject {
    pub session: String,
    pub directory: String,
    /// The session's project, once this window knows it.
    pub project: Option<String>,
}

#[derive(Default)]
pub struct LocationMissing {
    /// Folders their servers last said don't exist, oldest first, kept for the next launch.
    known: Vec<sync::Location>,
    /// The open session's folder and where asking about it stands; none off a session's page.
    sync: Option<sync::Check>,
    /// Whether the server's stream was up when the folder was last looked at (`connected`).
    connected: bool,
    /// Window-wide fencing sequence so unmounting or switching sessions never reuses an `Attempt`.
    issued: Seq,
    /// The card's steps while it shows, and what it shows for.
    card: Option<(Subject, card::Card)>,
    /// Running moves whose card left the screen before finishing, oldest first (`<= KNOWN_MAX`).
    running: Vec<(Subject, card::Card)>,
}

/// The open session and its folder: its info's, or what its tab saved while its server hasn't
/// listed it (a launch). None for a session still starting: its worktree may not be made yet.
fn folder(s: &App) -> Option<(&str, &str, &str)> {
    let Route::Session { id, server } = &*s.route else { return None };
    if s.queue.starts.has(id) {
        return None;
    }
    let directory = match s.session_untracked(id) {
        Some(info) => info.directory.as_str(),
        None => s.tabs.iter().find(|t| t.id == *id && t.kind == crate::tabs::TabKind::Session).map(|t| t.directory.as_str())?,
    };
    (!directory.is_empty()).then_some((id.as_str(), server.as_str(), directory))
}

/// The session whose folder the server says is gone, with that folder: the open one, unless a
/// question or permission stands in the composer's place.
fn gone(s: &App) -> Option<(&str, &str)> {
    let (id, server, directory) = folder(s)?;
    let check = s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref()?;
    let here = check.location.server == server && check.location.directory == directory;
    (here && check.missing(&check.location) && !s.dock_shown()).then_some((id, directory))
}

/// Whether the card stands in the composer's place (`region.tsx`: `missing()`).
pub(crate) fn replaces_composer(s: &App) -> bool {
    gone(s).is_some()
}

fn subject_ref(s: &App) -> Option<(&str, &str, Option<&str>)> {
    let (id, directory) = gone(s)?;
    let project = s
        .session_untracked(id)
        .map(|i| i.project.as_str())
        .filter(|p| !p.is_empty())
        .or_else(|| s.project_at(directory).map(|p| p.id.as_str()));
    Some((id, directory, project))
}

fn subject(s: &App) -> Option<Subject> {
    let (session, directory, project) = subject_ref(s)?;
    Some(Subject { session: session.to_owned(), directory: directory.to_owned(), project: project.map(str::to_owned) })
}

/// What the open page's card draws, even on a frame before [`poll`] mounts it.
pub(super) fn current(s: &App) -> Option<(Subject, card::Card)> {
    let st = s.kernel.slots.get(&LOCATION_MISSING);
    let subject = subject(s)?;
    if let Some((_, card)) = st.card.as_ref().filter(|(k, _)| k.session == subject.session && k.directory == subject.directory) {
        return Some((subject, card.clone()));
    }
    if let Some((_, card)) = st.running.iter().find(|(k, _)| k.session == subject.session && k.directory == subject.directory) {
        return Some((subject, card.clone()));
    }
    Some((subject, card::Card::default()))
}

fn active_session(s: &App) -> Option<String> {
    s.kernel.slots.get(&LOCATION_MISSING).card.as_ref().map(|(sub, _)| sub.session.clone())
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
    let target = folder(s).map(|(_, server, directory)| (server, directory, connected.unwrap_or_else(|| self::connected(s, server))));
    let same = match (&st.sync, target) {
        (None, None) => true,
        (Some(y), Some((server, directory, up))) => y.location.server == server && y.location.directory == directory && st.connected == up,
        _ => false,
    };
    if same {
        return Effects::none();
    }
    let target = target.map(|(server, directory, up)| (sync::Location { server: server.to_owned(), directory: directory.to_owned() }, up));
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let Some((location, up)) = target else {
        st.sync = None;
        return Effects::none();
    };
    let known_missing = st.known.contains(&location);
    st.connected = up;
    let check = st.sync.get_or_insert_with(|| sync::Check::new(location.clone(), known_missing));
    sync::step(check, sync::Event::Target { location, connected: up, known_missing, now })
}

/// Before a launch's first frame: the folders known gone, and the saved page's among them shows
/// its card at once. Its server is asked when its stream opens (`poll`).
pub(crate) fn restore(s: &mut App) {
    if !s.persists() {
        return;
    }
    let known: Vec<sync::Location> = crate::storage::json(GLOBAL, KEY)
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| Some(sync::Location { server: v["server"].as_str()?.to_owned(), directory: v["directory"].as_str()?.to_owned() }))
        .collect();
    if known.is_empty() {
        return;
    }
    s.kernel.slots.get_mut(&LOCATION_MISSING).known = known;
    // Not connected yet, so nothing is asked.
    let _ = retarget(s, Some(false));
    if matches!(mount(s), Some(Mounted::Came)) {
        s.composer.focused = false;
    }
}

/// Whether the window is checked out on the page's server, the only one that can say whether the
/// page's folder exists. A turn runs there except while another server's events and replies are
/// taken (`servers::runtime::with_server`), when `s.source` is that other server.
fn on_page_server(s: &App) -> bool {
    folder(s).is_some_and(|(_, server, _)| server == crate::servers::runtime::active(s).as_str())
}

/// The stream came back (`Incoming::Reconnected`): the folder is asked about again, the card
/// staying meanwhile. Told as the stream dropping and returning, which one poll may miss.
///
/// Every listed server's stream reports back here, each while the window is checked out on it.
/// Only the page's own server is asked: another one would answer about its own disk (a remote
/// server has no such folder of this computer), and its `LocationNotFoundError` would show the
/// card over a folder that is there and be kept for the next launch.
pub(crate) fn reconnected(s: &mut App, tx: &mut Tx) {
    if !on_page_server(s) {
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
            sync::Effect::Ask { attempt, location } => s.job(move |srv| {
                // `LOCATION_SYNC_TIMEOUT = 30_000` (`packages/app/src/session/composer/location-missing-machine.ts`).
                let answer = match srv.get_within(
                    &format!("/api/location?location%5Bdirectory%5D={}", crate::switcher::encode(&location.directory)),
                    Duration::from_secs(30),
                ) {
                    Ok(_) => Answer::Found,
                    Err(WireError { kind: WireKind::Status { tag: Some(tag), .. }, .. }) if tag == "LocationNotFoundError" => Answer::Missing,
                    Err(_) => Answer::Failed,
                };
                Box::new(move |s: &mut App, tx: &mut Tx| answered(s, attempt, answer, tx)) as Apply
            }),
        }
    }
}

fn answered(s: &mut App, attempt: Attempt, answer: Answer, tx: &mut Tx) {
    let now = *s.clock;
    let event = match answer {
        Answer::Found => sync::Event::Found { attempt },
        Answer::Missing => sync::Event::Missing { attempt },
        Answer::Failed => sync::Event::Failed { attempt, now },
    };
    step_sync(s, event, tx);
}

/// Feeds the folder's check `event`, runs what it asks for, and keeps what it learned.
fn step_sync(s: &mut App, event: sync::Event, tx: &mut Tx) -> bool {
    let Some(before) = s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref().map(|y| y.state) else { return false };
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let Some(check) = st.sync.as_mut() else { return false };
    let effects = sync::step(check, event);
    let (state, location) = (check.state, check.location.clone());
    if state == before {
        return false;
    }
    let listed = st.known.iter().position(|l| *l == location);
    let changed = match (state, listed) {
        (sync::State::Missing, None) => {
            st.known.push(location);
            let over = st.known.len().saturating_sub(KNOWN_MAX);
            st.known.drain(..over);
            true
        }
        (sync::State::Synced, Some(at)) => {
            st.known.remove(at);
            true
        }
        _ => false,
    };
    if changed && s.persists() {
        let known: Vec<Value> = s.kernel.slots.get(&LOCATION_MISSING).known.iter().map(|l| json!({ "server": l.server, "directory": l.directory })).collect();
        crate::storage::set_json(GLOBAL, KEY, &Value::Array(known));
    }
    tx.instant();
    run_sync(s, effects, tx);
    true
}

enum Mounted {
    Came,
    Updated,
    Went { same_session: bool },
}

/// The card's steps start when it takes the composer's place and end when it leaves, except that
/// a running move stays alive off-screen so switching away (or a permission dock standing in
/// front) neither loses its progress nor orphans a worktree being made.
fn mount(s: &mut App) -> Option<Mounted> {
    let target = subject_ref(s);
    let st = s.kernel.slots.get(&LOCATION_MISSING);
    match (&st.card, target) {
        (None, None) => return None,
        (Some((cur, _)), Some((session, directory, project)))
            if cur.session == session && cur.directory == directory =>
        {
            if cur.project.as_deref() == project {
                return None;
            }
            let project = project.map(str::to_owned);
            if let Some((cur, _)) = s.kernel.slots.get_mut(&LOCATION_MISSING).card.as_mut() {
                cur.project = project;
            }
            return Some(Mounted::Updated);
        }
        _ => {}
    }
    let next = target.map(|(session, directory, project)| Subject {
        session: session.to_owned(),
        directory: directory.to_owned(),
        project: project.map(str::to_owned),
    });
    let active = s.active_session_id().map(str::to_owned);
    let keep_old = st
        .card
        .as_ref()
        .is_some_and(|(old, card)| card.running() && s.session(&old.session).is_none_or(|i| i.directory == old.directory));
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let mut same_session = false;
    if let Some((old_sub, old_card)) = st.card.take() {
        same_session = active.as_deref() == Some(old_sub.session.as_str());
        if keep_old {
            st.running.retain(|(k, _)| k.session != old_sub.session);
            st.running.push((old_sub, old_card));
            let over = st.running.len().saturating_sub(KNOWN_MAX);
            st.running.drain(..over);
        }
    }
    st.card = next.map(|subject| {
        let card = match st.running.iter().position(|(k, _)| k.session == subject.session) {
            Some(at) => {
                let (saved, card) = st.running.remove(at);
                if st.running.is_empty() {
                    st.running = Vec::new();
                }
                if saved.directory == subject.directory { card } else { card::Card::default() }
            }
            None => card::Card::default(),
        };
        (subject, card)
    });
    Some(if st.card.is_some() { Mounted::Came } else { Mounted::Went { same_session } })
}

/// Each tick: the page's folder (asked about when it changes or its server's stream comes up),
/// the timers, and the card coming and going.
fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    let effects = retarget(s, None);
    let mut changed = !effects.is_empty();
    run_sync(s, effects, tx);
    let now = *s.clock;
    if s.kernel.slots.get(&LOCATION_MISSING).sync.as_ref().is_some_and(|y| y.due(now)) {
        changed |= step_sync(s, sync::Event::Tick { now }, tx);
    }
    if s.kernel.slots.get(&LOCATION_MISSING).running.iter().any(|(sub, _)| s.session(&sub.session).is_some_and(|i| i.directory != sub.directory)) {
        let settled: Vec<String> = s
            .kernel
            .slots
            .get(&LOCATION_MISSING)
            .running
            .iter()
            .filter(|(sub, _)| s.session(&sub.session).is_some_and(|i| i.directory != sub.directory))
            .map(|(sub, _)| sub.session.clone())
            .collect();
        let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
        st.running.retain(|(sub, _)| !settled.contains(&sub.session));
        if st.running.is_empty() {
            st.running = Vec::new();
        }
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
        Some(Mounted::Went { same_session }) => {
            tx.instant();
            if same_session && !s.dock_shown() && s.has_composer() && !dialog_open(s) && crate::auto_focus_composer(tx) {
                // The session moved, or its folder is back: its composer takes the keys, as a page
                // that opens does. Another page opened instead keeps its own focus.
                s.composer.focused = true;
            }
            changed = true;
        }
        None => {}
    }
    let due_running: Vec<String> = if s.kernel.slots.get(&LOCATION_MISSING).running.iter().any(|(_, c)| c.due(now)) {
        s.kernel.slots.get(&LOCATION_MISSING).running.iter().filter(|(_, c)| c.due(now)).map(|(sub, _)| sub.session.clone()).collect()
    } else {
        Vec::new()
    };
    for session in due_running {
        let open = dialog_open(s);
        changed |= dispatch(s, &session, card::Event::Tick { now, dialog_open: open }, tx);
    }
    let open = dialog_open(s);
    let (due, restores, session) = match s.kernel.slots.get(&LOCATION_MISSING).card.as_ref() {
        Some((sub, c)) => {
            let due = c.due(now);
            let restores = !open
                && matches!(c.state, card::State::Idle { restore_focus: true } | card::State::Failed { restore_focus: true, .. });
            let session = (due || restores).then(|| sub.session.clone());
            (due, restores, session)
        }
        None => return changed,
    };
    let Some(session) = session else { return changed };
    if due {
        changed |= dispatch(s, &session, card::Event::Tick { now, dialog_open: open }, tx);
    }
    if restores {
        changed |= dispatch(s, &session, card::Event::DialogChanged { open: false }, tx);
    }
    changed
}

/// Whether a dialog is open over the card (`dialog.active`).
fn dialog_open(s: &App) -> bool {
    s.settings_open() || !s.kernel.overlays.is_empty()
}

/// Feeds `session`'s card `event` and runs what it asks for. True when it changed.
fn dispatch(s: &mut App, session: &str, event: card::Event, tx: &mut Tx) -> bool {
    let (mounted, subject, before, mut issued) = {
        let st = s.kernel.slots.get(&LOCATION_MISSING);
        if let Some((sub, card)) = st.card.as_ref().filter(|(sub, _)| sub.session == session) {
            (true, sub.clone(), card.clone(), st.issued)
        } else if let Some((sub, card)) = st.running.iter().find(|(sub, _)| sub.session == session) {
            (false, sub.clone(), card.clone(), st.issued)
        } else {
            return false;
        }
    };
    let mut next = before.clone();
    let effects = card::step(&mut next, &mut issued, event);
    if next == before && effects.is_empty() {
        return false;
    }
    {
        let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
        st.issued = issued;
        if let Some((_, card)) = st.card.as_mut().filter(|(sub, _)| sub.session == session) {
            *card = next;
        } else if let Some(at) = st.running.iter().position(|(sub, _)| sub.session == session) {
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
            card::Effect::FocusChoose => {
                if mounted {
                    tx.focus(CHOOSE, tx.focus_visible());
                }
            }
            // Today's card toasts a failure as Desktop does; the compact faces say it on the card
            // while shown, and toast when the card left the screen before failing.
            card::Effect::ToastMoveFailed { failure } if !mounted || faces::style(s) == faces::Style::Today => {
                let error = match failure {
                    card::Failure::Said(m) => m,
                    card::Failure::NoReply => t!("rune.location.noReply").to_owned(),
                };
                crate::status_toast::fail(s, t!("session.location.moveFailed"), error);
            }
            card::Effect::ToastMoveFailed { .. } => {}
            card::Effect::CreateWorktree { attempt } => run_create(s, &subject, attempt),
            card::Effect::PickerOpen { attempt } => {
                let server = crate::servers::runtime::active(s).clone();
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
    let session = subject.session.clone();
    let checkout = subject.project.as_ref().and_then(|id| s.project(id)).map(|p| (p.id.clone(), p.directory.clone()));
    if !s.live() {
        return fail_later(s, session, attempt);
    }
    s.job(move |srv| {
        let made = match checkout.as_ref() {
            Some((project, from)) => srv.create_worktree(project, from, None),
            // The project hasn't loaded yet, so there is no checkout to make the worktree from.
            None => Err(WireError::new("POST", "/api/worktree", WireKind::Other(t!("common.requestFailed").to_owned()))),
        };
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let event = match made {
                Ok(directory) => {
                    if let Some((project, _)) = &checkout {
                        s.worktree_updated(project);
                    }
                    card::Event::WorktreeMade { attempt, directory, now: *s.clock }
                }
                Err(e) => card::Event::MoveFailed { attempt, failure: failure(e), dialog_open: dialog_open(s) },
            };
            dispatch(s, &session, event, tx);
        }) as Apply
    });
}

/// `move.run`: the session moves (`POST /api/session/:id/move`), and its info is read again so
/// the card gives way even when the server's event lags. The card goes as soon as the session's
/// folder changes here (that event or this read), not when the new folder has been checked.
fn run_move(s: &mut App, subject: &Subject, attempt: Attempt, directory: String) {
    let session = subject.session.clone();
    if !s.live() {
        return fail_later(s, session, attempt);
    }
    s.job(move |srv| {
        let moved = srv.move_session_within(&session, &directory, Duration::from_secs_f64(card::MOVE_TIMEOUT));
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let event = match moved {
                Ok(()) => {
                    s.fetch_info(&session);
                    card::Event::MoveSucceeded { attempt, now: *s.clock }
                }
                Err(e) => card::Event::MoveFailed { attempt, failure: failure(e), dialog_open: dialog_open(s) },
            };
            dispatch(s, &session, event, tx);
        }) as Apply
    });
}

/// Nothing to ask (a fixture): the move fails as a request would.
fn fail_later(s: &App, session: String, attempt: Attempt) {
    s.later(Box::new(move |s: &mut App, tx: &mut Tx| {
        let failure = card::Failure::Said(t!("common.requestFailed").to_owned());
        dispatch(s, &session, card::Event::MoveFailed { attempt, failure, dialog_open: dialog_open(s) }, tx);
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

/// Choose directory: the folder picker opens (`choose.requested`).
pub(super) fn choose_directory(s: &mut App, tx: &mut Tx) {
    if let Some(session) = active_session(s) {
        dispatch(s, &session, card::Event::ChooseRequested, tx);
    }
}

/// `picker.settled`: the folder picked, or none.
pub(crate) fn picker_settled(s: &mut App, attempt: Attempt, directory: Option<String>, tx: &mut Tx) {
    if let Some(session) = active_session(s) {
        let (dialog_open, now) = (dialog_open(s), *s.clock);
        dispatch(s, &session, card::Event::PickerSettled { attempt, directory, dialog_open, now }, tx);
    }
}

/// The compact faces' Cancel: stop waiting on the running step.
pub(super) fn cancel(s: &mut App, tx: &mut Tx) {
    if let Some(session) = active_session(s) {
        dispatch(s, &session, card::Event::Cancel, tx);
    }
}

/// The compact faces' Move to: back to the project's own checkout, as the worktree dialog's row
/// for it does.
pub(super) fn move_to(s: &mut App, directory: String, tx: &mut Tx) {
    if let Some(session) = active_session(s) {
        let now = *s.clock;
        dispatch(s, &session, card::Event::MoveWorktree { directory: Some(directory), now }, tx);
    }
}

/// Choose worktree: the new-session location dialog's worktree step on its own, the session's
/// missing folder left out (`useWorktreeDialog`). Nothing while the project hasn't loaded.
pub(super) fn choose_worktree(s: &mut App, tx: &mut Tx) {
    let Some((subject, card)) = s.kernel.slots.get(&LOCATION_MISSING).card.clone() else { return };
    let Some(project) = subject.project.filter(|id| !card.disabled() && s.project(id).is_some()) else { return };
    crate::project_switcher::open_worktree_dialog(s, &project, subject.directory, tx);
}

/// The dialog's row: New worktree moves the session into a new one; the project's own checkout
/// and a worktree are their folders (`chooseWorktree`'s `onSelect`).
pub(crate) fn worktree_picked(s: &mut App, pick: crate::project_switcher::WorktreePick, tx: &mut Tx) {
    use crate::project_switcher::WorktreePick;
    let Some(session) = active_session(s) else { return };
    let directory = match pick {
        WorktreePick::Create => None,
        WorktreePick::Directory(directory) => Some(directory),
    };
    let now = *s.clock;
    dispatch(s, &session, card::Event::MoveWorktree { directory, now }, tx);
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
    let Route::Session { id, server } = (*s.route).clone() else { return };
    let Some(info) = s.session(&id).cloned() else { return };
    let (root, name) = s.project_for_session(&info).map(|p| (p.directory.clone(), p.name.clone())).unwrap_or_default();
    let directory = format!("{}/.worktrees/removed-worktree", root.trim_end_matches('/'));
    if let Some(x) = s.sessions.iter_mut().find(|x| x.id == id) {
        x.directory = opencode_kit::model::intern_directory(&directory);
    }
    // The project is a Git checkout, so Choose worktree shows.
    let _ = opencode_kit::model::parse_project(&json!({ "id": info.project, "canonical": root, "name": name, "vcs": "git" }));
    let made: Vec<String> = (1..=3).map(|n| format!("{}/.worktrees/feature-{n:02}", root.trim_end_matches('/'))).collect();
    s.worktrees_listed(info.project.as_str().to_owned(), made.clone(), made);
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    st.connected = false;
    st.running = Vec::new();
    st.card = None;
    st.sync = Some(sync::Check::new(sync::Location { server: server.as_str().to_owned(), directory }, true));
    let _ = mount(s);
    s.composer.focused = false;
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let state = match shown {
        Shown::Idle => card::State::Idle { restore_focus: false },
        Shown::Moving => card::State::Moving { attempt: st.issued.next(), source: card::Source::Worktree, target: root, due: f64::MAX },
        Shown::Failed => card::State::Failed { failure: card::Failure::NoReply, restore_focus: false },
    };
    if let Some((_, card)) = st.card.as_mut() {
        card.state = state;
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("location-missing", |s| scene(s, Shown::Idle)),
    ("location-missing-moving", |s| scene(s, Shown::Moving)),
    ("location-missing-failed", |s| scene(s, Shown::Failed)),
]);

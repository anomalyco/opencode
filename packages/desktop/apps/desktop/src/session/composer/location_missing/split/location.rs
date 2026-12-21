//! Cold recovery-card lifecycle, move/worktree mutations, and catalog recovery for
//! `location_missing`, routed across `#[rune::split("composer_guards")]` on split `wasm32`.

#![deny(unsafe_code)]

use std::rc::Rc;
use std::time::Duration;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use rune::machine::Attempt;
use rune::{Tracked, Tx};

use super::super::{
    CHOOSE, LOCATION_MISSING, LocationPollStamp, ROOT, RUNNING_MAX, Subject, WORKTREE, card,
    folder, gone, moved, off_page_server, step_sync, subject, subject_ref, sync, view, wake,
};
use crate::jobs::Apply;
use crate::project_switcher::WorktreePick;
use crate::projects::ProjectsHost;
use crate::projects::remote_picker::{OnCancel, OnPick};
use crate::servers::runtime::same_peer_key;
use crate::{App, Route, Source};

/// Retry availability for the open page's missing-folder check.
pub(crate) fn retry_state(s: &App) -> sync::RetryState {
    let Some((kind, id, server, directory)) = folder(s) else {
        return sync::RetryState::Unavailable;
    };
    s.kernel
        .slots
        .get(&LOCATION_MISSING)
        .sync
        .as_ref()
        .filter(|check| super::super::same_location(&check.location, kind, id, server, directory))
        .map_or(sync::RetryState::Unavailable, sync::Check::retry_state)
}

/// What the open page's card draws, even on a frame before `poll` mounts it.
pub(crate) fn current(s: &App) -> Option<(Subject, card::Card)> {
    let st = s.kernel.slots.get(&LOCATION_MISSING);
    let subject = subject(s)?;
    if let Some((_, card)) = st
        .card
        .as_ref()
        .filter(|(k, _)| k.matches(subject.kind, &subject.server, &subject.id, &subject.directory))
    {
        return Some((subject, card.clone()));
    }
    if subject.kind == sync::Kind::Session
        && let Some((_, card)) = st
            .running
            .iter()
            .find(|(k, _)| k.matches(subject.kind, &subject.server, &subject.id, &subject.directory))
    {
        return Some((subject, card.clone()));
    }
    Some((subject, card::Card::default()))
}

fn active_session(s: &App) -> Option<(ServerKey, String)> {
    let active = s.checkout.active_untracked();
    s.kernel
        .slots
        .get(&LOCATION_MISSING)
        .card
        .as_ref()
        .filter(|(sub, _)| sub.kind == sync::Kind::Session && same_peer_key(&sub.server, active))
        .map(|(sub, _)| (sub.server.clone(), sub.id.clone()))
}

/// Refreshes active catalogs (including integrations) and directory-scoped metadata after
/// `location` resolves again, superseding any in-flight pre-recovery reads and failed slots
/// without waiting for a reconnect (matching `Incoming::Reconnected`).
pub(super) fn recover_location(s: &mut App, location: &sync::Location) {
    let dir = (!location.directory.is_empty()).then_some(location.directory.as_str());
    if let Source::Live { server, .. } = Tracked::untracked(&s.source) {
        server.invalidate_inflight_gets();
        if let Some(d) = dir {
            opencode_kit::servers::fs::invalidate_dir(&server.base, d, "");
        }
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
    s.kernel
        .slots
        .get_mut(&crate::mentions::MENTIONS)
        .invalidate_catalog(&server, dir, same_peer_key);
    if location.kind == sync::Kind::Draft {
        s.forget_refreshed_worktrees();
    } else if location.kind == sync::Kind::Session && s.files_visible() {
        s.refresh_workspace_tree(&location.id, true);
    }
}

/// Re-checks the open missing folder on explicit user request ("Try again").
pub(crate) fn retry(s: &mut App, tx: &mut Tx) {
    if off_page_server(s) || gone(s).is_none() {
        return;
    }
    let now = *s.clock;
    let _stepped = step_sync(s, sync::Event::Retry { now }, tx);
}

pub(crate) enum Mounted {
    Came,
    Updated,
    Went { same_page: bool },
}

/// The card's steps start when it takes the composer's place and end when it leaves, except that
/// a running move stays alive off-screen so switching away (or a permission dock standing in
/// front) neither loses its progress nor orphans a worktree being made.
pub(crate) fn mount(s: &mut App) -> Option<Mounted> {
    let target = subject_ref(s);
    let st = s.kernel.slots.get(&LOCATION_MISSING);
    match (&st.card, target) {
        (None, None) => return None,
        (Some((cur, _)), Some((kind, id, server, directory, project)))
            if cur.matches(kind, server, id, directory) =>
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
    let next = target.map(|(kind, id, server, directory, project)| Subject {
        kind,
        server: server.clone(),
        id: id.to_owned(),
        directory: directory.to_owned(),
        project: project.map(str::to_owned),
    });
    let active_page = match &*s.route {
        Route::Session { server, id } => Some((sync::Kind::Session, server.clone(), id.clone())),
        Route::Draft(id) => s
            .tabs
            .iter()
            .find(|t| t.is_draft() && t.id == *id)
            .map(|t| (sync::Kind::Draft, t.server.clone(), id.clone())),
        Route::Home | Route::Automations => None,
    };
    let active = s.checkout.active_untracked();
    let keep_old = st.card.as_ref().is_some_and(|(old, card)| {
        old.kind == sync::Kind::Session
            && card.running()
            && (!same_peer_key(&old.server, active)
                || s.session(&old.id).is_none_or(|i| i.directory == old.directory))
    });
    let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
    let mut same_page = false;
    if let Some((old_sub, old_card)) = st.card.take() {
        same_page = active_page
            .as_ref()
            .is_some_and(|(k, srv, id)| old_sub.same_target(*k, srv, id));
        if keep_old {
            st.running
                .retain(|(k, _)| !k.same_target(old_sub.kind, &old_sub.server, &old_sub.id));
            st.running.push((old_sub, old_card));
            let over = st.running.len().saturating_sub(RUNNING_MAX);
            st.running.drain(..over);
        }
    }
    st.card = next.map(|subject| {
        let card = if subject.kind == sync::Kind::Session {
            match st
                .running
                .iter()
                .position(|(k, _)| k.same_target(subject.kind, &subject.server, &subject.id))
            {
                Some(at) => {
                    let (saved, card) = st.running.remove(at);
                    if st.running.is_empty() {
                        st.running = Vec::new();
                    }
                    if saved.directory == subject.directory {
                        card
                    } else {
                        card::Card::default()
                    }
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

/// Mounts/unmounts the active card and advances running move timers and focus restoration.
pub(super) fn poll_card(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let active = s.checkout.active_untracked();
    if s.kernel.slots.get(&LOCATION_MISSING).running.iter().any(|(sub, _)| {
        same_peer_key(&sub.server, active)
            && s.session(&sub.id).is_some_and(|i| i.directory != sub.directory)
    }) {
        let settled: Vec<String> = s
            .kernel
            .slots
            .get(&LOCATION_MISSING)
            .running
            .iter()
            .filter(|(sub, _)| {
                same_peer_key(&sub.server, active)
                    && s.session(&sub.id).is_some_and(|i| i.directory != sub.directory)
            })
            .map(|(sub, _)| sub.id.clone())
            .collect();
        let active = active.clone();
        let st = s.kernel.slots.get_mut(&LOCATION_MISSING);
        st.running
            .retain(|(sub, _)| !(same_peer_key(&sub.server, &active) && settled.contains(&sub.id)));
        if st.running.is_empty() {
            st.running = Vec::new();
        }
    }
    match mount(s) {
        Some(Mounted::Came) => {
            tx.instant();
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
            if same_page
                && !s.dock_shown()
                && s.has_composer()
                && !dialog_open(s)
                && crate::auto_focus_composer(tx)
            {
                s.composer.focused = true;
            }
            changed = true;
        }
        None => {}
    }
    let due_running: Vec<(ServerKey, String)> =
        if s.kernel.slots.get(&LOCATION_MISSING).running.iter().any(|(_, c)| c.due(now)) {
            s.kernel
                .slots
                .get(&LOCATION_MISSING)
                .running
                .iter()
                .filter(|(_, c)| c.due(now))
                .map(|(sub, _)| (sub.server.clone(), sub.id.clone()))
                .collect()
        } else {
            Vec::new()
        };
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
    let Some((server, session)) = target else {
        return changed;
    };
    if due {
        changed |= dispatch(s, &server, &session, card::Event::Tick { now, dialog_open: open }, tx);
    }
    if restores {
        changed |= dispatch(s, &server, &session, card::Event::DialogChanged { open: false }, tx);
    }
    changed
}

fn dialog_open(s: &App) -> bool {
    s.settings_open() || !s.kernel.overlays.is_empty()
}

fn dispatch(s: &mut App, server: &ServerKey, session: &str, event: card::Event, tx: &mut Tx) -> bool {
    let (mounted, subject, before, mut issued) = {
        let st = s.kernel.slots.get(&LOCATION_MISSING);
        if let Some((sub, card)) = st
            .card
            .as_ref()
            .filter(|(sub, _)| sub.same_target(sync::Kind::Session, server, session))
        {
            (true, sub.clone(), card.clone(), st.issued)
        } else if let Some((sub, card)) = st
            .running
            .iter()
            .find(|(sub, _)| sub.same_target(sync::Kind::Session, server, session))
        {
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
        if let Some((_, card)) = st
            .card
            .as_mut()
            .filter(|(sub, _)| sub.same_target(sync::Kind::Session, server, session))
        {
            *card = next;
        } else if let Some(at) = st
            .running
            .iter()
            .position(|(sub, _)| sub.same_target(sync::Kind::Session, server, session))
        {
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
                        card::Source::Worktree
                            if subject.project.as_deref().is_some_and(opencode_kit::model::project_git) =>
                        {
                            WORKTREE
                        }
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
                let picked: OnPick = Rc::new(move |h: &mut dyn ProjectsHost, directory: String, tx: &mut Tx| {
                    h.session_location_picked(attempt, Some(directory), tx);
                });
                let cancelled: OnCancel = Rc::new(move |h: &mut dyn ProjectsHost, tx: &mut Tx| {
                    h.session_location_picked(attempt, None, tx);
                });
                crate::projects::remote_picker::pick_settling(
                    s,
                    &server,
                    t!("session.location.choose").to_owned(),
                    tx,
                    picked,
                    Some(cancelled),
                );
            }
            card::Effect::MoveRun { attempt, directory } => run_move(s, &subject, attempt, directory),
        }
    }
    true
}

fn run_create(s: &mut App, subject: &Subject, attempt: Attempt) {
    let (server, session) = (subject.server.clone(), subject.id.clone());
    let checkout = subject
        .project
        .as_ref()
        .and_then(|id| s.project(id))
        .map(|p| (p.id.clone(), p.directory.clone()));
    if !s.live() || !same_peer_key(&server, s.checkout.active_untracked()) {
        return fail_later(s, server, session, attempt);
    }
    s.job_async(move |srv| async move {
        let made = match checkout.as_ref() {
            Some((project, from)) => srv.create_worktree(project, from, None).await,
            None => Err(WireError::new(
                "POST",
                "/api/worktree",
                WireKind::Other(t!("common.requestFailed").to_owned()),
            )),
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
            let _dispatched = dispatch(s, &server, &session, event, tx);
        }) as Apply
    });
}

fn run_move(s: &mut App, subject: &Subject, attempt: Attempt, directory: String) {
    let (server, session) = (subject.server.clone(), subject.id.clone());
    if !s.live() || !same_peer_key(&server, s.checkout.active_untracked()) {
        return fail_later(s, server, session, attempt);
    }
    s.job_async(move |srv| async move {
        let result = srv
            .move_session_within(&session, &directory, Duration::from_secs_f64(card::MOVE_TIMEOUT))
            .await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let event = match result {
                Ok(()) => {
                    let _moved = moved(s, &session, &directory);
                    s.fetch_info(&session);
                    card::Event::MoveSucceeded { attempt, now: *s.clock }
                }
                Err(e) => card::Event::MoveFailed { attempt, failure: failure(e), dialog_open: dialog_open(s) },
            };
            let _dispatched = dispatch(s, &server, &session, event, tx);
        }) as Apply
    });
}

fn fail_later(s: &App, server: ServerKey, session: String, attempt: Attempt) {
    s.later(Box::new(move |s: &mut App, tx: &mut Tx| {
        let failure = card::Failure::Said(t!("common.requestFailed").to_owned());
        let open = dialog_open(s);
        let _dispatched = dispatch(s, &server, &session, card::Event::MoveFailed { attempt, failure, dialog_open: open }, tx);
    }));
}

fn failure(e: WireError) -> card::Failure {
    match e.kind {
        WireKind::TimedOut => card::Failure::NoReply,
        WireKind::Status { message: Some(m), .. } | WireKind::Other(m) => card::Failure::Said(m),
        _ => card::Failure::Said(e.to_string()),
    }
}

/// Move to `directory`, the project's own checkout.
pub(crate) fn move_to(s: &mut App, directory: String, tx: &mut Tx) {
    if let Some((server, session)) = active_session(s) {
        let now = *s.clock;
        let _dispatched = dispatch(s, &server, &session, card::Event::MoveRoot { directory, now }, tx);
    }
}

/// Choose directory: the folder picker opens.
pub(crate) fn choose_directory(s: &mut App, tx: &mut Tx) {
    if let Some((server, session)) = active_session(s) {
        let _dispatched = dispatch(s, &server, &session, card::Event::ChooseRequested, tx);
    }
}

/// `picker.settled`: the folder picked, or none.
pub(super) fn picker_settled(s: &mut App, attempt: Attempt, directory: Option<String>, tx: &mut Tx) {
    if let Some((server, session)) = active_session(s) {
        let (open, now) = (dialog_open(s), *s.clock);
        let _dispatched = dispatch(
            s,
            &server,
            &session,
            card::Event::PickerSettled { attempt, directory, dialog_open: open, now },
            tx,
        );
    }
}

/// Choose worktree: opens the worktree step omitting the session's missing folder.
pub(crate) fn choose_worktree(s: &mut App, tx: &mut Tx) {
    let Some((subject, card)) = s.kernel.slots.get(&LOCATION_MISSING).card.clone() else {
        return;
    };
    if subject.kind != sync::Kind::Session
        || !same_peer_key(&subject.server, s.checkout.active_untracked())
    {
        return;
    }
    let Some(project) = subject.project.filter(|id| !card.disabled() && s.project(id).is_some())
    else {
        return;
    };
    crate::project_switcher::open_worktree_dialog(s, &project, subject.directory, tx);
}

/// Applies the chosen worktree row (create new worktree or move to existing directory).
pub(super) fn worktree_picked(s: &mut App, pick: WorktreePick, tx: &mut Tx) {
    let Some((server, session)) = active_session(s) else {
        return;
    };
    let directory = match pick {
        WorktreePick::Create => None,
        WorktreePick::Directory(directory) => Some(directory),
    };
    let now = *s.clock;
    let _dispatched = dispatch(s, &server, &session, card::Event::MoveWorktree { directory, now }, tx);
}

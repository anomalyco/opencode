//! Deferred project actions, remote-picker request payloads, and single-category `ReplayBatch`
//! draining for the split `wasm32` `switcher` chunk (`all(target_arch = "wasm32",
//! rune_wasm_split)`).

#![deny(unsafe_code)]

use std::collections::VecDeque;

use opencode_feature_projects::remote_picker::{OnCancel, OnPick};
use opencode_kit::model::{LocationInfo, Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::SWITCHER_SPLIT;
use super::lazy::{is_stale, request_load, request_remote_picker, schedule_poll_now};
use super::origin::{ServerOrigin, UiOrigin, capture_picker_origin, surface_is_clear};
use super::projects::ProjectsVtable;
use crate::servers::runtime;
use crate::surfaces::split::{LoadPhase, push_bounded, toast_load_failure};
use crate::{App, Route};

const PROJECTS_SURFACE: &str = "Projects";

pub(super) enum PendingRemotePicker {
    OpenDialog { stay_in_settings: bool },
    Pick { server: ServerKey, title: String, on_pick: OnPick, on_cancel: Option<OnCancel> },
}

impl PendingRemotePicker {
    pub(super) fn title(&self) -> Option<&str> {
        match self {
            Self::OpenDialog { .. } => None,
            Self::Pick { title, .. } if !title.is_empty() => Some(title.as_str()),
            Self::Pick { .. } => None,
        }
    }

    pub(super) fn into_stale(self) -> (Option<String>, Option<OnCancel>) {
        match self {
            Self::OpenDialog { .. } => (None, None),
            Self::Pick { title, on_cancel, .. } => ((!title.is_empty()).then_some(title), on_cancel),
        }
    }

    pub(super) fn take_cancel(self) -> Option<OnCancel> {
        match self {
            Self::OpenDialog { .. } => None,
            Self::Pick { on_cancel, .. } => on_cancel,
        }
    }

    pub(super) fn replay(self, s: &mut App, m: ProjectsVtable, tx: &mut Tx) {
        match self {
            Self::OpenDialog { stay_in_settings } => (m.open_project_dialog)(s, stay_in_settings, tx),
            Self::Pick { server, title, on_pick, on_cancel } => {
                (m.pick_remote)(s, &server, title, tx, on_pick, on_cancel);
            }
        }
    }
}

pub(super) fn run_cancel(s: &mut App, cancel: Option<OnCancel>, tx: Option<&mut Tx>) {
    let Some(cancel) = cancel else { return };
    match tx {
        Some(tx) => cancel(s, tx),
        None => {
            let mut tmp = Tx::default();
            cancel(s, &mut tmp);
        }
    }
}

pub(super) struct PendingReply {
    server_origin: ServerOrigin,
    requested: String,
    location: Box<LocationInfo>,
    projects: Vec<Project>,
    session: Option<Box<SessionInfo>>,
}

pub(super) enum ProjectOpKind {
    ImportSession { directory: String },
    HideProject { id: String },
    CloseProject { id: String },
    OpenProjectSettings { id: String },
}

struct PendingProjectOp {
    server_origin: ServerOrigin,
    kind: ProjectOpKind,
    ui: UiOrigin,
}

pub(super) enum HomeFilterKind {
    Toggle(String),
    Clear,
}

struct PendingHomeFilter {
    kind: HomeFilterKind,
    ui: UiOrigin,
}

/// Single highest-priority eligible category popped per poll without dropping lower-priority work.
enum ReplayBatch {
    Replies(Vec<PendingReply>),
    ProjectOp(Box<PendingProjectOp>),
    HomeFilter(Box<PendingHomeFilter>),
}

#[derive(Default)]
pub(super) struct PendingProjects {
    replies: VecDeque<PendingReply>,
    ops: VecDeque<PendingProjectOp>,
    filters: VecDeque<PendingHomeFilter>,
}

impl PendingProjects {
    pub(super) fn has_pending(&self) -> bool {
        !self.replies.is_empty() || !self.ops.is_empty() || !self.filters.is_empty()
    }

    pub(super) fn has_explicit(&self) -> bool {
        !self.ops.is_empty() || !self.filters.is_empty()
    }

    pub(super) fn drain_on_failure(&mut self, stale: bool) -> (Vec<PendingReply>, bool) {
        let had_explicit = self.has_explicit();
        self.ops.clear();
        self.filters.clear();
        let replies = if stale { self.replies.drain(..).collect() } else { Vec::new() };
        (replies, had_explicit)
    }

    fn prune(&mut self, s: &App) -> (bool, Vec<PendingReply>) {
        let mut dropped = Vec::new();
        let before = (self.replies.len(), self.ops.len(), self.filters.len());
        let mut kept_replies = VecDeque::with_capacity(self.replies.len());
        while let Some(r) = self.replies.pop_front() {
            if r.server_origin.is_live_and_signed_in() {
                kept_replies.push_back(r);
            } else {
                dropped.push(r);
            }
        }
        self.replies = kept_replies;
        self.ops.retain(|op| op.server_origin.is_live_and_signed_in() && op.ui.is_valid(s, false));
        self.filters.retain(|f| f.ui.is_valid(s, false));
        let changed = (self.replies.len(), self.ops.len(), self.filters.len()) != before;
        (changed, dropped)
    }

    fn pop_batch(&mut self, s: &App) -> Option<ReplayBatch> {
        if !self.replies.is_empty() {
            return Some(ReplayBatch::Replies(self.replies.drain(..).collect()));
        }
        if let Some(front) = self.ops.front() {
            if surface_is_clear(s, front.ui.settings_open) {
                return self.ops.pop_front().map(|op| ReplayBatch::ProjectOp(Box::new(op)));
            }
            return None;
        }
        if let Some(front) = self.filters.front()
            && surface_is_clear(s, front.ui.settings_open)
        {
            return self.filters.pop_front().map(|f| ReplayBatch::HomeFilter(Box::new(f)));
        }
        None
    }

    fn has_eligible(&self, s: &App) -> bool {
        self.replies.iter().any(|r| r.server_origin.is_live_and_signed_in())
            || self.ops.front().is_some_and(|op| {
                op.server_origin.is_live_and_signed_in()
                    && op.ui.is_valid(s, false)
                    && surface_is_clear(s, op.ui.settings_open)
            })
            || (self.ops.is_empty()
                && self.filters.front().is_some_and(|f| {
                    f.ui.is_valid(s, false) && surface_is_clear(s, f.ui.settings_open)
                }))
    }
}

pub(super) fn enqueue_pick_remote(
    s: &mut App,
    server: &ServerKey,
    title: String,
    on_pick: OnPick,
    on_cancel: Option<OnCancel>,
    tx: &mut Tx,
) {
    let Some(origin) = capture_picker_origin(s, server) else {
        run_cancel(s, on_cancel, Some(tx));
        return;
    };
    tx.instant();
    request_remote_picker(s, PendingRemotePicker::Pick { server: server.clone(), title, on_pick, on_cancel }, origin, false, tx);
}

pub(super) fn enqueue_open_dialog(s: &mut App, server: ServerKey, stay_in_settings: bool, tx: &mut Tx) {
    let Some(origin) = capture_picker_origin(s, &server) else { return };
    tx.instant();
    request_remote_picker(s, PendingRemotePicker::OpenDialog { stay_in_settings }, origin, stay_in_settings, tx);
}

pub(super) fn enqueue_op(s: &mut App, server: &ServerKey, kind: ProjectOpKind, tx: &mut Tx) {
    if is_stale(s) {
        toast_load_failure(s, PROJECTS_SURFACE, true);
        return;
    }
    let Some(server_origin) = ServerOrigin::capture_for(s, server) else { return };
    let ui = UiOrigin::capture(s, false);
    let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
    let _evicted = push_bounded(&mut st.lazy.projects.ops, PendingProjectOp { server_origin, kind, ui });
    request_load(s, true, true, Some(tx));
}

pub(super) fn enqueue_filter(s: &mut App, kind: HomeFilterKind, tx: &mut Tx) {
    if is_stale(s) {
        toast_load_failure(s, PROJECTS_SURFACE, true);
        return;
    }
    let ui = UiOrigin::capture(s, true);
    let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
    let _evicted = push_bounded(&mut st.lazy.projects.filters, PendingHomeFilter { kind, ui });
    request_load(s, true, true, Some(tx));
}

pub(super) fn enqueue_reply(
    s: &mut App,
    requested: &str,
    location: LocationInfo,
    projects: Vec<Project>,
    session: Option<SessionInfo>,
    tx: &mut Tx,
) {
    let server_origin = ServerOrigin::capture_active(s);
    if is_stale(s) || !server_origin.is_live_and_signed_in() {
        crate::projects::registration_finished(s, requested);
        return;
    }
    let reply = PendingReply {
        server_origin,
        requested: requested.to_owned(),
        location: Box::new(location),
        projects,
        session: session.map(Box::new),
    };
    let evicted = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        push_bounded(&mut st.lazy.projects.replies, reply)
    };
    if let Some(old) = evicted {
        finish_dropped_replies(s, vec![old]);
    }
    request_load(s, false, false, Some(tx));
}

fn with_pending<R>(s: &mut App, f: impl FnOnce(&App, &mut PendingProjects) -> R) -> R {
    let mut queue = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT)
        .map(|st| std::mem::take(&mut st.lazy.projects))
        .unwrap_or_default();
    let out = f(s, &mut queue);
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) {
        st.lazy.projects = queue;
    }
    out
}

pub(super) fn finish_dropped_replies(s: &mut App, replies: Vec<PendingReply>) {
    for r in replies {
        if !r.server_origin.matches_server(s) {
            continue;
        }
        let server = r.server_origin.requested;
        let requested = r.requested;
        let _done = runtime::with_server(s, &server, |app| {
            crate::projects::registration_finished(app, &requested);
        });
    }
}

pub(super) fn prune_only(s: &mut App) -> bool {
    let (changed, dropped) = with_pending(s, |app, q| q.prune(app));
    if !dropped.is_empty() {
        finish_dropped_replies(s, dropped);
    }
    changed
}

pub(super) fn drain_replies(s: &mut App, m: ProjectsVtable, tx: &mut Tx) -> bool {
    let (changed, dropped, replies) = with_pending(s, |app, q| {
        let (changed, dropped) = q.prune(app);
        let replies: Vec<PendingReply> = q.replies.drain(..).collect();
        (changed, dropped, replies)
    });
    if !dropped.is_empty() {
        finish_dropped_replies(s, dropped);
    }
    if replies.is_empty() {
        return changed;
    }
    replay_batch(s, m, ReplayBatch::Replies(replies), tx) || changed
}

pub(super) fn drain_ready(s: &mut App, m: ProjectsVtable, tx: &mut Tx) -> bool {
    let (changed, dropped, batch) = with_pending(s, |app, q| {
        let (changed, dropped) = q.prune(app);
        let batch = q.pop_batch(app);
        (changed, dropped, batch)
    });
    if !dropped.is_empty() {
        finish_dropped_replies(s, dropped);
    }
    let replayed = batch.is_some_and(|b| replay_batch(s, m, b, tx));
    schedule_if_eligible(s);
    changed || replayed
}

pub(super) fn schedule_if_eligible(s: &App) {
    let eligible = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .is_some_and(|st| st.phase == LoadPhase::Initialized && st.lazy.projects.has_eligible(s));
    if eligible {
        schedule_poll_now(s);
    }
}

fn replay_batch(s: &mut App, m: ProjectsVtable, batch: ReplayBatch, tx: &mut Tx) -> bool {
    match batch {
        ReplayBatch::Replies(replies) => replay_replies(s, m, replies, tx),
        ReplayBatch::ProjectOp(op) => replay_op(s, m, *op, tx),
        ReplayBatch::HomeFilter(filter) => replay_filter(s, m, *filter, tx),
    }
}

fn replay_replies(s: &mut App, m: ProjectsVtable, replies: Vec<PendingReply>, tx: &mut Tx) -> bool {
    let mut ran = false;
    for r in replies {
        if !r.server_origin.matches_server(s) {
            continue;
        }
        let origin = r.server_origin;
        let requested = r.requested;
        let location = *r.location;
        let projects = r.projects;
        let session = r.session.map(|b| *b);
        let did = runtime::with_server(s, &origin.requested, |app| {
            if !origin.matches_active(app) {
                return false;
            }
            let pid = location.project_id.clone();
            (m.apply_project_opened)(app, &requested, location, projects, session, tx);
            if !matches!(*app.route, Route::Home) {
                app.ensure_project_worktrees(&pid);
            }
            true
        });
        ran |= did == Some(true);
    }
    ran
}

fn replay_op(s: &mut App, m: ProjectsVtable, op: PendingProjectOp, tx: &mut Tx) -> bool {
    if !op.ui.is_valid(s, false) || !surface_is_clear(s, op.ui.settings_open) || !op.server_origin.matches_server(s) {
        return false;
    }
    let origin = op.server_origin;
    match op.kind {
        ProjectOpKind::ImportSession { directory } => {
            runtime::with_server(s, &origin.requested, |app| {
                if !origin.matches_active(app) {
                    return false;
                }
                (m.import_session)(app, &directory, tx);
                true
            }) == Some(true)
        }
        ProjectOpKind::HideProject { id } => {
            runtime::with_server(s, &origin.requested, |app| {
                if !origin.matches_active(app) {
                    return false;
                }
                (m.hide_project)(app, &id, tx);
                true
            }) == Some(true)
        }
        ProjectOpKind::CloseProject { id } => {
            (m.close_project)(s, &origin.requested, &id, tx);
            true
        }
        ProjectOpKind::OpenProjectSettings { id } => {
            (m.open_project_settings)(s, &origin.requested, &id, tx);
            true
        }
    }
}

fn replay_filter(s: &mut App, m: ProjectsVtable, filter: PendingHomeFilter, tx: &mut Tx) -> bool {
    if !filter.ui.is_valid(s, false) || !surface_is_clear(s, filter.ui.settings_open) {
        return false;
    }
    match filter.kind {
        HomeFilterKind::Toggle(id) => (m.toggle_home_project)(s, &id, tx),
        HomeFilterKind::Clear => (m.clear_home_project)(s, tx),
    }
    true
}

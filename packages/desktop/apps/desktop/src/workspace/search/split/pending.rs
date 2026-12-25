//! Deferred project actions, remote-picker request payloads, and single-category `ReplayBatch`
//! draining for the split `wasm32` `project_switcher` and `remote_picker` chunks
//! (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::collections::VecDeque;

use opencode_feature_projects::remote_picker::{OnCancel, OnPick};
use opencode_kit::servers::ServerKey;
use rune::tracked::Paused;
use rune::{Tracked, Tx};

use super::origin::{ServerOrigin, UiOrigin, capture_picker_origin, surface_is_clear};
use super::project_split::{self, ProjectSwitcherModule};
use super::projects::ProjectsVtable;
use super::remote_split::{RemotePickerModule, request_remote_picker};
use super::{ProjectAction, SWITCHER_SPLIT};
use crate::{App, Source};
use crate::servers::runtime;
use crate::surfaces::split::{LoadPhase, push_bounded, toast_load_failure};

const PROJECTS_SURFACE: &str = "Projects";

pub(super) enum PendingProjectOpen {
    OpenNow,
    Toggle,
    Worktrees(String),
    WorktreeDialog { project: String, omit: String },
    GitLocation(bool),
}

impl PendingProjectOpen {
    pub(super) fn replay(self, s: &mut App, m: ProjectSwitcherModule, tx: &mut Tx) {
        match self {
            Self::OpenNow => (m.open_now)(s),
            Self::Toggle => (m.action)(s, ProjectAction::Toggle, tx),
            Self::Worktrees(project) => (m.action)(s, ProjectAction::Worktrees(&project), tx),
            Self::WorktreeDialog { project, omit } => {
                (m.action)(s, ProjectAction::WorktreeDialog { project: &project, omit }, tx);
            }
            Self::GitLocation(base) => (m.action)(s, ProjectAction::GitLocation(base), tx),
        }
    }
}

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

    pub(super) fn replay(self, s: &mut App, m: RemotePickerModule, tx: &mut Tx) {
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

pub(super) enum ProjectOpKind {
    ImportSession { directory: String },
    HideProject { id: String },
    CloseProject { id: String },
    OpenProjectSettings { id: String },
}

fn foreground_server(s: &App) -> ServerKey {
    let _paused = Paused::new();
    if matches!(Tracked::untracked(&s.source), Source::Live { .. }) {
        runtime::desired(s)
    } else {
        s.checkout.active_untracked().clone()
    }
}

struct PendingProjectOp {
    server_origin: ServerOrigin,
    /// Permanent foreground server (`runtime::desired` when live), unaffected by temporary
    /// `runtime::with_server` checkouts such as Home's parked-server project row menu.
    foreground: ServerKey,
    foreground_origin: Option<ServerOrigin>,
    checkout_version: u64,
    kind: ProjectOpKind,
    ui: UiOrigin,
}

impl PendingProjectOp {
    fn is_valid(&self, s: &App) -> bool {
        if !self.server_origin.matches_shallow(s) || !self.ui.is_valid(s, false) {
            return false;
        }
        let fg = foreground_server(s);
        if fg != self.foreground || !runtime::same_peer_key(&fg, &self.foreground) {
            return false;
        }
        if *s.checkout.active_untracked() != self.foreground && s.checkout.version() != self.checkout_version {
            return false;
        }
        match &self.foreground_origin {
            Some(origin) => origin.matches_shallow(s),
            None => true,
        }
    }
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
    ProjectOp(Box<PendingProjectOp>),
    HomeFilter(Box<PendingHomeFilter>),
}

#[derive(Default)]
pub(super) struct PendingProjects {
    ops: VecDeque<PendingProjectOp>,
    filters: VecDeque<PendingHomeFilter>,
}

impl PendingProjects {
    pub(super) fn has_pending(&self) -> bool {
        !self.ops.is_empty() || !self.filters.is_empty()
    }

    pub(super) fn clear(&mut self) -> bool {
        let had = self.has_pending();
        self.ops.clear();
        self.filters.clear();
        had
    }

    /// Preserves queued actions across a retryable transient failure while a visible Retry modal
    /// is shown; clears immediately on `SplitError::Stale` or headless (no-Retry) failure so
    /// actions are never stranded. Returns `true` when at least one queued action was discarded.
    pub(super) fn drain_on_failure(&mut self, stale: bool, has_visible_retry: bool) -> bool {
        if !stale && has_visible_retry {
            return false;
        }
        self.clear()
    }

    fn prune(&mut self, s: &App) -> bool {
        let before = (self.ops.len(), self.filters.len());
        self.ops.retain(|op| op.is_valid(s));
        self.filters.retain(|f| f.ui.is_valid(s, false));
        (self.ops.len(), self.filters.len()) != before
    }

    fn pop_batch(&mut self, s: &App) -> Option<ReplayBatch> {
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
        if let Some(op) = self.ops.iter().find(|op| op.is_valid(s)) {
            return surface_is_clear(s, op.ui.settings_open);
        }
        self.filters
            .iter()
            .find(|f| f.ui.is_valid(s, false))
            .is_some_and(|f| surface_is_clear(s, f.ui.settings_open))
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
    request_remote_picker(
        s,
        PendingRemotePicker::Pick { server: server.clone(), title, on_pick, on_cancel },
        origin,
        false,
        tx,
    );
}

pub(super) fn enqueue_open_dialog(s: &mut App, server: ServerKey, stay_in_settings: bool, tx: &mut Tx) {
    let Some(origin) = capture_picker_origin(s, &server) else { return };
    tx.instant();
    request_remote_picker(s, PendingRemotePicker::OpenDialog { stay_in_settings }, origin, stay_in_settings, tx);
}

pub(super) fn enqueue_op(s: &mut App, server: &ServerKey, kind: ProjectOpKind, tx: &mut Tx) {
    if project_split::is_stale(s) {
        toast_load_failure(s, PROJECTS_SURFACE, true);
        return;
    }
    let Some(server_origin) = ServerOrigin::capture_for(s, server) else { return };
    let foreground = foreground_server(s);
    let foreground_origin = if foreground == *server {
        Some(server_origin.clone())
    } else {
        ServerOrigin::capture_for(s, &foreground)
    };
    let checkout_version = s.checkout.version();
    let ui = {
        let _paused = Paused::new();
        UiOrigin::capture(s, false)
    };
    let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
    let _evicted = push_bounded(
        &mut st.project.projects.ops,
        PendingProjectOp { server_origin, foreground, foreground_origin, checkout_version, kind, ui },
    );
    project_split::request_load(s, Some(tx));
}

pub(super) fn enqueue_filter(s: &mut App, kind: HomeFilterKind, tx: &mut Tx) {
    if project_split::is_stale(s) {
        toast_load_failure(s, PROJECTS_SURFACE, true);
        return;
    }
    let ui = {
        let _paused = Paused::new();
        UiOrigin::capture(s, true)
    };
    let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
    let _evicted = push_bounded(&mut st.project.projects.filters, PendingHomeFilter { kind, ui });
    project_split::request_load(s, Some(tx));
}

fn with_pending<R>(s: &mut App, f: impl FnOnce(&App, &mut PendingProjects) -> R) -> R {
    let mut queue = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT)
        .map(|st| std::mem::take(&mut st.project.projects))
        .unwrap_or_default();
    let out = f(s, &mut queue);
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) {
        st.project.projects = queue;
    }
    out
}

pub(super) fn prune_only(s: &mut App) -> bool {
    with_pending(s, |app, q| q.prune(app))
}

pub(super) fn drain_ready(s: &mut App, m: ProjectsVtable, tx: &mut Tx) -> bool {
    let (changed, batch) = with_pending(s, |app, q| {
        let changed = q.prune(app);
        let batch = q.pop_batch(app);
        (changed, batch)
    });
    let replayed = batch.is_some_and(|b| replay_batch(s, m, b, tx));
    schedule_if_eligible(s);
    changed || replayed
}

pub(super) fn schedule_if_eligible(s: &App) {
    let eligible = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .is_some_and(|st| st.project.phase == LoadPhase::Initialized && st.project.projects.has_eligible(s));
    if eligible {
        project_split::schedule_poll_now(s);
    }
}

fn replay_batch(s: &mut App, m: ProjectsVtable, batch: ReplayBatch, tx: &mut Tx) -> bool {
    match batch {
        ReplayBatch::ProjectOp(op) => replay_op(s, m, *op, tx),
        ReplayBatch::HomeFilter(filter) => replay_filter(s, m, *filter, tx),
    }
}

fn replay_op(s: &mut App, m: ProjectsVtable, op: PendingProjectOp, tx: &mut Tx) -> bool {
    if !op.is_valid(s) || !surface_is_clear(s, op.ui.settings_open) || !op.server_origin.matches_server(s) {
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

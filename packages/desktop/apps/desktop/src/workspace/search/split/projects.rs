//! `Copy` vtable and split dispatch entrypoints for `opencode-feature-projects` across
//! `#[rune::split("switcher")]` (project management and session import) and
//! `#[rune::split("remote_picker")]` (remote directory picker, project dialog, and
//! `ProjectsJob::{Remote, Local}`).
//!
//! On native desktop and unsplit web builds, every entrypoint resolves [`eager_module`]
//! synchronously in zero frames. On split `wasm32` (`all(target_arch = "wasm32",
//! rune_wasm_split)`), calls route to the matching chunk's loaded vtable once initialized or defer
//! through [`pending`] until that chunk loads.

#![deny(unsafe_code)]

use opencode_feature_projects::remote_picker::{OnCancel, OnPick};
use opencode_feature_projects::{FileDialogDone, FolderDialogDone, ProjectsJob};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_switcher::SwitcherPhase;
use opencode_kit::servers::ServerKey;
use rune::{FileDialogOptions, Tx};

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use super::eager_module;
use super::ready_module;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::{lazy, pending, remote_split};
use crate::App;

pub(super) type PickRemoteFn = fn(&mut App, &ServerKey, String, &mut Tx, OnPick, Option<OnCancel>);

/// Plain-function-pointer sub-vtable returned inside `SwitcherModule` across `#[rune::split("switcher")]`.
#[derive(Clone, Copy)]
pub(super) struct ProjectsVtable {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) pick_remote: PickRemoteFn,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) open_project_dialog: fn(&mut App, bool, &mut Tx),
    pub(super) import_session: fn(&mut App, &str, &mut Tx),
    pub(super) hide_project: fn(&mut App, &str, &mut Tx),
    pub(super) close_project: fn(&mut App, &ServerKey, &str, &mut Tx),
    pub(super) open_project_settings: fn(&mut App, &ServerKey, &str, &mut Tx),
    pub(super) toggle_home_project: fn(&mut App, &str, &mut Tx),
    pub(super) clear_home_project: fn(&mut App, &mut Tx),
    pub(super) spawn_job: fn(&mut App, ProjectsJob),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) open_folder_dialog: fn(FileDialogOptions, &mut Tx, FolderDialogDone),
    pub(super) open_file_dialog: fn(FileDialogOptions, &mut Tx, FileDialogDone),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) before_open_project_dialog: fn(&mut App) -> bool,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) open_settings_project: fn(&mut App, &str, &mut Tx),
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn begin_replace_switcher(s: &mut App, seed_switcher: bool, tx: &mut Tx) -> bool {
    let had = s.kernel.slots.try_untracked(&super::SWITCHER_SPLIT).is_some_and(|st| st.lazy.pending_target().is_some());
    if !had {
        return false;
    }
    let restore = lazy::cancel_pending_for_sibling(s);
    if tx.focused().is_some_and(|k| matches!(k, "switcher-split-retry" | "switcher-split-reload" | "switcher-split-close")) {
        tx.blur();
    }
    if !seed_switcher || !matches!(s.kernel.slots.untracked(&super::SWITCHER).phase, SwitcherPhase::Closed) {
        return false;
    }
    match restore {
        Some((restore_composer, restore_focus)) => {
            s.kernel.slots.get_mut(&super::SWITCHER).phase = SwitcherPhase::Dispatching {
                restore_composer,
                restore_focus,
            };
            true
        }
        None => false,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn end_replace_switcher(s: &mut App, seeded: bool) {
    if seeded && matches!(s.kernel.slots.untracked(&super::SWITCHER).phase, SwitcherPhase::Dispatching { .. }) {
        s.kernel.slots.get_mut(&super::SWITCHER).phase = SwitcherPhase::Closed;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn spawn_import_job_impl(s: &mut App, job: ProjectsJob) {
    if let ProjectsJob::ImportSession { attempt, payload, token } = job {
        s.job_async(move |srv| async move {
            let reply = opencode_feature_projects::execute_import(&srv, attempt, payload, token).await;
            Box::new(move |s: &mut App, tx: &mut Tx| opencode_feature_projects::apply_reply(s, reply, tx))
                as crate::jobs::Apply
        });
    }
}

pub(super) fn build_vtable() -> ProjectsVtable {
    ProjectsVtable {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        pick_remote: |s, server, title, tx, on_pick, on_cancel| {
            opencode_feature_projects::remote_picker::pick_settling(s, server, title, tx, on_pick, on_cancel);
        },
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        open_project_dialog: |s, stay_in_settings, tx| {
            if stay_in_settings {
                opencode_feature_projects::open_project_dialog_in_settings(s, tx);
            } else {
                opencode_feature_projects::open_project_dialog(s, tx);
            }
        },
        import_session: |s, dir, tx| opencode_feature_projects::import::import_session(s, dir, tx),
        hide_project: crate::projects::hide_project_impl,
        close_project: crate::projects::close_project_impl,
        open_project_settings: crate::projects::open_project_settings_impl,
        toggle_home_project: |s, id, tx| opencode_feature_projects::toggle_home_project(s, id, tx),
        clear_home_project: |s, tx| opencode_feature_projects::clear_home_project(s, tx),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        spawn_job: crate::projects::spawn_job_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        spawn_job: spawn_import_job_impl,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        open_folder_dialog: crate::projects::open_folder_dialog_impl,
        open_file_dialog: crate::projects::open_file_dialog_impl,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        before_open_project_dialog: crate::projects::before_open_project_dialog_impl,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        open_settings_project: crate::projects::open_settings_project_impl,
    }
}

pub(crate) fn pick_remote_dir(
    s: &mut App,
    server: &ServerKey,
    title: String,
    on_pick: OnPick,
    on_cancel: Option<OnCancel>,
    tx: &mut Tx,
) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.pick_remote)(s, server, title, tx, on_pick, on_cancel);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = remote_split::ready_module(s) {
        let seeded = begin_replace_switcher(s, false, tx);
        (m.pick_remote)(s, server, title, tx, on_pick, on_cancel);
        end_replace_switcher(s, seeded);
    } else {
        pending::enqueue_pick_remote(s, server, title, on_pick, on_cancel, tx);
    }
}

pub(crate) fn open_project_dialog(s: &mut App, stay_in_settings: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.open_project_dialog)(s, stay_in_settings, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = remote_split::ready_module(s) {
        let seeded = begin_replace_switcher(s, !stay_in_settings, tx);
        (m.open_project_dialog)(s, stay_in_settings, tx);
        end_replace_switcher(s, seeded);
    } else {
        let server = crate::servers::runtime::active(s).clone();
        pending::enqueue_open_dialog(s, server, stay_in_settings, tx);
    }
}

pub(crate) fn import_session(s: &mut App, directory: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.import_session)(s, directory, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.projects.import_session)(s, directory, tx);
    } else {
        let server = crate::servers::runtime::active(s).clone();
        pending::enqueue_op(s, &server, pending::ProjectOpKind::ImportSession { directory: directory.to_owned() }, tx);
    }
}

pub(crate) fn hide_project(s: &mut App, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.hide_project)(s, id, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.projects.hide_project)(s, id, tx);
    } else {
        let server = crate::servers::runtime::active(s).clone();
        pending::enqueue_op(s, &server, pending::ProjectOpKind::HideProject { id: id.to_owned() }, tx);
    }
}

pub(crate) fn close_project(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.close_project)(s, server, id, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.projects.close_project)(s, server, id, tx);
    } else {
        pending::enqueue_op(s, server, pending::ProjectOpKind::CloseProject { id: id.to_owned() }, tx);
    }
}

pub(crate) fn open_project_settings(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.open_project_settings)(s, server, id, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.projects.open_project_settings)(s, server, id, tx);
    } else {
        pending::enqueue_op(s, server, pending::ProjectOpKind::OpenProjectSettings { id: id.to_owned() }, tx);
    }
}

pub(crate) fn toggle_home_project(s: &mut App, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.toggle_home_project)(s, id, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.projects.toggle_home_project)(s, id, tx);
    } else {
        pending::enqueue_filter(s, pending::HomeFilterKind::Toggle(id.to_owned()), tx);
    }
}

pub(crate) fn clear_home_project(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().projects.clear_home_project)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.projects.clear_home_project)(s, tx);
    } else {
        pending::enqueue_filter(s, pending::HomeFilterKind::Clear, tx);
    }
}

pub(crate) fn spawn_projects_job(s: &mut App, job: ProjectsJob) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if matches!(job, ProjectsJob::Remote { .. } | ProjectsJob::Local { .. }) {
        if let Some(m) = remote_split::ready_module(s) {
            (m.spawn_job)(s, job);
        }
        return;
    }
    if let Some(m) = ready_module(s) {
        (m.projects.spawn_job)(s, job);
    }
}

pub(crate) fn open_folder_dialog(s: &mut App, options: FileDialogOptions, tx: &mut Tx, on_done: FolderDialogDone) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = remote_split::ready_module(s) {
        (m.open_folder_dialog)(options, tx, on_done);
    } else {
        on_done(s, Ok(None), tx);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    if let Some(m) = ready_module(s) {
        (m.projects.open_folder_dialog)(options, tx, on_done);
    } else {
        on_done(s, Ok(None), tx);
    }
}

pub(crate) fn open_file_dialog(s: &mut App, options: FileDialogOptions, tx: &mut Tx, on_done: FileDialogDone) {
    if let Some(m) = ready_module(s) {
        (m.projects.open_file_dialog)(options, tx, on_done);
    } else {
        on_done(s, Ok(None), tx);
    }
}

pub(crate) fn before_open_project_dialog(s: &mut App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { remote_split::ready_module(s).is_some_and(|m| (m.before_open_project_dialog)(s)) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ready_module(s).is_some_and(|m| (m.projects.before_open_project_dialog)(s)) }
}

pub(crate) fn open_settings_project(s: &mut App, dir: &str, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = remote_split::ready_module(s) {
        (m.open_settings_project)(s, dir, tx);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    if let Some(m) = ready_module(s) {
        (m.projects.open_settings_project)(s, dir, tx);
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn poll_projects(_s: &mut App, _tx: &mut Tx) -> bool {
    false
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn poll_projects(s: &mut App, tx: &mut Tx) -> bool {
    remote_split::poll(s, tx) | lazy::poll_if_pending(s, tx)
}

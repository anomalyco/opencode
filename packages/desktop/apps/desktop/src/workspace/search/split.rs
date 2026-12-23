//! Lazy Wasm split boundary (`#[rune::split("switcher")]`) for `opencode-feature-switcher`
//! (Search / Command Palette). The shared session search index (`search_index` /
//! `SessionSearchHost`) lives in `#[rune::split("session_search")]` via `index_split` so Home
//! queries load it without downloading `switcher.wasm`. The Project / Worktree switcher
//! (`Target::Project`, `opencode_feature_switcher::project`) and project-management / session-import
//! entrypoints (`ProjectsVtable`) live in `#[rune::split("project_switcher")]` via `project_split`,
//! and the Remote Server Directory Picker (`Target::RemotePicker`, `open_project_dialog`, and
//! `ProjectsJob::{Remote, Local}`) lives in `#[rune::split("remote_picker")]` via `remote_split`.
//!
//! `SessionSearch` (invalidation/version), `encode`, `parse_session_id`, `snippet_line_parts`,
//! overlay/command IDs, and mode/pick types stay in `main.wasm`. `SWITCHER`, `PROJECT_SWITCHER`,
//! `HOME_STATE`, and `REMOTE_PICKER` stay registered at startup (like `CONNECT` / `SETTINGS_*`)
//! for existing direct `StateSlots::get` readers; `PALETTE_COMMANDS_CACHE` and
//! `REMOTE_SEEDS_CACHE` insert lazily on chunk init, and no `dyn SwitcherHost` /
//! `dyn ProjectSwitcherHost` vtable is referenced from `main.wasm`. Native and unsplit `-Dev`
//! web builds return the eager `Copy` vtable synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `link_section` / `extern "C"` glue under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod index_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod modal;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod origin;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod project_split;
mod projects;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod remote_split;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_switcher::SwitcherPhase;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_switcher::project;
use opencode_feature_switcher::{Scope, SwitcherMode};
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::split::{SplitSlot, slot};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Tracked;
use rune::{Cx, El, KeyEvent, Tx, Waker};
use session_view::palette::Pal;

pub(crate) use projects::{
    before_open_project_dialog, clear_home_project, close_project, hide_project, import_session,
    open_file_dialog, open_folder_dialog, open_project_dialog, open_project_settings,
    open_settings_project, pick_remote_dir, poll_projects, spawn_projects_job, toggle_home_project,
};

use super::project_switcher::PROJECT_SWITCHER;
use super::switcher::SWITCHER;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::keymap::Bind;
use crate::App;
use crate::surfaces::split::LoadPhase;

/// Per-window split slot and pending open state for the `switcher` Wasm chunk (`0` new `App` fields).
pub(crate) static SWITCHER_SPLIT: Slot<SwitcherSplit> = Slot::new_untracked_mut();

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target { Switcher, Project, RemotePicker }

pub(crate) enum ProjectAction<'a> {
    Toggle, Worktrees(&'a str), WorktreeDialog { project: &'a str, omit: String }, DrillWorktrees(&'a str), GitLocation(bool),
}

pub(super) type FindSessionsFn = fn(&App, Scope, &str, usize) -> Vec<(i32, i64, Box<str>)>;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("switcher")]`.
#[derive(Clone, Copy)]
pub(crate) struct SwitcherModule {
    init_state: fn(&mut App),
    open_now: fn(&mut App, Target),
    open_mode: fn(&mut App, SwitcherMode, &mut Tx),
    close: fn(&mut App, bool, Target),
    close_with_tx: fn(&mut App, bool, &mut Tx, Target),
    key: fn(&mut App, &KeyEvent, &mut Tx, Target) -> bool,
    render: fn(&App, &Pal, &Cx<App>, Target) -> Vec<El>,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    project_action: fn(&mut App, ProjectAction<'_>, &mut Tx),
    restore_replied: fn(&mut App, String, bool, &str, &mut Tx),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    set_archived_on: fn(&mut App, &ServerKey, &ServerKey, &str, Option<i64>),
    poll: fn(&mut App, &mut Tx, bool) -> bool,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    poll_project: fn(&mut App) -> bool,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    poll_session_search: fn(&mut App, f64, &mut Tx) -> bool,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    rest_session_search: fn(&mut App),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    find_sessions: FindSessionsFn,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    session_search_building: fn(&App) -> bool,
    #[cfg(target_arch = "wasm32")]
    blur: fn(&mut App, Target) -> bool,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    projects: projects::ProjectsVtable,
}

/// Per-window loader slot, deferred open request, and wake state stored in [`SWITCHER_SPLIT`].
pub(crate) struct SwitcherSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<SwitcherModule>,
    waker: Option<Waker>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    project: project_split::ProjectSwitcherSplit,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    remote: remote_split::RemotePickerSplit,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    index: index_split::SessionSearchSplit,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for SwitcherSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_switcher_module), waker: None, phase: LoadPhase::Idle,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))] lazy: lazy::State::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))] project: project_split::ProjectSwitcherSplit::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))] remote: remote_split::RemotePickerSplit::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))] index: index_split::SessionSearchSplit::default(),
        }
    }
}

#[rune::split("switcher")]
pub(crate) async fn load_switcher_module() -> SwitcherModule {
    #[cfg(target_arch = "wasm32")]
    crate::workspace::search::unicode_split::request_unicode_ops();
    build_module()
}

fn open_mode_impl(s: &mut App, mode: SwitcherMode, tx: &mut Tx) {
    match mode {
        SwitcherMode::All => opencode_feature_switcher::open_file_search(s, tx),
        SwitcherMode::Sessions => opencode_feature_switcher::open_session_search(s, tx),
        SwitcherMode::Commands => opencode_feature_switcher::open_command_search(s, tx),
        SwitcherMode::QuickOpen => opencode_feature_switcher::open_quick_open(s, tx),
        SwitcherMode::Archived => opencode_feature_switcher::open_archived_search(s, tx),
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn project_action_impl(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
    match action {
        ProjectAction::Toggle => project::toggle(s, tx),
        ProjectAction::Worktrees(id) => project::open_worktrees(s, id, tx),
        ProjectAction::WorktreeDialog { project: id, omit } => project::open_worktree_dialog(s, id, omit, tx),
        ProjectAction::DrillWorktrees(id) => project::drill_worktrees(s, id, tx),
        ProjectAction::GitLocation(base) => project::open_git_location(s, base, tx),
    }
}

fn build_module() -> SwitcherModule {
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    opencode_feature_switcher::search_index::install_hooks();
    SwitcherModule {
        init_state: init_state_impl,
        open_now: |s, t| match t {
            Target::Switcher => opencode_feature_switcher::open(s),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::Project => project::open(s),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Target::Project | Target::RemotePicker => {}
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::RemotePicker => {}
        },
        open_mode: open_mode_impl,
        close: |s, r, t| match t {
            Target::Switcher => opencode_feature_switcher::close(s, r),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::Project => project::close(s, r),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Target::Project | Target::RemotePicker => {}
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::RemotePicker => {}
        },
        close_with_tx: |s, r, tx, t| match t {
            Target::Switcher => opencode_feature_switcher::close_with_tx(s, r, tx),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::Project => project::close_with_tx(s, r, tx),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Target::Project | Target::RemotePicker => {}
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::RemotePicker => {}
        },
        key: |s, ev, tx, t| match t {
            Target::Switcher => opencode_feature_switcher::key(s, ev, tx),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::Project => project::key(s, ev, tx),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Target::Project | Target::RemotePicker => false,
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::RemotePicker => false,
        },
        render: |s, p, cx, t| match t {
            Target::Switcher => opencode_feature_switcher::view(s, p, cx).into(),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::Project => project::view(s, p, cx).into(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Target::Project | Target::RemotePicker => Vec::new(),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            Target::RemotePicker => Vec::new(),
        },
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        project_action: project_action_impl,
        restore_replied: |s, id, ok, why, tx| opencode_feature_switcher::restore_replied(s, id, ok, why, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        set_archived_on: set_archived_on_impl,
        poll: |s, tx, local| opencode_feature_switcher::poll(s, tx, local),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        poll_project: |s| project::poll(s),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        poll_session_search: |s, now, tx| opencode_feature_switcher::poll_session_search(s, now, tx),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        rest_session_search: |s| opencode_feature_switcher::rest_session_search(s),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        find_sessions: |s, scope, q, limit| opencode_feature_switcher::find_sessions(s, scope, q, limit),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        session_search_building: |s| opencode_feature_switcher::session_search_building(s),
        #[cfg(target_arch = "wasm32")]
        blur: blur_impl,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        projects: projects::build_vtable(),
    }
}

fn init_state_impl(s: &mut App) {
    super::switcher::init_caches(s);
    if let Some(waker) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.waker.clone()) {
        s.kernel.slots.get_mut(&SWITCHER).set_waker(waker);
    }
}

fn set_archived_on_impl(s: &mut App, active: &ServerKey, server: &ServerKey, id: &str, archived: Option<i64>) {
    opencode_feature_switcher::SwitcherHost::switcher_mut(s).set_archived_on(
        active,
        server,
        id,
        archived,
        crate::servers::runtime::same_peer_key,
    );
}

#[cfg(target_arch = "wasm32")]
fn blur_impl(s: &mut App, target: Target) -> bool {
    match target {
        Target::Switcher if s.kernel.slots.try_untracked(&SWITCHER).is_some_and(|sw| sw.search.focused) => {
            s.kernel.slots.try_get_mut(&SWITCHER).is_some_and(|sw| { sw.search.focused = false; true })
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        Target::Project if s.kernel.slots.try_untracked(&PROJECT_SWITCHER).is_some_and(|ps| ps.search.focused) => {
            s.kernel.slots.try_get_mut(&PROJECT_SWITCHER).is_some_and(|ps| { ps.search.focused = false; true })
        }
        Target::Switcher | Target::Project | Target::RemotePicker => false,
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(super) fn eager_module() -> SwitcherModule { static MOD: OnceLock<SwitcherModule> = OnceLock::new(); *MOD.get_or_init(build_module) }

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed poll wake so chunk
/// completion and deadlines run even when `switcher.poll` is gated by `SKIP_SWITCHER_IDLE`).
pub(crate) fn setup_waker(s: &mut App, w: Waker) {
    rune::split::set_stale_build_waker(w.clone());
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        remote_split::setup_waker(s, w.clone());
        project_split::setup_waker(s, w.clone());
        index_split::setup_waker(s, w.clone());
        lazy::setup_waker(s, w);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        #[cfg(target_arch = "wasm32")]
        opencode_feature_switcher::search_index::install_hooks();
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        st.waker = Some(w.clone());
        st.slot.set_waker(w);
        (eager_module().init_state)(s);
        s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).phase = LoadPhase::Initialized;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<SwitcherModule> {
    let st = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn ready_module(_s: &App) -> Option<SwitcherModule> { Some(eager_module()) }

pub(super) fn direct_open(s: &App, target: Target) -> bool {
    match target {
        Target::Switcher => s.kernel.slots.get(&SWITCHER).is_open(),
        Target::Project => s.kernel.slots.get(&PROJECT_SWITCHER).is_open(),
        Target::RemotePicker => s.kernel.slots.get(&crate::projects::REMOTE_PICKER).is_open(),
    }
}

pub(crate) fn is_open(s: &App, target: Target) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { direct_open(s, target) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    match target {
        Target::RemotePicker => remote_split::is_open(s),
        Target::Project => project_split::is_open(s),
        Target::Switcher => {
            let split = s.kernel.slots.get(&SWITCHER_SPLIT);
            if split.phase == LoadPhase::Initialized { direct_open(s, Target::Switcher) } else { split.lazy.has_pending() }
        }
    }
}

pub(crate) fn render(s: &App, cx: &mut Cx<App>, target: Target) -> Vec<El> {
    if target == Target::RemotePicker {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        return remote_split::render(s, cx);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        return if direct_open(s, target) {
            opencode_feature_projects::remote_picker::view::view::<App>(s, &crate::palette::pal(s.dark(cx)), cx)
        } else {
            Vec::new()
        };
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if target == Target::Project {
        return project_split::render(s, cx);
    }
    if let Some(m) = ready_module(s) {
        return if direct_open(s, target) { (m.render)(s, &crate::palette::pal(s.dark(cx)), cx, target) } else { Vec::new() };
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { lazy::render_pending_modal(s, cx) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { Vec::new() }
}

pub(crate) fn dismiss(s: &mut App, tx: &mut Tx, target: Target) {
    tx.instant();
    if target == Target::RemotePicker {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        remote_split::dismiss(s, tx);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        opencode_feature_projects::remote_picker::close(s, tx);
        return;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if target == Target::Project {
        project_split::dismiss(s, tx);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().close_with_tx)(s, true, tx, target);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.close_with_tx)(s, true, tx, Target::Switcher); index_split::cancel_if_unwanted(s, Some(tx)); } else { lazy::cancel_pending(s, true, Some(tx)); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn switcher_open_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWITCHER).is_some_and(|sw| sw.is_open())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn key_opens_closed_switcher(s: &App, ev: &KeyEvent, tx: &Tx) -> bool {
    Bind::CommandSearch.matches_tx(ev, tx)
        || (!s.settings.unified_search() && Bind::FileOpen.matches_tx(ev, tx) && s.active_session_id().is_some() && !s.settings_open())
        || Bind::Palette.matches_tx(ev, tx)
        || Bind::SessionSearch.matches_tx(ev, tx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn begin_replace_siblings(s: &mut App, skip: Target, seed_switcher: bool, mut tx: Option<&mut Tx>) -> Option<bool> {
    let sw_had = skip != Target::Switcher && lazy::has_pending(s);
    let prj_had = skip != Target::Project && project_split::has_pending(s);
    let mut remote_sib = if skip != Target::RemotePicker { remote_split::take_pending_for_sibling(s) } else { None };
    let remote_had = remote_sib.is_some();
    if !sw_had && !prj_had && !remote_had {
        return None;
    }
    let composer_focused = Tracked::untracked(&s.composer).focused;
    let sw_restore = if sw_had { lazy::cancel_switcher_for_sibling(s) } else { None };
    let prj_restore = if prj_had { project_split::cancel_pending_for_sibling(s) } else { None };
    let remote_restore = remote_sib.as_mut().and_then(|sib| sib.restore.take());
    if let Some(sib) = remote_sib {
        remote_split::finish_sibling_cancel(s, sib, tx.as_deref_mut());
    }
    if let Some(t) = tx
        && t.focused().is_some_and(|k| {
            ((sw_had || prj_had) && matches!(k, "switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"))
                || (remote_had && matches!(k, "remote-picker-split-retry" | "remote-picker-split-reload" | "remote-picker-split-close"))
        })
    {
        t.blur();
    }
    let restore = sw_restore.or(prj_restore).or(remote_restore);
    let seeded = if seed_switcher && matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Closed) {
        match restore {
            Some((rc, restore_focus)) => {
                s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Dispatching {
                    restore_composer: rc || (skip != Target::RemotePicker && composer_focused),
                    restore_focus,
                };
                true
            }
            None => false,
        }
    } else {
        false
    };
    Some(seeded)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn end_replace_siblings(s: &mut App, seeded: Option<bool>, clear_composer: bool) {
    let Some(seeded) = seeded else { return };
    if seeded && matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Dispatching { .. }) {
        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Closed;
    }
    if clear_composer
        && Tracked::untracked(&s.composer).focused
        && (switcher_open_untracked(s) || s.kernel.slots.try_untracked(&PROJECT_SWITCHER).is_some_and(|ps| ps.is_open()))
    {
        s.composer.focused = false;
    }
}

pub(crate) fn open_now(s: &mut App, target: Target) {
    if target == Target::RemotePicker { return; }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open_now)(s, target);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if target == Target::Project {
        project_split::open_now(s);
    } else if let Some(m) = ready_module(s) {
        let seeded = begin_replace_siblings(s, Target::Switcher, true, None);
        (m.open_now)(s, Target::Switcher);
        end_replace_siblings(s, seeded, true);
        if super::switcher::is_search_open(s) { index_split::request_load(s, true, None); }
    } else {
        super::unicode_split::request_unicode_ops();
        lazy::request_open(s, lazy::PendingKind::OpenNow, None);
        if lazy::pending_wants_session_search(s) { index_split::request_load(s, true, None); }
    }
}

pub(crate) fn open_mode(s: &mut App, mode: SwitcherMode, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open_mode)(s, mode, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        let seeded = begin_replace_siblings(s, Target::Switcher, true, Some(tx));
        (m.open_mode)(s, mode, tx);
        end_replace_siblings(s, seeded, true);
        if mode != SwitcherMode::Commands && super::switcher::is_search_open(s) {
            index_split::request_load(s, true, Some(tx));
        } else {
            index_split::cancel_if_unwanted(s, Some(tx));
        }
    } else {
        tx.instant();
        super::unicode_split::request_unicode_ops();
        lazy::request_open(s, lazy::PendingKind::Switcher(mode), Some(&mut *tx));
        if mode != SwitcherMode::Commands && lazy::pending_wants_session_search(s) {
            index_split::request_load(s, true, Some(tx));
        } else {
            index_split::cancel_if_unwanted(s, Some(tx));
        }
    }
}

pub(crate) fn close(s: &mut App, restore: bool, target: Target) {
    if target == Target::RemotePicker {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        remote_split::close(s, restore);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        opencode_feature_projects::remote_picker::close(s, &mut Tx::default());
        return;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if target == Target::Project {
        project_split::close(s, restore);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().close)(s, restore, target);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.close)(s, restore, Target::Switcher); index_split::cancel_if_unwanted(s, None); } else { lazy::cancel_pending(s, restore, None); }
}

pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx, target: Target) -> bool {
    if target == Target::RemotePicker {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        return remote_split::key(s, ev, tx);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        return opencode_feature_projects::remote_picker::overlay_key(s, ev, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if target == Target::Project {
        return project_split::key(s, ev, tx);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().key)(s, ev, tx, target) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        let check = remote_split::has_pending(s) || project_split::has_pending(s);
        let was_open = check && switcher_open_untracked(s);
        let opens_closed = check && !was_open && key_opens_closed_switcher(s, ev, tx);
        let mode_chord = was_open && (key_opens_closed_switcher(s, ev, tx) || Bind::QuickOpen.matches_tx(ev, tx));
        let seeded = if opens_closed { begin_replace_siblings(s, Target::Switcher, true, Some(tx)) } else { None };
        let handled = (m.key)(s, ev, tx, Target::Switcher);
        end_replace_siblings(s, seeded, true);
        if mode_chord && handled && switcher_open_untracked(s) {
            let after = begin_replace_siblings(s, Target::Switcher, true, Some(tx));
            end_replace_siblings(s, after, true);
        }
        if handled && !index_split::is_ready(s) {
            if super::switcher::is_search_open(s) {
                index_split::request_load(s, false, Some(tx));
            } else {
                index_split::cancel_if_unwanted(s, Some(tx));
            }
        }
        handled
    } else {
        lazy::key(s, ev, tx)
    }
}

pub(crate) fn project_action(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().project_action)(s, action, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    project_split::project_action(s, action, tx);
}

pub(crate) fn switcher_restore_replied(s: &mut App, id: String, ok: bool, why: &str, tx: &mut Tx) { if let Some(m) = ready_module(s) { (m.restore_replied)(s, id, ok, why, tx); } }

/// Updates cached search-session copies when an archive rollback runs; no-op while the split
/// `switcher` chunk is unloaded (`SWITCHER.loaded` and `SWITCHER.remotes` are still empty).
pub(crate) fn set_archived_on(s: &mut App, active: &ServerKey, server: &ServerKey, id: &str, archived: Option<i64>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    set_archived_on_impl(s, active, server, id, archived);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.set_archived_on)(s, active, server, id, archived); }
}

pub(crate) fn poll_switcher(s: &mut App, tx: &mut Tx, local_answers: bool) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().poll)(s, tx, local_answers) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let mut changed = lazy::poll(s, tx) | local_answers;
        if let Some(m) = ready_module(s) { changed |= (m.poll)(s, tx, local_answers); }
        changed
    }
}

pub(crate) fn poll_session_search(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().poll_session_search)(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { index_split::poll_session_search(s, now, tx) }
}

pub(crate) fn rest_session_search(s: &mut App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    if let Some(m) = ready_module(s) { (m.rest_session_search)(s); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    index_split::rest(s);
}

pub(crate) fn find_sessions(s: &App, scope: Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().find_sessions)(s, scope, q, limit) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        index_split::try_find_sessions(s, scope, q, limit).unwrap_or_else(|| {
            lazy::maybe_schedule_home_query(s, q);
            Vec::new()
        })
    }
}

pub(crate) fn session_search_building(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().session_search_building)(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { index_split::try_is_building(s).unwrap_or_else(|| lazy::home_search_loading(s)) }
}

pub(crate) fn poll_project_switcher(s: &mut App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { project_split::ready_module(s).is_some_and(|m| (m.poll)(s)) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ready_module(s).is_some_and(|m| (m.poll_project)(s)) }
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn blur(s: &mut App, target: Target) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if target == Target::Project { return project_split::blur(s); }
    if target == Target::RemotePicker { return false; }
    ready_module(s).is_some_and(|m| (m.blur)(s, target))
}

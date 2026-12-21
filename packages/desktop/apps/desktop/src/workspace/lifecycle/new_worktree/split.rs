//! Lazy WebAssembly code-splitting boundary (`#[rune::split("workspace_tools")]`) for
//! `opencode-feature-workspace-tools` (`new_worktree` and `home_search`) and the Home
//! project/session-history browser overlay (`shell/view/home/browse`).
//!
//! `fulltext` was already compiled out of `wasm32` in `#73926`, and `rune_mcp` remains eager.
//! Lightweight state slots (`NEW_WORKTREE`, `HOME_SEARCH`, `FULLTEXT`), `TriggerBranch`,
//! `has_listed_worktree`, `project_sessions.affects`, synchronous empty-query and closed-browser
//! fast paths, and `start_write` stay in `main.wasm` with zero `dyn NewWorktreeHost` or
//! `dyn HomeSearchHost` vtable references. On native desktop and unsplit web builds,
//! [`eager_module`] returns the initialized `Copy` vtable synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod actions;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod modal;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod stash;
mod vtable;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_kernel::Slot;
use rune::Waker;
use rune::split::{SplitSlot, slot};

use crate::App;
use crate::surfaces::split::LoadPhase;
use vtable::WorkspaceToolsModule;

/// Per-window split slot and lazy coordination state (`0` new `App` fields).
pub(super) static WORKSPACE_TOOLS_SPLIT: Slot<WorkspaceToolsSplit> = Slot::new_untracked_mut();

/// Per-window loader slot and lazy coordination state stored in [`WORKSPACE_TOOLS_SPLIT`].
pub(crate) struct WorkspaceToolsSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<WorkspaceToolsModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for WorkspaceToolsSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_workspace_tools_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            lazy: lazy::State::default(),
            phase: LoadPhase::Idle,
        }
    }
}

#[rune::split("workspace_tools")]
pub(crate) async fn load_workspace_tools_module() -> WorkspaceToolsModule {
    #[cfg(target_arch = "wasm32")]
    opencode_search::install_unicode_ops(opencode_search::default_unicode_ops());
    vtable::build_module()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn eager_module() -> WorkspaceToolsModule {
    static MOD: OnceLock<WorkspaceToolsModule> = OnceLock::new();
    *MOD.get_or_init(vtable::build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<WorkspaceToolsModule> {
    let st = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed `App::deliverer` wake so
/// chunk completion and deadlines run even when `workspace_tools.home_search` and
/// `workspace_tools.branch_picker` are gated by `SKIP_HOME_IDLE` / `SKIP_BRANCH_PICKER_IDLE`).
pub(super) fn setup_waker(s: &mut App, w: Waker) {
    rune::split::set_stale_build_waker(w.clone());
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::setup_waker(s, w);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        st.slot.set_waker(w);
        st.phase = LoadPhase::Initialized;
    }
}

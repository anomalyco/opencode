//! Plain-function-pointer vtable returned across the `#[rune::split("composer_guards")]` boundary.
//!
//! Referencing the recovery, quota-tray, free-limit panel, secret-bar/chip, and deep-link dialog
//! implementations exclusively inside [`build_module`] keeps their rendering trees, refusal
//! decoders, secret editor (`opencode_ui::secret_bar`), and mutation helpers out of `main.wasm` on
//! split `wasm32` builds while preserving zero-frame synchronous calls on native and unsplit web.

#![deny(unsafe_code)]

use opencode_kit::model::AttachedSecret;
use opencode_ui::palette::Pal;
use rune::machine::Attempt;
use rune::{Cx, El, Tx};

use super::super::sync::Location;
use super::location;
use crate::App;
use crate::go_limit::GoFailureInput;
use crate::project_switcher::WorktreePick;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("composer_guards")]`.
#[derive(Clone, Copy)]
pub(crate) struct ComposerGuardsModule {
    pub(crate) location_panel: fn(&App, &Pal) -> El,
    pub(crate) location_poll_card: fn(&mut App, f64, &mut Tx) -> bool,
    pub(crate) location_recover: fn(&mut App, &Location),
    pub(crate) location_picker_settled: fn(&mut App, Attempt, Option<String>, &mut Tx),
    pub(crate) location_worktree_picked: fn(&mut App, WorktreePick, &mut Tx),

    pub(crate) go_limit_tray: fn(&App, &Pal, &str) -> Option<El>,
    pub(crate) go_limit_show_failure: fn(&mut App, GoFailureInput) -> bool,

    pub(crate) free_limit_panel: fn(&Pal) -> El,

    pub(crate) secrets_open_add: fn(&mut App, &str, &mut Tx),
    pub(crate) secrets_open_rotate: fn(&mut App, AttachedSecret, &mut Tx),
    pub(crate) secrets_bar_view: fn(&App, &Pal) -> Option<El>,
    pub(crate) secrets_chips: fn(&App, &Pal) -> Vec<El>,

    pub(crate) deep_links_dialog: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(crate) deep_links_decline_current: fn(&mut App, &mut Tx),
    pub(crate) deep_links_drain: fn(&mut App, &mut Tx) -> bool,
}

pub(super) fn build_module() -> ComposerGuardsModule {
    ComposerGuardsModule {
        location_panel: super::super::view::panel,
        location_poll_card: location::poll_card,
        location_recover: location::recover_location,
        location_picker_settled: location::picker_settled,
        location_worktree_picked: location::worktree_picked,

        go_limit_tray: crate::go_limit::tray_ready,
        go_limit_show_failure: crate::go_limit::show_failure_ready,

        free_limit_panel: crate::free_limit::panel_ready,

        secrets_open_add: crate::session::composer::secrets::open_add_ready,
        secrets_open_rotate: crate::session::composer::secrets::open_rotate_ready,
        secrets_bar_view: crate::session::composer::secrets::bar_view_ready,
        secrets_chips: crate::session::composer::secrets::chips_ready,

        deep_links_dialog: crate::deep_links::dialog_ready,
        deep_links_decline_current: crate::deep_links::decline_current_ready,
        deep_links_drain: crate::deep_links::drain_ready,
    }
}

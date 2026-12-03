//! New navigation experiment runtime, manual groups, migration, Row layout editor, Sessions
//! list, Customize menu, and Tabs integration (`packages/app/src/shell/navigation/*`,
//! `opencode#67793`, `opencode#67795`).

pub mod archive;
pub mod customize;
pub mod groups;
pub mod hide;
pub mod layout_editor;
pub mod list;
pub mod migrate;
pub mod tabs;
pub mod view_model;

use std::collections::{HashMap, HashSet};

use opencode_feature_settings::row_layout::RowLayout;
use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};

use crate::App;

pub(crate) static NEW_NAV: Slot<NavState> = Slot::new();

#[derive(Default)]
pub struct NavState {
    pub groups: groups::Store,
    pub collapsed: HashSet<String>,
    pub expanded: HashMap<String, usize>,
    pub filters: view_model::Filters,
    pub layout_editor: Option<RowLayout>,
    pub last_auto_archive: f64,
}

pub(crate) fn state(s: &App) -> &NavState {
    s.kernel.slots.get(&NEW_NAV)
}

pub(crate) fn state_mut(s: &mut App) -> &mut NavState {
    s.kernel.slots.get_mut(&NEW_NAV)
}

pub struct NewNavigationFeature;

impl Feature<App> for NewNavigationFeature {
    fn id(&self) -> &'static str {
        "feature.new_navigation"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&NEW_NAV);
        builder.register_overlay(
            OverlayRegistration::<App>::new(layout_editor::OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    layout_editor::view(s, p, cx)
                })
                .with_dismiss(|s, tx| layout_editor::close(s, tx)),
        );
        builder.schedule(crate::tick::stage::REACT_SHELL, "new_navigation.poll", |s, now, tx| {
            archive::poll(s, now, tx)
        });
    }
}

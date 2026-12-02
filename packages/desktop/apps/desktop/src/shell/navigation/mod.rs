//! New navigation experiment runtime, manual groups, Sessions list, Customize menu, and Tabs
//! integration (`packages/app/src/shell/navigation/*`, `opencode#67793`).

pub mod customize;
pub mod groups;
pub mod list;
pub mod tabs;
pub mod view_model;

use std::collections::{HashMap, HashSet};

use opencode_kernel::{Feature, KernelBuilder, Slot};

use crate::App;

pub(crate) static NEW_NAV: Slot<NavState> = Slot::new();

#[derive(Default)]
pub struct NavState {
    pub groups: groups::Store,
    pub collapsed: HashSet<String>,
    pub expanded: HashMap<String, usize>,
    pub filters: view_model::Filters,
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
    }
}

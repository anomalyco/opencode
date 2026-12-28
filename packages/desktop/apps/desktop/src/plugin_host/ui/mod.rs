//! Plugin UI: PsychoScript surfaces, host nodes, editors, panels, widgets, and settings view.

pub(crate) mod canvas;
pub(crate) mod shader;
pub(crate) mod code_field;
pub(crate) mod code_node;
pub(crate) mod dep_stamps;
pub(crate) mod dnd;
pub(crate) mod editors;
pub(crate) mod frame_layout;
pub(crate) mod inspector;
pub(crate) mod nodes;
#[cfg(feature = "office")]
mod office_nodes;
pub(super) mod overlays;
pub(crate) mod panel_cache;
pub(crate) mod panel_scroll;
pub mod panels;
pub(crate) mod prompt_dialog;
pub mod slots;
pub(crate) mod split_pane;
pub(crate) mod surface;
pub mod surfaces;
pub mod titlebar_pill;
pub(crate) mod tooltip;
pub(crate) mod view;
pub(crate) mod window_slots;
pub(crate) mod widgets;

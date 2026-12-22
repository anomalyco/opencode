//! Typed host bindings for the `Layout` service.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports, clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsResult};

use crate::bindings::{
    Bytes, EncodeVal, Encoded, HostHandle, RecordWithRaw, TypedCompleter, arg_enum, arg_opt_enum,
    arg_opt_record, arg_opt_record_with_raw, arg_opt_str_vec, arg_opt_val, arg_record_vec,
    arg_record_with_raw, arg_rest_vals, check_method_half, check_service_half,
};
use crate::generated::records;
use crate::js::{
    arg_bool, arg_bytes, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_bytes,
    arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64,
    arg_val, async_method, method,
};

pub const SERVICE: &str = "Layout";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["MovePanelSidebar"];
pub const KEY_OPEN_PANEL: Key = Key::new("OpenPanel");
pub const KEY_TOGGLE_PANEL: Key = Key::new("TogglePanel");
pub const KEY_CLOSE_PANEL: Key = Key::new("ClosePanel");
pub const KEY_HIDE_PANEL: Key = Key::new("HidePanel");
pub const KEY_PANEL_STATE: Key = Key::new("PanelState");
pub const KEY_SIDE_WIDTH: Key = Key::new("SideWidth");
pub const KEY_RESIZE_SIDE: Key = Key::new("ResizeSide");
pub const KEY_SET_PANEL_COMPACT: Key = Key::new("SetPanelCompact");
pub const KEY_STORED_PANELS: Key = Key::new("StoredPanels");
pub const KEY_SCROLL_GET: Key = Key::new("ScrollGet");
pub const KEY_SCROLL_SET: Key = Key::new("ScrollSet");
pub const KEY_OPEN_SETTINGS: Key = Key::new("OpenSettings");
pub const KEY_NEW_DRAFT: Key = Key::new("NewDraft");
pub const KEY_OPEN_DRAFT: Key = Key::new("OpenDraft");
pub const KEY_OPEN_PROJECT: Key = Key::new("OpenProject");
pub const KEY_NARROW: Key = Key::new("Narrow");
pub const KEY_PANEL_SIDEBAR: Key = Key::new("PanelSidebar");
pub const KEY_TOGGLE_PANEL_SIDEBAR: Key = Key::new("TogglePanelSidebar");
pub const KEY_MOVE_PANEL_SIDEBAR: Key = Key::new("MovePanelSidebar");
pub const KEY_OPEN_DRAWER_VIEW: Key = Key::new("OpenDrawerView");
pub const KEY_REGION_OPEN: Key = Key::new("RegionOpen");
pub const KEY_REGION_FOCUSED: Key = Key::new("RegionFocused");
pub const KEY_FOCUS: Key = Key::new("Focus");

/// Typed host implementation trait for `Layout`.
pub trait Service: 'static {
    /// Opens or selects one of this plugin's panels, or another plugin's via `<pluginId>:<panelId>`.
    fn open_panel(&self, ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()>;
    /// Opens a panel, or closes it when it shows. Accepts own `panelId` or `<pluginId>:<panelId>`.
    fn toggle_panel(&self, ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()>;
    /// Closes a panel's tab. Accepts own `panelId` or `<pluginId>:<panelId>`.
    fn close_panel(&self, ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()>;
    /// Hides the side or bottom panel region showing `panelId` without closing its tab.
    fn hide_panel(&self, ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()>;
    /// Where a panel is in a session. Defaults to the routed session. Accepts own `panelId` or `<pluginId>:<panelId>`.
    fn panel_state(&self, ctx: &mut HostCtx<'_>, panel_id: String, session_id: Option<String>) -> JsResult<spec::PanelState>;
    /// The side panel region's current width in logical points.
    fn side_width(&self, ctx: &mut HostCtx<'_>) -> JsResult<f64>;
    /// Resizes the side panel region to `width` in logical points (clamped to valid panel width bounds).
    fn resize_side(&self, ctx: &mut HostCtx<'_>, width: f64) -> JsResult<()>;
    /// Toggles a transient compact (tape) size override for one of the caller plugin's own panels in the routed session without modifying saved panel dimensions or shrinking sibling tabs. Cross-plugin panel keys are ignored.
    fn set_panel_compact(&self, ctx: &mut HostCtx<'_>, panel_id: String, compact: bool) -> JsResult<()>;
    /// Lists stored panel tab keys (`<plugin>:<tab>`) for the session. Defaults to the routed session.
    fn stored_panels(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<String>>>;
    /// Returns the in-memory per-window scroll offset stored under `key` (not persisted across app restarts), or `null | undefined` if unset.
    fn scroll_get(&self, ctx: &mut HostCtx<'_>, key: String) -> JsResult<Option<f64>>;
    /// Stores an in-memory per-window scroll offset `offset` (>= 0) under `key` (not persisted across app restarts).
    fn scroll_set(&self, ctx: &mut HostCtx<'_>, key: String, offset: f64) -> JsResult<()>;
    /// Opens Settings at one of this plugin's pages, or at the top.
    fn open_settings(&self, ctx: &mut HostCtx<'_>, page_id: Option<String>) -> JsResult<()>;
    /// Opens a new session's draft in a folder, with a prompt typed in.
    fn new_draft(&self, ctx: &mut HostCtx<'_>, directory: String, prompt: Option<String>) -> JsResult<()>;
    /// Opens a new session's draft in a folder on a listed server, with a prompt typed in. Does nothing while the server is not listed.
    fn open_draft(&self, ctx: &mut HostCtx<'_>, spec: spec::DraftSpec) -> JsResult<()>;
    /// Asks for a folder on a server and opens a draft there, as Add project does: the system's folder picker for this machine's server, the server's own folder browser for another. A server that is not listed yet (one the plugin just started) gets 30 seconds to be listed; a newer request replaces a waiting one.
    fn open_project(&self, ctx: &mut HostCtx<'_>, server_key: String, title: Option<String>) -> JsResult<()>;
    /// The window is narrow-screen sized.
    fn narrow(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// The file sidebar `ui.panelSidebar` draws.
    fn panel_sidebar(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::PanelSidebarInfo>>;
    /// Shows or hides it.
    fn toggle_panel_sidebar(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// From a `drawer` kind panel's view in a narrow window's More drawer: shows a nested view in the drawer in its place (Desktop's `useDrawer().open`), with a back button named after the panel's view. The panel's render draws it, with `props.drawer` set to `data`. Does nothing elsewhere.
    fn open_drawer_view(&self, ctx: &mut HostCtx<'_>, title: String, data: Option<Val>) -> JsResult<()>;
    /// A session's side region is open. Defaults to the routed session.
    fn region_open(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<bool>;
    /// The side region has the keyboard: the last focus, click or key was in it, as Desktop's side focus reads (`#review-panel[data-focused]`). Read it when a command runs: Desktop's Open browser shortcut focuses the new tab's address only from inside the region.
    fn region_focused(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Moves the keyboard to the element with `key`, or to its first focusable control, and draws its focus ring: where a shortcut leaves the keyboard. Official's Toggle browser toolbar shortcut leaves it on the Options button.
    fn focus(&self, ctx: &mut HostCtx<'_>, key: String) -> JsResult<()>;
}

/// Registers the contract-bound `Layout` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "MovePanelSidebar".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_PANEL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::OpenPanelOptions>(ctx, args, 1, "OpenPanelOptions")?;
        Ok(svc_0.open_panel(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_TOGGLE_PANEL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::OpenPanelOptions>(ctx, args, 1, "OpenPanelOptions")?;
        Ok(svc_1.toggle_panel(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLOSE_PANEL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::OpenPanelOptions>(ctx, args, 1, "OpenPanelOptions")?;
        Ok(svc_2.close_panel(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_HIDE_PANEL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::OpenPanelOptions>(ctx, args, 1, "OpenPanelOptions")?;
        Ok(svc_3.hide_panel(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_PANEL_STATE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_4.panel_state(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_SIDE_WIDTH.as_str(), move |ctx, _args| {
        Ok(svc_5.side_width(ctx)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_RESIZE_SIDE.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        Ok(svc_6.resize_side(ctx, p0)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_PANEL_COMPACT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_bool(args, 1)?;
        Ok(svc_7.set_panel_compact(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_STORED_PANELS.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_8.stored_panels(ctx, p0)?.into_val(ctx))
    });
    let svc_9 = Rc::clone(&svc);
    method(ctx, obj, KEY_SCROLL_GET.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_9.scroll_get(ctx, p0)?.encode_val(ctx))
    });
    let svc_10 = Rc::clone(&svc);
    method(ctx, obj, KEY_SCROLL_SET.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_f64(args, 1)?;
        Ok(svc_10.scroll_set(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_11 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_SETTINGS.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_11.open_settings(ctx, p0)?.encode_val(ctx))
    });
    let svc_12 = Rc::clone(&svc);
    method(ctx, obj, KEY_NEW_DRAFT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_12.new_draft(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_13 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_DRAFT.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::DraftSpec>(ctx, args, 0, "DraftSpec")?;
        Ok(svc_13.open_draft(ctx, p0)?.encode_val(ctx))
    });
    let svc_14 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_PROJECT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_14.open_project(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_15 = Rc::clone(&svc);
    method(ctx, obj, KEY_NARROW.as_str(), move |ctx, _args| {
        Ok(svc_15.narrow(ctx)?.encode_val(ctx))
    });
    let svc_16 = Rc::clone(&svc);
    method(ctx, obj, KEY_PANEL_SIDEBAR.as_str(), move |ctx, _args| {
        Ok(svc_16.panel_sidebar(ctx)?.into_val(ctx))
    });
    let svc_17 = Rc::clone(&svc);
    method(ctx, obj, KEY_TOGGLE_PANEL_SIDEBAR.as_str(), move |ctx, _args| {
        Ok(svc_17.toggle_panel_sidebar(ctx)?.encode_val(ctx))
    });
    let svc_18 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_DRAWER_VIEW.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1);
        Ok(svc_18.open_drawer_view(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_19 = Rc::clone(&svc);
    method(ctx, obj, KEY_REGION_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_19.region_open(ctx, p0)?.encode_val(ctx))
    });
    let svc_20 = Rc::clone(&svc);
    method(ctx, obj, KEY_REGION_FOCUSED.as_str(), move |ctx, _args| {
        Ok(svc_20.region_focused(ctx)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_FOCUS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc.focus(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}

//! The heavy views a plugin places but the host draws (the contract's `native` nodes) and the
//! objects they draw: `ui.diffView` over a `DiffDocument` (`Diff.Open`), `ui.fileTree` over a
//! `FileTreeModel`, the panel frame `ui.panelSidebar` and the `ui.openInButton` split button.
//! The engines behind them stay the app's (`review`, `files`, `code_view`, `open_in`); a plugin
//! decides what they show and when.
//!
//! A render reads `&App`. A node whose props ask for another state than the engine holds (a
//! diff's layout, the file it previews) hands the change to the next frame (`App::later`).

pub mod browser;
pub mod custom_diff;
pub mod diff;
pub mod embeds;
pub mod files;
pub mod icons;
pub mod open_in;
pub mod sidebar;
pub mod terminal;
pub mod tree;

use std::rc::Rc;

use opencode_plugin_runtime::js::{HostCtx, JsResult, Val};
use opencode_plugin_runtime::ui_nodes;
use rune::{KeyEvent, Tx};
use rune_psychoscript::{Data, Host, HostNode, NodeArgs};

use super::vm::Vmx;
use crate::App;
use crate::palette::{Pal, pal};

/// The native nodes, for the script's `ui`.
pub fn nodes() -> Vec<HostNode> {
    vec![
        ui_nodes::node("diffView", diff::view),
        ui_nodes::node("codeView", files::view),
        ui_nodes::node("fileTree", tree::view),
        ui_nodes::node("panelSidebar", sidebar::view),
        ui_nodes::node("openInButton", open_in::view),
        ui_nodes::node("terminalSurface", terminal::view),
        ui_nodes::node("terminalTabLabel", terminal::label),
        ui_nodes::node("browserSurface", browser::view),
        ui_nodes::node("embed", embeds::view),
    ]
}

/// IME for the native view that has the keyboard: the terminal's, else the page's.
pub fn on_ime(app: &mut App, ime: &rune::Ime) -> bool {
    terminal::ime(app, ime) || embeds::on_ime(app, ime) || browser::ime(app, ime)
}

/// Keys for the native views on screen: the terminal that has the keyboard, the panel sidebar's
/// toggle, then the review's diff and the open file.
pub fn on_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    terminal::key(app, ev, tx) || sidebar::key(app, ev, tx) || diff::key(app, ev, tx) || files::key(app, ev, tx)
}

/// The palette a node draws in.
pub(crate) fn p(a: &NodeArgs) -> Pal {
    *pal(a.dark())
}

pub(crate) use super::vm::vmx_of;

/// Converts an optional string to a JS string [`Val`] or `Val::NULL`.
#[inline]
pub(crate) fn opt_str_val(ctx: &mut HostCtx<'_>, value: Option<&str>) -> Val {
    match value {
        Some(s) => ctx.new_str(s),
        None => Val::NULL,
    }
}

/// Sets a string property `name` on JS object `obj`.
#[inline]
pub(crate) fn set_str_field(ctx: &mut HostCtx<'_>, obj: Val, name: &str, value: &str) {
    let k = ctx.key(name);
    let v = ctx.new_str(value);
    ctx.obj_set(obj, k, v);
}

/// The string field `field` of object prop `prop` (a handle's `sessionId`).
pub(crate) fn handle_field(a: &NodeArgs, prop: &str, field: &str) -> Option<String> {
    a.data(prop)?.get(field).as_str().map(str::to_owned)
}

/// A map prop's string entries (`kinds`).
pub(crate) fn string_map(d: Option<Data>) -> std::collections::HashMap<String, String> {
    match d {
        Some(Data::Map(m)) => m.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_owned()))).collect(),
        _ => Default::default(),
    }
}

/// Service objects of the native views (`Diff`, `Workspace`'s trees and documents, `Terminal`,
/// `Browser`, `Embeds`, `Composer`).
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    match name {
        "Diff" => diff::build(ctx, vmx, obj),
        "Workspace" => files::build(ctx, obj),
        "Terminal" => terminal::build(ctx, vmx, obj),
        "Browser" => browser::build(ctx, vmx, obj),
        "Embeds" => embeds::build(ctx, vmx, obj),
        "Composer" => browser::composer(ctx, vmx, obj),
        _ => Ok(()),
    }
}

/// Kept for host-setup symmetry; all native async methods bind directly via `js::async_method`.
pub fn asyncs(_host: &mut Host<'_>, _obj: Val) -> JsResult<()> {
    Ok(())
}

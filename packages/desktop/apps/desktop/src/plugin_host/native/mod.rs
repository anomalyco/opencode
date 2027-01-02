//! The heavy views a plugin places but the host draws (the contract's `native` nodes) and the
//! objects they draw: `ui.diffView` over a `DiffDocument` (`Diff.Open`), `ui.fileTree` over a
//! `FileTreeModel`, the panel frame `ui.panelSidebar` and the `ui.openInButton` split button.
//! The engines behind them stay the app's (`review`, `files`, `code_view`, `open_in`); a plugin
//! decides what they show and when.
//!
//! A render reads `&App`. A node whose props ask for another state than the engine holds (a
//! diff's layout, the file it previews) hands the change to the next frame (`App::later`).
//! [`app_control`] is the one module here that isn't a view: the host's own MCP tools (the
//! `focus_tab`, ⌥⇧⌘K knobs, and Settings), which need no plugin.

pub mod app_control;
pub mod browser;
pub mod custom_diff;
pub mod diff;
pub mod embeds;
pub mod files;
pub mod icons;
pub mod open_in;
pub mod perf;
pub mod sidebar;
pub mod terminal;
#[cfg(not(target_arch = "wasm32"))]
pub mod terminal_streams;
pub(crate) mod thread;
pub mod tree;

use std::rc::Rc;

use opencode_plugin_runtime::js::{HostCtx, JsResult, Val};
use opencode_plugin_runtime::ui_nodes;
use rune::{KeyEvent, Tx};
use rune_psychoscript::{Data, HostNode, NodeArgs};

use super::vm::Vmx;
use crate::App;
use crate::palette::{Pal, pal};

/// The native nodes, for the script's `ui`.
pub fn nodes() -> Vec<HostNode> {
    vec![
        ui_nodes::node_fn("diffView", diff::view),
        ui_nodes::node_fn("codeView", files::view),
        ui_nodes::node_fn("fileTree", tree::view),
        ui_nodes::node_fn("panelSidebar", sidebar::view),
        ui_nodes::node_fn("openInButton", open_in::view),
        ui_nodes::node_fn("terminalSurface", terminal::view),
        ui_nodes::node_fn("terminalTabLabel", terminal::label),
        #[cfg(not(target_arch = "wasm32"))]
        ui_nodes::node_fn("browserSurface", browser::view),
        #[cfg(not(target_arch = "wasm32"))]
        ui_nodes::node_fn("embed", embeds::view),
        ui_nodes::node_fn("perfChart", perf::view),
    ]
}

/// IME for the main window's embedded web surfaces and open-panel native views.
///
/// Plugin `ui.embed` nodes (dialogs, slots, popovers, pills, settings, code blocks) and inline
/// MCP Apps can mount while no side or bottom panel is open, so they route outside `panels_ime`'s
/// open-panel gate and ahead of `panels_ime` (`terminal::ime`, `pdf::on_ime`,
/// `html_preview::on_ime`, and `browser::ime`'s active-tab fallback).
pub fn on_app_ime(app: &mut App, ime: &rune::Ime) -> bool {
    if app.composer.focused || app.popup.holds_focus() {
        return false;
    }
    on_embed_ime(app, ime) || app.panels_ime(ime)
}

fn on_embed_ime(app: &mut App, ime: &rune::Ime) -> bool {
    if super::field_focused(app) {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        embeds::on_ime(app, ime) || crate::surfaces::mcp_apps::on_ime(app, ime)
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::surfaces::mcp_apps::on_ime(app, ime)
    }
}

/// Clears stale composer or plugin `ui.field` focus when an embedded web surface takes focus,
/// skipping `Tracked` writes when neither is focused.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn blur_composer_and_fields(app: &mut App) {
    if rune::Tracked::untracked(&app.composer).focused {
        app.composer.focused = false;
    }
    if super::field_focused(app) {
        super::blur_fields(app);
    }
}

/// IME for the panel-hosted native view that has the keyboard: the terminal's, else the page's.
pub fn on_ime(app: &mut App, ime: &rune::Ime) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        terminal::ime(app, ime)
            || crate::surfaces::files::pdf::on_ime(app, ime)
            || crate::surfaces::files::html_preview::on_ime(app, ime)
            || browser::ime(app, ime)
    }
    #[cfg(target_arch = "wasm32")]
    {
        terminal::ime(app, ime)
            || crate::surfaces::files::pdf::on_ime(app, ime)
            || crate::surfaces::files::html_preview::on_ime(app, ime)
    }
}

/// Keys for the native views on screen: the terminal that has the keyboard, the panel sidebar's
/// toggle, then the review's diff and the open file.
pub fn on_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    terminal::key(app, ev, tx)
        || (!crate::keys::is_bare_escape(ev, tx) && sidebar::key(app, ev, tx))
        || diff::key(app, ev, tx)
        || files::key(app, ev, tx)
}

/// Order-independent multiset accumulator combining count, XOR, and `wrapping_add` over
/// `splitmix64`-mixed per-entry hashes so identical pairs cannot cancel (`x ^ x == 0` still shifts
/// `sum` and `len`).
#[derive(Default)]
pub(super) struct UnorderedHash {
    len: usize,
    xor: u64,
    sum: u64,
}

impl UnorderedHash {
    #[inline]
    fn mix(mut x: u64) -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    #[inline]
    pub(super) fn insert_hash(&mut self, entry_hash: u64) {
        let m = Self::mix(entry_hash);
        self.len += 1;
        self.xor ^= m;
        self.sum = self.sum.wrapping_add(m);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn insert(&mut self, value: impl std::hash::Hash) {
        use std::hash::Hasher as _;
        let mut eh = std::hash::DefaultHasher::new();
        value.hash(&mut eh);
        self.insert_hash(eh.finish());
    }

    #[inline]
    pub(super) fn finish_into(self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash as _;
        (self.len, self.xor, self.sum).hash(h);
    }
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
        #[cfg(not(target_arch = "wasm32"))]
        "Browser" => browser::build(ctx, vmx, obj),
        #[cfg(not(target_arch = "wasm32"))]
        "Embeds" => embeds::build(ctx, vmx, obj),
        "Composer" => browser::composer(ctx, vmx, obj),
        _ => Ok(()),
    }
}

/// Visits every session ID referenced by `Dep::DiffView(sid)` or `Dep::NarrowReview(sid)` on any
/// currently visible plugin surface (panel, mobile view, file/code/label view, dialog, popover,
/// pill, auxiliary window, settings page, or slot), short-circuiting when `visit` returns `true`.
fn visit_visible_diff_sessions(s: &App, mut visit: impl FnMut(&str) -> bool) -> bool {
    use super::cx::Dep;
    let plugins = rune::Tracked::untracked(&s.plugins);
    let settings_open = s.settings_open();
    let narrow = s.narrow();
    let more_view = narrow
        .then(|| rune::Tracked::untracked(&s.layout).narrow.more.drawn_view())
        .flatten();
    let route = rune::Tracked::untracked(&s.route);
    let on_home = matches!(route, crate::Route::Home);
    let on_draft = matches!(route, crate::Route::Draft(_));
    let popup_open = s.popup.is_open();
    let active_sid = s.active_session_id();
    let shown_sid = active_sid.and_then(|id| s.displayed_session(id));
    let panel_sid = active_sid.map(|id| s.panel_root(id));
    let shown_panel_sid = shown_sid
        .filter(|&id| Some(id) != active_sid)
        .map(|id| s.panel_root(id));
    let is_active_sid = |sid: &str| {
        active_sid == Some(sid)
            || shown_sid == Some(sid)
            || panel_sid == Some(sid)
            || shown_panel_sid == Some(sid)
    };
    let active_page = settings_open
        .then(|| s.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES).map(|st| &st.page))
        .flatten();
    for p in &plugins.list {
        let Ok(reads) = p.half.reads.try_borrow() else { continue };
        let Ok(empty) = p.half.empty.try_borrow() else { continue };
        let Ok(failed) = p.half.failed.try_borrow() else { continue };
        let Ok(contribs) = p.half.contribs.try_borrow() else { continue };
        for (surface, deps) in reads.iter() {
            if !deps.iter().any(|d| matches!(d, Dep::DiffView(_) | Dep::NarrowReview(_)))
                || empty.contains(surface.as_str())
                || failed.contains(surface.as_str())
            {
                continue;
            }
            let session_active = || {
                super::feature::surface_key_session(surface, &contribs).is_none_or(is_active_sid)
            };
            let visible = if let Some(win_id) = surface.strip_prefix("window:") {
                super::aux_windows::is_open_in(s, &p.half.id, win_id)
            } else if let Some(dlg_id) = surface.strip_prefix("dialog:") {
                plugins.dialog.as_ref().is_some_and(|d| d.plugin == p.half.id && d.id == dlg_id)
            } else if let Some(pop_id) =
                surface.strip_prefix("popover:").or_else(|| surface.strip_prefix("flyout:"))
            {
                plugins.overlay.popover_open(&p.half.id, pop_id)
            } else if let Some(pill_id) = surface.strip_prefix("pill:") {
                plugins.overlay.pill_open(&p.half.id, pill_id)
            } else if let Some(rest) = surface.strip_prefix("panel:") {
                let (core, is_mobile) = match rest.strip_suffix(":mobile") {
                    Some(core) => (core, true),
                    None => (rest, false),
                };
                let mut parts = core.splitn(3, ':');
                let spec_id = parts.next().unwrap_or("");
                let _sid = parts.next();
                let instance = parts.next().unwrap_or("");
                let tab_id = if instance.is_empty() || is_mobile { spec_id } else { instance };
                let tab_key = crate::panels::panel_key(&p.half.id, tab_id);
                !settings_open
                    && session_active()
                    && if is_mobile {
                        narrow && (s.narrow_view() == tab_key || more_view == Some(tab_key.as_str()))
                    } else {
                        !narrow && s.side_tab_visible(&tab_key)
                    }
            } else if surface.starts_with("label:")
                || surface.starts_with("file:")
                || surface.starts_with("code:")
            {
                !settings_open && session_active()
            } else if surface.starts_with("slot:window.bottom:")
                || surface.starts_with("slot:window.right:")
                || surface.starts_with("slot:window.overlay:")
            {
                true
            } else if surface.starts_with("slot:sidebar.") {
                !settings_open
            } else if surface.starts_with("slot:home.main:") {
                !settings_open && on_home
            } else if surface.starts_with("slot:new-session.composer.after:") {
                !settings_open && on_draft
            } else if surface.starts_with("slot:session.message.menu:") {
                popup_open && session_active()
            } else if surface.starts_with("slot:session.") {
                !settings_open && session_active()
            } else if let Some(page_id) =
                surface.strip_prefix("page:").or_else(|| surface.strip_prefix("page-actions:"))
            {
                active_page.is_some_and(|page| {
                    contribs.settings_pages.iter().any(|c| {
                        c.spec.id == page_id
                            && match &c.spec.page {
                                Some(host) => crate::settings::pages::Page::parse(host.as_str()) == *page,
                                None => matches!(
                                    page,
                                    crate::settings::pages::Page::Plugin(k) if k == c.key
                                ),
                            }
                    })
                })
            } else {
                false
            };
            if !visible {
                continue;
            }
            for dep in deps {
                if let Dep::DiffView(sid) | Dep::NarrowReview(sid) = dep
                    && visit(sid)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether any currently visible plugin surface renders `ui.diffView` over a session `DiffDocument`.
pub(crate) fn has_visible_diff_view(s: &App) -> bool {
    visit_visible_diff_sessions(s, |_| true)
}

/// Distinct session IDs referenced by currently visible plugin `ui.diffView` surfaces.
pub(crate) fn visible_diff_session_ids(s: &App) -> Vec<String> {
    let mut out = Vec::new();
    visit_visible_diff_sessions(s, |sid| {
        if !sid.is_empty() && !out.iter().any(|existing: &String| existing == sid) {
            out.push(sid.to_owned());
        }
        false
    });
    out
}

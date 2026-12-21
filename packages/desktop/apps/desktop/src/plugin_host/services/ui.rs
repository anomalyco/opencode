//! The window's own surfaces a plugin drives: Toast, Popover, Dialog, Menu, Layout, Links,
//! Commands and Notifications. Reads answer at once; changes are queued and carried out with the
//! transaction the entry came with.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::bindings::{
    HostHandle, RecordWithRaw,
    records::{toast_action, toast_handle as toast_handle_keys, toast_spec},
    services::toast as toast_binding,
};
use opencode_plugin_spec as spec;
use rustc_hash::FxHashMap;

use super::{
    Completer, Data, HostCtx, JsError, JsFn, JsResult, Val, arg_val, method, spec_half, with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Request};
use crate::plugin_host::vm::Vmx;

const MAX_SCROLL_KEYS_PER_PLUGIN: usize = 512;
pub(super) const MAX_SCROLL_KEY_LEN: usize = 256;
const MAX_MENU_SUBMENU_DEPTH: usize = 8;

/// Kernel slot holding per-window plugin scroll offsets (`Layout.ScrollGet` / `Layout.ScrollSet`).
pub(crate) static LAYOUT_SCROLL: opencode_kernel::Slot<LayoutScrollSlot> =
    opencode_kernel::Slot::new();

#[derive(Default)]
pub(crate) struct LayoutScrollSlot {
    /// Plugin id -> scroll key -> offset; keys are plugin-chosen and capped at
    /// `MAX_SCROLL_KEYS_PER_PLUGIN` x `MAX_SCROLL_KEY_LEN` per plugin.
    pub offsets: FxHashMap<Rc<str>, FxHashMap<String, f64>>,
}

/// Resolves a plugin's panel argument into a canonical `"<plugin>:<tab>"` key, supporting both
/// own panel ids and cross-plugin `"<pluginId>:<panelId>"` keys.
pub(crate) fn resolve_tab_key(own_plugin: &str, panel: &str, instance: Option<&str>) -> String {
    if let Some((target_plugin, target_panel)) = panel.split_once(':') {
        crate::plugin_host::panels::tab_key(target_plugin, target_panel, instance)
    } else {
        crate::plugin_host::panels::tab_key(own_plugin, panel, instance)
    }
}

/// Whether any modal dialog (host, plugin, or prompt helper) is currently open.
pub(crate) fn any_dialog_open(app: &App) -> bool {
    app.plugins.dialog_open()
        || crate::plugin_host::ui::prompt_dialog::is_open(app)
        || crate::popup::modal_open_below_popup(app)
}

/// Stores a finite, non-negative in-memory scroll offset in `LAYOUT_SCROLL`, bounded per plugin.
pub(crate) fn set_scroll_offset(app: &mut App, plugin: &Rc<str>, key: String, offset: f64) {
    if !offset.is_finite() || key.is_empty() || key.len() > MAX_SCROLL_KEY_LEN {
        return;
    }
    let clamped = offset.max(0.0);
    if app
        .kernel
        .slots
        .try_untracked(&LAYOUT_SCROLL)
        .and_then(|s| s.offsets.get(plugin.as_ref()))
        .is_some_and(|map| match map.get(&key) {
            Some(prev) => prev.to_bits() == clamped.to_bits(),
            None => map.len() >= MAX_SCROLL_KEYS_PER_PLUGIN,
        })
    {
        return;
    }
    let slot = app.kernel.slots.get_mut(&LAYOUT_SCROLL);
    let map = slot.offsets.entry(Rc::clone(plugin)).or_default();
    if !map.contains_key(&key) && map.len() >= MAX_SCROLL_KEYS_PER_PLUGIN {
        return;
    }
    map.insert(key, clamped);
}

/// Dependency version for `Dep::LayoutScroll`.
pub(crate) fn scroll_version(app: &App, plugin: &Rc<str>, key: &str) -> u64 {
    let mut h = DefaultHasher::new();
    app.kernel.slots.untracked(&LAYOUT_SCROLL).offsets.get(plugin.as_ref()).and_then(|m| m.get(key)).map(|v| v.to_bits()).hash(&mut h);
    h.finish()
}

/// Clears persisted scroll offsets for `plugin` when that plugin stops.
pub(crate) fn clear_plugin_scroll(app: &mut App, plugin: &str) {
    if app.kernel.slots.untracked(&LAYOUT_SCROLL).offsets.contains_key(plugin) {
        app.kernel.slots.get_mut(&LAYOUT_SCROLL).offsets.remove(plugin);
    }
}

fn decode<T: serde::de::DeserializeOwned>(ctx: &HostCtx<'_>, v: Val, what: &str) -> JsResult<T> {
    opencode_plugin_runtime::js::decode_data(&Data::from_val(ctx, v))
        .map_err(|e| JsError::runtime(format!("{what}: {e}")))
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    let p = vmx.half.id.clone();
    let half = spec_half(vmx.half.kind);
    match name {
        "Toast" => toast_binding::register(ctx, obj, half, Rc::new(ToastHost(p, vmx.half.server.clone()))),
        "Popover" => super::ui_bindings::register_popover(ctx, obj, half, p),
        "Dialog" => super::ui_bindings::register_dialog(ctx, obj, half, p),
        "Menu" => super::ui_bindings::register_menu(ctx, obj, half, p),
        "Layout" => super::ui_bindings::register_layout(ctx, obj, half, p, vmx.half.server.clone()),
        "Links" => super::ui_bindings::register_links(ctx, obj, half, p, vmx.half.server.clone()),
        "Commands" => super::ui_bindings::register_commands(ctx, obj, half, vmx.half.clone()),
        _ => super::notifications::build(ctx, vmx, obj),
    }
}

struct ToastHost(Rc<str>, Option<std::sync::Arc<str>>);

fn allowed_reveal(server: Option<&str>, s: &spec::ToastSpec) -> Option<(String, String)> {
    super::can_reveal_for_origin(server).then(|| {
        s.actions.iter().flatten().find_map(|a| Some((a.label.clone(), a.reveal_path.clone()?)))
    })?
}

impl ToastHost {
    fn simple(
        &self,
        ctx: &mut HostCtx<'_>,
        variant: &str,
        title: String,
        description: Option<String>,
    ) -> HostHandle<spec::ToastHandle> {
        let handle = next_handle();
        cx::ask(&self.0, Request::Toast {
            variant: variant.to_owned(),
            title,
            description: description.unwrap_or_default(),
            reveal: None,
            persistent: variant == "error",
            buttons: Vec::new(),
            handle,
        });
        HostHandle::new(toast_handle(ctx, &self.0, self.1.clone(), handle))
    }
}

impl toast_binding::Service for ToastHost {
    fn show(
        &self,
        ctx: &mut HostCtx<'_>,
        req: RecordWithRaw<spec::ToastSpec>,
    ) -> JsResult<HostHandle<spec::ToastHandle>> {
        let buttons = buttons(ctx, &self.0, req.raw);
        let s = req.data;
        let reveal = allowed_reveal(self.1.as_deref(), &s);
        let handle = next_handle();
        cx::ask(&self.0, Request::Toast {
            variant: s.variant.unwrap_or_default().as_str().to_owned(),
            title: s.title,
            description: s.description.unwrap_or_default(),
            reveal,
            persistent: s.persistent == Some(true),
            buttons,
            handle,
        });
        Ok(HostHandle::new(toast_handle(ctx, &self.0, self.1.clone(), handle)))
    }

    fn info(
        &self,
        ctx: &mut HostCtx<'_>,
        title: String,
        description: Option<String>,
    ) -> JsResult<HostHandle<spec::ToastHandle>> {
        Ok(self.simple(ctx, "default", title, description))
    }

    fn success(
        &self,
        ctx: &mut HostCtx<'_>,
        title: String,
        description: Option<String>,
    ) -> JsResult<HostHandle<spec::ToastHandle>> {
        Ok(self.simple(ctx, "success", title, description))
    }

    fn error(
        &self,
        ctx: &mut HostCtx<'_>,
        title: String,
        description: Option<String>,
    ) -> JsResult<HostHandle<spec::ToastHandle>> {
        Ok(self.simple(ctx, "error", title, description))
    }
}

fn next_handle() -> u64 {
    thread_local!(static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    NEXT.with(|n| {
        n.set(n.get() + 1);
        n.get()
    })
}

/// A toast's buttons that run plugin code or just close it (`ToastAction.run`, `variant`).
fn buttons(ctx: &mut HostCtx<'_>, plugin: &Rc<str>, spec: Val) -> Vec<crate::status_toast::PluginButton> {
    if !ctx.is_object(spec) {
        return Vec::new();
    }
    let Some(actions) = ctx.obj_get(spec, toast_spec::KEY_ACTIONS) else {
        return Vec::new();
    };
    let Some(len) = ctx.array_len(actions) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..len {
        let action = ctx.array_get(actions, i).unwrap_or(Val::UNDEFINED);
        if !ctx.is_object(action) {
            continue;
        }
        if ctx.obj_get(action, toast_action::KEY_REVEAL_PATH).and_then(|v| ctx.as_str(v)).is_some() {
            continue;
        }
        let label = ctx.obj_get(action, toast_action::KEY_LABEL).and_then(|v| ctx.as_str(v)).unwrap_or_default();
        let secondary = ctx.obj_get(action, toast_action::KEY_VARIANT).and_then(|v| ctx.as_str(v)).as_deref() == Some("secondary");
        let run = ctx.obj_get(action, toast_action::KEY_RUN).filter(|v| !v.is_nullish()).and_then(|v| JsFn::pin(ctx, v));
        let url = ctx.obj_get(action, toast_action::KEY_OPEN_URL).and_then(|v| ctx.as_str(v));
        out.push(crate::status_toast::PluginButton { label, secondary, plugin: plugin.clone(), run, url });
    }
    out
}

/// A `ToastHandle`: `Dismiss` closes its toast while it shows, `Update` replaces what it shows.
fn toast_handle(ctx: &mut HostCtx<'_>, plugin: &Rc<str>, server: Option<std::sync::Arc<str>>, handle: u64) -> Val {
    let h = ctx.new_object(2);
    let q = plugin.clone();
    method(ctx, h, toast_handle_keys::KEY_DISMISS.as_str(), move |_, _| {
        cx::ask(&q, Request::DismissToast(handle));
        Ok(Val::UNDEFINED)
    });
    let q = plugin.clone();
    method(ctx, h, toast_handle_keys::KEY_UPDATE.as_str(), move |ctx, args| {
        let spec_val = arg_val(args, 0);
        let buttons = buttons(ctx, &q, spec_val);
        let s: spec::ToastSpec = decode(ctx, spec_val, "ToastSpec")?;
        let reveal = allowed_reveal(server.as_deref(), &s);
        cx::ask(&q, Request::UpdateToast {
            handle,
            variant: s.variant.unwrap_or_default().as_str().to_owned(),
            title: s.title,
            description: s.description.unwrap_or_default(),
            reveal,
            persistent: s.persistent == Some(true),
            buttons,
        });
        Ok(Val::UNDEFINED)
    });
    h
}

/// Where a plugin's panel is in a session: 0 closed, 1 listed, 2 selected, 3 on screen.
pub fn panel_state(app: &App, plugin: &str, panel: &str, session: &str) -> u64 {
    if panel.contains(':') { return app.tab_state(session, panel); }
    let mut buf = [0u8; 128];
    if let Some(need) = plugin.len().checked_add(1).and_then(|n| n.checked_add(panel.len())) && need <= buf.len() {
        buf[..plugin.len()].copy_from_slice(plugin.as_bytes());
        buf[plugin.len()] = b':';
        buf[plugin.len() + 1..need].copy_from_slice(panel.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buf[..need]) { return app.tab_state(session, key); }
    }
    app.tab_state(session, &resolve_tab_key(plugin, panel, None))
}

/// Whether the window lays out narrow (Desktop's `layout.narrow()`, under 768).
pub fn narrow(app: &App) -> bool {
    app.narrow()
}

fn build_menu_entries(
    app: &App,
    plugin_id: &str,
    mut menu: crate::popup::Menu,
    items: Vec<spec::MenuEntry>,
    depth: usize,
    prefix: &str,
) -> crate::popup::Menu {
    for (idx, e) in items.into_iter().enumerate() {
        menu = match e.kind.unwrap_or_default() {
            spec::MenuEntryKind::Separator => menu.separator(),
            spec::MenuEntryKind::Group => menu.group(e.title.as_deref().unwrap_or_default()),
            spec::MenuEntryKind::Item => {
                let title = e.title.as_deref().unwrap_or_default();
                let enabled = e.enabled.unwrap_or(true);
                let has_children = e.children.as_ref().is_some_and(|c| !c.is_empty());
                if has_children && depth < MAX_MENU_SUBMENU_DEPTH {
                    let children = e.children.unwrap_or_default();
                    let child_prefix = format!("{prefix}{idx}-");
                    let sub_id = e
                        .id
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format!("sub-{prefix}{idx}"));
                    let sub = build_menu_entries(
                        app,
                        plugin_id,
                        crate::popup::Menu::new(title),
                        children,
                        depth + 1,
                        &child_prefix,
                    );
                    menu.submenu_enabled(sub_id, title, enabled, sub)
                } else if has_children {
                    // Depth cap reached: render as a non-interactive disabled entry so clicking
                    // never resolves an empty id.
                    let capped_id = e
                        .id
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format!("sub-cap-{prefix}{idx}"));
                    menu.item(crate::popup::Item::new(capped_id, title).enabled(false))
                } else {
                    let mut item = crate::popup::Item::new(e.id.as_deref().unwrap_or_default(), title);
                    if let Some(icon_name) = e.icon.as_deref().filter(|s| !s.is_empty()) {
                        item = item.icon(opencode_plugin_runtime::icons::resolve(plugin_id, icon_name));
                    }
                    if let Some(detail) = e.detail.filter(|d| !d.is_empty()) {
                        item = item.note(detail);
                    }
                    if let Some(help) = e.help.filter(|text| !text.trim().is_empty()) {
                        item = item.help(help);
                    }
                    let raw_keys = e.shortcut.as_deref().filter(|s| !s.is_empty()).or_else(|| e.keys.as_deref().filter(|s| !s.is_empty()));
                    let strokes = match (raw_keys, &e.keybind) {
                        (Some(keys), _) => keys
                            .parse::<rune::Keybind>()
                            .ok()
                            .and_then(|k| k.chords().first().copied())
                            .into_iter()
                            .collect(),
                        (None, Some(id)) => crate::keymap::command_strokes(app, id),
                        _ => Vec::new(),
                    };
                    if strokes.is_empty()
                        && let Some(raw) = raw_keys
                    {
                        item = item.shortcut(raw);
                    }
                    // Desktop's menus show a shortcut as neutral `Keybind` chips, a plus or minus at a
                    // letter key's width (`fullWidth`); a chord shows one chip per stroke.
                    if !strokes.is_empty() {
                        let caps = crate::keymap::sequence::caps(&strokes).into_iter().map(|c| {
                            match c.as_str() {
                                "+" => "＋".to_owned(),
                                "-" => "－".to_owned(),
                                _ => c,
                            }
                        });
                        item = item.keycaps(caps.collect());
                    }
                    menu.item(
                        item.enabled(enabled)
                            .checked(e.checked.unwrap_or(false))
                            .danger(e.danger.unwrap_or(false)),
                    )
                }
            }
        };
    }
    menu
}

pub(super) fn open_menu_spec(p: &Rc<str>, s: spec::MenuOpenSpec, done: Completer) -> JsResult<()> {
    let anchor = if let Some(key) = s.anchor_key.filter(|k| !k.is_empty()) {
        crate::popup::PopupAnchor::Key(key)
    } else if let (Some(x), Some(y)) = (s.x, s.y) {
        if !x.is_finite() || !y.is_finite() {
            return Err(JsError::runtime("Menu.OpenAsync: x and y must be finite numbers"));
        }
        crate::popup::PopupAnchor::Point(x as f32, y as f32)
    } else {
        return Err(JsError::runtime("Menu.OpenAsync requires anchorKey or both x and y"));
    };
    let mut menu = crate::popup::Menu::new(s.label.as_deref().unwrap_or_default());
    if s.side == Some(spec::Side::Top) {
        menu = menu.above();
    }
    if s.align == Some(spec::Align::End) {
        menu = menu.align(rune::Align::End);
    }
    if let Some(w) = s.min_width.filter(|w| *w > 0.0) {
        menu = menu.min_width(w as f32);
    }
    if let Some(w) = s.width.filter(|w| *w > 0.0) {
        menu = menu.width(w as f32);
    }
    let menu = with_app("Menu.OpenAsync", |app| Ok(build_menu_entries(app, p, menu, s.items, 0, "")))?;
    cx::ask(p, Request::Menu { anchor, menu, done });
    Ok(())
}

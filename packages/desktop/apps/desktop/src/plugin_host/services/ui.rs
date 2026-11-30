//! The window's own surfaces a plugin drives: Toast, Popover, Dialog, Menu, Layout, Links,
//! Commands and Notifications. Reads answer at once; changes are queued and carried out with the
//! transaction the entry came with.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use mlua::{FromLua, Lua, MultiValue, Table, Value};

const MAX_SCROLL_KEYS_PER_PLUGIN: usize = 512;
const MAX_SCROLL_KEY_LEN: usize = 256;
const MAX_MENU_SUBMENU_DEPTH: usize = 8;

/// Kernel slot holding per-window plugin scroll offsets (`Layout:ScrollGet` / `Layout:ScrollSet`).
pub(crate) static LAYOUT_SCROLL: opencode_kernel::Slot<LayoutScrollSlot> = opencode_kernel::Slot::new();

#[derive(Default)]
pub(crate) struct LayoutScrollSlot {
    pub offsets: HashMap<(Rc<str>, String), f64>,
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
    let slot = app.kernel.slots.get_mut(&LAYOUT_SCROLL);
    let full = (plugin.clone(), key);
    if !slot.offsets.contains_key(&full) {
        let count = slot.offsets.keys().filter(|(p, _)| p == plugin).count();
        if count >= MAX_SCROLL_KEYS_PER_PLUGIN {
            return;
        }
    }
    slot.offsets.insert(full, clamped);
}

/// Dependency version for `Dep::LayoutScroll`.
pub(crate) fn scroll_version(app: &App, plugin: &Rc<str>, key: &str) -> u64 {
    let mut h = DefaultHasher::new();
    app.kernel
        .slots
        .untracked(&LAYOUT_SCROLL)
        .offsets
        .get(&(plugin.clone(), key.to_owned()))
        .map(|v| v.to_bits())
        .hash(&mut h);
    h.finish()
}

/// Clears persisted scroll offsets for `plugin` when that plugin stops.
pub(crate) fn clear_plugin_scroll(app: &mut App, plugin: &str) {
    if app
        .kernel
        .slots
        .untracked(&LAYOUT_SCROLL)
        .offsets
        .keys()
        .any(|(p, _)| p.as_ref() == plugin)
    {
        app.kernel
            .slots
            .get_mut(&LAYOUT_SCROLL)
            .offsets
            .retain(|(p, _), _| p.as_ref() != plugin);
    }
}
use opencode_plugin_spec as spec;
use rune_luau::{Completer, Data, Host};

use super::{async_method, method, with_app};
use crate::App;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

fn decode<T: serde::de::DeserializeOwned>(lua: &Lua, v: Value, what: &str) -> mlua::Result<T> {
    Data::from_lua(v, lua)?.decode().map_err(|e| mlua::Error::runtime(format!("{what}: {e}")))
}

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, name: &str, t: &Table) -> mlua::Result<()> {
    let p = vmx.half.id.clone();
    match name {
        "Toast" => toast(lua, &p, t),
        "Popover" => {
            for (name, toggle) in [("Open", false), ("Toggle", true)] {
                let p = p.clone();
                method(lua, t, name, move |lua, spec: Value| {
                    let s: spec::PopoverOpenSpec = decode(lua, spec, "PopoverOpenSpec")?;
                    let side = match s.side {
                        Some(spec::Side::Top) => rune::Side::Top,
                        Some(spec::Side::Left) => rune::Side::Left,
                        Some(spec::Side::Right) => rune::Side::Right,
                        _ => rune::Side::Bottom,
                    };
                    let align = match s.align {
                        Some(spec::Align::Center) => rune::Align::Center,
                        Some(spec::Align::End) => rune::Align::End,
                        _ => rune::Align::Start,
                    };
                    let data = s.data.map_or(Data::Nil, |d| super::json_to_data(&serde_json::Value::Object(d.into_iter().collect())));
                    cx::ask(&p, Request::OpenPopover { id: s.id, anchor: s.anchor_key, trigger: s.trigger_key, side, align, gap: s.gap.unwrap_or(4.0) as f32, data, toggle });
                    Ok(())
                })?;
            }
            let q = p.clone();
            method(lua, t, "Close", move |_, ()| {
                cx::ask(&q, Request::ClosePopover);
                Ok(())
            })?;
            method(lua, t, "IsOpen", move |_, id: String| {
                cx::read(Dep::Popover(p.clone(), id.clone()));
                with_app("Popover:IsOpen", |app| Ok(app.plugins.overlay.popover_open(&p, &id)))
            })
        }
        "Dialog" => {
            let q = p.clone();
            method(lua, t, "Open", move |lua, (id, data): (String, Value)| {
                let data = Data::from_lua(data, lua)?;
                cx::ask(&q, Request::OpenDialog { id, data });
                Ok(())
            })?;
            let q = p.clone();
            method(lua, t, "Close", move |_, ()| {
                cx::ask(&q, Request::CloseDialog);
                Ok(())
            })?;
            method(lua, t, "IsOpen", move |_, id: String| {
                cx::read(Dep::Dialog(p.clone(), id.clone()));
                with_app("Dialog:IsOpen", |app| Ok(app.plugins.dialog.as_ref().is_some_and(|o| o.plugin == p && o.id == id)))
            })?;
            method(lua, t, "AnyOpen", move |_, ()| {
                cx::read(Dep::AnyDialog);
                with_app("Dialog:AnyOpen", |app| Ok(any_dialog_open(app)))
            })?;
            async_method(lua, vmx, t, "ConfirmAsync", "Dialog.ConfirmAsync")?;
            async_method(lua, vmx, t, "AlertAsync", "Dialog.AlertAsync")?;
            async_method(lua, vmx, t, "PromptAsync", "Dialog.PromptAsync")?;
            async_method(lua, vmx, t, "SelectAsync", "Dialog.SelectAsync")
        }
        "Menu" => async_method(lua, vmx, t, "OpenAsync", "Menu.OpenAsync"),
        "Layout" => layout(lua, &p, t),
        "Links" => {
            let q = p.clone();
            method(lua, t, "Open", move |lua, link: Value| {
                let link: spec::Link = decode(lua, link, "Link")?;
                #[cfg(not(target_arch = "wasm32"))]
                let (tool_sid, in_flight) = super::super::commands::current_tool_scope(lua);
                #[cfg(target_arch = "wasm32")]
                let (tool_sid, in_flight): (Option<Option<String>>, Vec<String>) = (None, Vec::new());
                let in_tool = tool_sid.is_some() || !in_flight.is_empty();
                cx::ask(&q, Request::OpenLink { href: link.href, tool_sid, in_tool });
                Ok(true)
            })?;
            method(lua, t, "Exists", |lua, link: Value| {
                let link: spec::Link = decode(lua, link, "Link")?;
                if browser_policy::is_raw_unc_href(&link.href) {
                    return Ok(false);
                }
                let path = if browser_policy::is_file_scheme(&link.href) {
                    let Some(p) = browser_policy::local_file_path(&link.href) else {
                        return Ok(false);
                    };
                    p
                } else {
                    link.href
                };
                Ok(browser_policy::verify_local_path(&path).is_ok())
            })
        }
        "Commands" => {
            let q = p.clone();
            method(lua, t, "Run", move |_, (id, input): (String, Option<String>)| {
                let known = with_app("Commands:Run", |app| Ok(app.catalog().iter().any(|c| c.id == id)))?;
                if known {
                    cx::ask(&q, Request::RunCommand { id, input });
                }
                Ok(known)
            })?;
            method(lua, t, "Keybind", |_, id: String| {
                with_app("Commands:Keybind", |app| {
                    // A chord Settings bound it reads stroke by stroke ("Ctrl+K Ctrl+C", opencode#64395).
                    if let Some(strokes) = crate::keymap::sequence::first(&id) {
                        return Ok(Some(crate::keymap::sequence::label(&strokes)));
                    }
                    let chord = crate::keymap::overrides::command(&id).and_then(|k| k.chords().first().copied()).or_else(|| app.catalog().into_iter().find(|c| c.id == id).and_then(|c| c.chord));
                    Ok(chord.map(crate::keymap::label))
                })
            })
        }
        _ => method(lua, t, "Notify", move |lua, spec: Value| {
            let s: spec::NotificationSpec = decode(lua, spec, "NotificationSpec")?;
            cx::ask(&p, Request::Notify { title: s.title, body: s.body.unwrap_or_default(), session: s.session_id });
            Ok(())
        }),
    }
}

fn toast(lua: &Lua, p: &Rc<str>, t: &Table) -> mlua::Result<()> {
    let q = p.clone();
    method(lua, t, "Show", move |lua, spec: Value| {
        let buttons = buttons(&q, &spec)?;
        let s: spec::ToastSpec = decode(lua, spec, "ToastSpec")?;
        let reveal = s.actions.iter().flatten().find_map(|a| Some((a.label.clone(), a.reveal_path.clone()?)));
        let handle = next_handle();
        cx::ask(&q, Request::Toast { variant: s.variant.unwrap_or_default().as_str().to_owned(), title: s.title, description: s.description.unwrap_or_default(), reveal, persistent: s.persistent == Some(true), buttons, handle });
        toast_handle(lua, &q, handle)
    })?;
    for (name, variant) in [("Info", "default"), ("Success", "success"), ("Error", "error")] {
        let q = p.clone();
        method(lua, t, name, move |lua, (title, description): (String, Option<String>)| {
            let handle = next_handle();
            cx::ask(&q, Request::Toast { variant: variant.to_owned(), title, description: description.unwrap_or_default(), reveal: None, persistent: variant == "error", buttons: Vec::new(), handle });
            toast_handle(lua, &q, handle)
        })?;
    }
    Ok(())
}

fn next_handle() -> u64 {
    thread_local!(static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    NEXT.with(|n| {
        n.set(n.get() + 1);
        n.get()
    })
}

/// A toast's buttons that run plugin code or just close it (`ToastAction.run`, `variant`).
fn buttons(plugin: &Rc<str>, spec: &Value) -> mlua::Result<Vec<crate::status_toast::PluginButton>> {
    let Value::Table(spec) = spec else { return Ok(Vec::new()) };
    let Some(actions) = spec.raw_get::<Option<Table>>("actions")? else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for action in actions.sequence_values::<Table>() {
        let action = action?;
        if action.raw_get::<Option<String>>("revealPath")?.is_some() {
            continue;
        }
        out.push(crate::status_toast::PluginButton {
            label: action.raw_get::<Option<String>>("label")?.unwrap_or_default(),
            secondary: action.raw_get::<Option<String>>("variant")?.as_deref() == Some("secondary"),
            plugin: plugin.clone(),
            run: action.raw_get::<Option<mlua::Function>>("run")?,
            url: action.raw_get::<Option<String>>("openUrl")?,
        });
    }
    Ok(out)
}

/// A `ToastHandle`: `Dismiss` closes its toast while it shows, `Update` replaces what it shows.
fn toast_handle(lua: &Lua, plugin: &Rc<str>, handle: u64) -> mlua::Result<Table> {
    let h = lua.create_table()?;
    let q = plugin.clone();
    method(lua, &h, "Dismiss", move |_, ()| {
        cx::ask(&q, Request::DismissToast(handle));
        Ok(())
    })?;
    let q = plugin.clone();
    method(lua, &h, "Update", move |lua, spec: Value| {
        let buttons = buttons(&q, &spec)?;
        let s: spec::ToastSpec = decode(lua, spec, "ToastSpec")?;
        let reveal = s.actions.iter().flatten().find_map(|a| Some((a.label.clone(), a.reveal_path.clone()?)));
        cx::ask(&q, Request::UpdateToast { handle, variant: s.variant.unwrap_or_default().as_str().to_owned(), title: s.title, description: s.description.unwrap_or_default(), reveal, persistent: s.persistent == Some(true), buttons });
        Ok(())
    })?;
    Ok(h)
}
fn layout(lua: &Lua, p: &Rc<str>, t: &Table) -> mlua::Result<()> {
    let options = |lua: &Lua, v: Value| -> mlua::Result<spec::OpenPanelOptions> { if v.is_nil() { Ok(Default::default()) } else { decode(lua, v, "OpenPanelOptions") } };
    let q = p.clone();
    method(lua, t, "OpenPanel", move |lua, (panel, o): (String, Value)| {
        let o = options(lua, o)?;
        cx::ask(&q, Request::OpenPanel {
            panel,
            session: o.session_id,
            instance: o.instance,
            background: o.background == Some(true),
            mode: o.mode,
            instant: o.transition == Some(spec::Transition::None),
        });
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "TogglePanel", move |lua, (panel, o): (String, Value)| {
        let o = options(lua, o)?;
        cx::ask(&q, Request::TogglePanel {
            panel,
            session: o.session_id,
            instance: o.instance,
            instant: o.transition == Some(spec::Transition::None),
        });
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "ClosePanel", move |lua, (panel, o): (String, Value)| {
        let o = options(lua, o)?;
        cx::ask(&q, Request::ClosePanel { panel, instance: o.instance });
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "HidePanel", move |lua, (panel, o): (String, Value)| {
        let o = options(lua, o)?;
        cx::ask(&q, Request::HidePanel {
            panel,
            session: o.session_id,
            instance: o.instance,
            instant: o.transition == Some(spec::Transition::None),
        });
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "PanelState", move |_, (panel, session): (String, Option<String>)| {
        cx::read(Dep::Panel(q.clone(), panel.clone()));
        with_app("Layout:PanelState", |app| {
            let session = session.as_deref().or(app.active_session_id()).unwrap_or_default();
            Ok(["closed", "listed", "selected", "visible"][panel_state(app, &q, &panel, session) as usize])
        })
    })?;
    method(lua, t, "SideWidth", |_, ()| {
        cx::read(Dep::SideWidth);
        with_app("Layout:SideWidth", |app| {
            let laid_w = app.kernel.slots.get(&crate::panels::SIDE).laid_w.get();
            Ok(f64::from(app.side_width(laid_w)))
        })
    })?;
    let q = p.clone();
    method(lua, t, "ResizeSide", move |_, width: f64| {
        if width.is_finite() {
            cx::ask(&q, Request::ResizeSide(width as f32));
        }
        Ok(())
    })?;
    method(lua, t, "StoredPanels", |lua, session: Option<String>| {
        with_app("Layout:StoredPanels", |app| {
            let sid = session.as_deref().or(app.active_session_id()).unwrap_or_default().to_owned();
            cx::read(Dep::StoredPanels(sid.clone()));
            let root = app.panel_root(&sid);
            let list: Vec<Data> = app
                .kernel
                .slots
                .get(&crate::panels::SIDE)
                .sessions
                .get(root)
                .map(|st| st.tab_state.tabs.all.iter().cloned().map(Data::String).collect())
                .unwrap_or_default();
            mlua::IntoLua::into_lua(Data::List(list), lua)
        })
    })?;
    let q = p.clone();
    method(lua, t, "ScrollGet", move |_, key: String| {
        cx::read(Dep::LayoutScroll(q.clone(), key.clone()));
        with_app("Layout:ScrollGet", |app| {
            Ok(app.kernel.slots.untracked(&LAYOUT_SCROLL).offsets.get(&(q.clone(), key)).copied())
        })
    })?;
    let q = p.clone();
    method(lua, t, "ScrollSet", move |_, (key, offset): (String, f64)| {
        if offset.is_finite() && !key.is_empty() && key.len() <= MAX_SCROLL_KEY_LEN {
            cx::ask(&q, Request::LayoutScroll { key, offset: offset.max(0.0) });
        }
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "OpenSettings", move |_, page: Option<String>| {
        cx::ask(&q, Request::OpenSettings(page));
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "NewDraft", move |_, (directory, prompt): (String, Option<String>)| {
        cx::ask(&q, Request::NewDraft { directory, prompt: prompt.unwrap_or_default() });
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "OpenDraft", move |lua, spec: Value| {
        let spec: opencode_plugin_spec::DraftSpec = Data::from_lua(spec, lua)?.decode().map_err(|e| mlua::Error::runtime(format!("DraftSpec: {e}")))?;
        cx::ask(&q, Request::OpenDraft { server: spec.server_key, directory: spec.directory, prompt: spec.prompt.unwrap_or_default() });
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "OpenProject", move |_, (server, title): (String, Option<String>)| {
        cx::ask(&q, Request::OpenProject { server, title: title.unwrap_or_default() });
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "OpenDrawerView", move |lua, (title, data): (String, Value)| {
        let data = Data::from_lua(data, lua)?;
        cx::ask(&q, Request::DrawerView { title, data });
        Ok(())
    })?;
    method(lua, t, "Narrow", |_, ()| {
        cx::read(Dep::Narrow);
        with_app("Layout:Narrow", |app| Ok(narrow(app)))
    })?;
    method(lua, t, "PanelSidebar", |lua, ()| {
        cx::read(Dep::Sidebar);
        with_app("Layout:PanelSidebar", |app| {
            let s = &app.workspace_panes.panel_sidebar;
            let width = s.width.unwrap_or(crate::plugin_host::native::sidebar::DEFAULT_W);
            mlua::IntoLua::into_lua(super::map([("opened", Data::Bool(s.opened)), ("width", Data::Number(f64::from(width))), ("side", Data::String(s.side.name().into()))]), lua)
        })
    })?;
    method(lua, t, "RegionOpen", |_, session: Option<String>| {
        cx::read(Dep::Browser);
        with_app("Layout:RegionOpen", |app| {
            let session = session.as_deref().or(app.active_session_id()).unwrap_or_default();
            Ok(app.kernel.slots.get(&crate::panels::SIDE).sessions.get(app.panel_root(session)).is_some_and(|st| st.visibility.open()))
        })
    })?;
    method(lua, t, "RegionFocused", |_, ()| {
        with_app("Layout:RegionFocused", |app| Ok(app.kernel.slots.get(&crate::panels::SIDE).focus.is_focused() && !app.composer.focused && !app.popup.holds_focus()))
    })?;
    let q = p.clone();
    method(lua, t, "Focus", move |_, key: String| {
        cx::ask(&q, Request::Focus(key));
        Ok(())
    })?;
    method(lua, t, "TogglePanelSidebar", |_, ()| {
        with_app("Layout:TogglePanelSidebar", |app| {
            app.later(Box::new(|s: &mut App, tx: &mut rune::Tx| {
                tx.instant();
                s.workspace_panes.panel_sidebar.toggle();
                crate::plugin_host::bump();
            }));
            Ok(())
        })
    })?;
    // `PanelSidebar.move` (`packages/plugin/src/gui/solid.ts`): one edge for every side panel.
    method(lua, t, "MovePanelSidebar", |_, side: String| {
        with_app("Layout:MovePanelSidebar", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut rune::Tx| {
                tx.instant();
                s.workspace_panes.panel_sidebar.move_to(crate::plugin_host::native::sidebar::Side::parse(&side));
                crate::plugin_host::bump();
            }));
            Ok(())
        })
    })
}

/// Where a plugin's panel is in a session: 0 closed, 1 listed, 2 selected, 3 on screen.
pub fn panel_state(app: &App, plugin: &str, panel: &str, session: &str) -> u64 {
    app.tab_state(session, &resolve_tab_key(plugin, panel, None))
}

/// Whether the window lays out narrow (Desktop's `layout.narrow()`, under 768).
pub fn narrow(app: &App) -> bool {
    app.narrow()
}

pub fn asyncs(host: &Host<'_>, t: &Table, half: &Rc<Half>) -> mlua::Result<()> {
    let p = half.id.clone();
    t.raw_set("Menu.OpenAsync", host.async_function("Menu:OpenAsync", move |lua, a: MultiValue, done: Completer| open_menu(lua, &p, a, done))?)?;
    let p = half.id.clone();
    t.raw_set("Dialog.ConfirmAsync", host.async_function("Dialog:ConfirmAsync", move |lua, a: MultiValue, done: Completer| dialog_confirm(lua, &p, a, done))?)?;
    let p = half.id.clone();
    t.raw_set("Dialog.AlertAsync", host.async_function("Dialog:AlertAsync", move |lua, a: MultiValue, done: Completer| dialog_alert(lua, &p, a, done))?)?;
    let p = half.id.clone();
    t.raw_set("Dialog.PromptAsync", host.async_function("Dialog:PromptAsync", move |lua, a: MultiValue, done: Completer| dialog_prompt(lua, &p, a, done))?)?;
    let p = half.id.clone();
    t.raw_set("Dialog.SelectAsync", host.async_function("Dialog:SelectAsync", move |lua, a: MultiValue, done: Completer| dialog_select(lua, &p, a, done))?)
}

fn dialog_confirm(lua: &Lua, p: &Rc<str>, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (spec_val,): (Value,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
    let s: spec::DialogConfirmSpec = decode(lua, spec_val, "DialogConfirmSpec")?;
    cx::ask(
        p,
        Request::PromptDialog(crate::plugin_host::ui::prompt_dialog::PromptDialogRequest::Confirm {
            plugin: p.clone(),
            title: s.title,
            body: s.body,
            confirm_label: s.confirm_label.unwrap_or_else(|| opencode_i18n::t!("ui.common.confirm").to_owned()),
            cancel_label: s.cancel_label.unwrap_or_else(|| opencode_i18n::t!("common.cancel").to_owned()),
            destructive: s.destructive == Some(true),
            done,
        }),
    );
    Ok(())
}

fn dialog_alert(lua: &Lua, p: &Rc<str>, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (spec_val,): (Value,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
    let s: spec::DialogAlertSpec = decode(lua, spec_val, "DialogAlertSpec")?;
    cx::ask(
        p,
        Request::PromptDialog(crate::plugin_host::ui::prompt_dialog::PromptDialogRequest::Alert {
            plugin: p.clone(),
            title: s.title,
            body: s.body,
            ok_label: s.ok_label.unwrap_or_else(|| opencode_i18n::t!("common.ok").to_owned()),
            done,
        }),
    );
    Ok(())
}

fn dialog_prompt(lua: &Lua, p: &Rc<str>, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (spec_val,): (Value,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
    let s: spec::DialogPromptSpec = decode(lua, spec_val, "DialogPromptSpec")?;
    cx::ask(
        p,
        Request::PromptDialog(crate::plugin_host::ui::prompt_dialog::PromptDialogRequest::Prompt {
            plugin: p.clone(),
            title: s.title,
            body: s.body,
            initial: s.initial.unwrap_or_default(),
            placeholder: s.placeholder.unwrap_or_default(),
            confirm_label: s.confirm_label.unwrap_or_else(|| opencode_i18n::t!("common.ok").to_owned()),
            cancel_label: s.cancel_label.unwrap_or_else(|| opencode_i18n::t!("common.cancel").to_owned()),
            secret: s.secret == Some(true),
            done,
        }),
    );
    Ok(())
}

fn dialog_select(lua: &Lua, p: &Rc<str>, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (spec_val,): (Value,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
    let s: spec::DialogSelectSpec = decode(lua, spec_val, "DialogSelectSpec")?;
    let options = s
        .options
        .into_iter()
        .map(|o| crate::plugin_host::ui::prompt_dialog::SelectOption {
            value: o.value,
            label: o.label,
            description: o.description,
            group: o.group,
        })
        .collect();
    cx::ask(
        p,
        Request::PromptDialog(crate::plugin_host::ui::prompt_dialog::PromptDialogRequest::Select {
            plugin: p.clone(),
            title: s.title,
            body: s.body,
            options,
            initial_value: s.value,
            placeholder: s.placeholder,
            done,
        }),
    );
    Ok(())
}

fn build_menu_entries(
    app: &App,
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
                    let sub_id = e.id.filter(|s| !s.is_empty()).unwrap_or_else(|| format!("sub-{prefix}{idx}"));
                    let sub = build_menu_entries(app, crate::popup::Menu::new(title), children, depth + 1, &child_prefix);
                    menu.submenu_enabled(sub_id, title, enabled, sub)
                } else if has_children {
                    // Depth cap reached: render as a non-interactive disabled entry so clicking
                    // never resolves an empty id.
                    let capped_id = e.id.filter(|s| !s.is_empty()).unwrap_or_else(|| format!("sub-cap-{prefix}{idx}"));
                    menu.item(crate::popup::Item::new(capped_id, title).enabled(false))
                } else {
                    let mut item = crate::popup::Item::new(e.id.as_deref().unwrap_or_default(), title);
                    if let Some(detail) = e.detail.filter(|d| !d.is_empty()) {
                        item = item.note(detail);
                    }
                    let strokes = match (&e.keys, &e.keybind) {
                        (Some(keys), _) => keys.parse::<rune::Keybind>().ok().and_then(|k| k.chords().first().copied()).into_iter().collect(),
                        (None, Some(id)) => crate::keymap::command_strokes(app, id),
                        _ => Vec::new(),
                    };
                    // Desktop's menus show a shortcut as neutral `Keybind` chips, a plus or minus at a
                    // letter key's width (`fullWidth`); a chord shows one chip per stroke.
                    if !strokes.is_empty() {
                        let caps = crate::keymap::sequence::caps(&strokes).into_iter().map(|c| match c.as_str() {
                            "+" => "＋".to_owned(),
                            "-" => "－".to_owned(),
                            _ => c,
                        });
                        item = item.keycaps(caps.collect());
                    }
                    menu.item(item.enabled(enabled).checked(e.checked.unwrap_or(false)).danger(e.danger.unwrap_or(false)))
                }
            }
        };
    }
    menu
}

fn open_menu(lua: &Lua, p: &Rc<str>, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (spec,): (Value,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
    let s: spec::MenuOpenSpec = decode(lua, spec, "MenuOpenSpec")?;
    let anchor = if let Some(key) = s.anchor_key.filter(|k| !k.is_empty()) {
        crate::popup::PopupAnchor::Key(key)
    } else if let (Some(x), Some(y)) = (s.x, s.y) {
        if !x.is_finite() || !y.is_finite() {
            return Err(mlua::Error::runtime("Menu:OpenAsync: x and y must be finite numbers"));
        }
        crate::popup::PopupAnchor::Point(x as f32, y as f32)
    } else {
        return Err(mlua::Error::runtime("Menu:OpenAsync requires anchorKey or both x and y"));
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
    let menu = with_app("Menu:OpenAsync", |app| Ok(build_menu_entries(app, menu, s.items, 0, "")))?;
    cx::ask(p, Request::Menu { anchor, menu, done });
    Ok(())
}

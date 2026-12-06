//! The window's own surfaces a plugin drives: Toast, Popover, Dialog, Menu, Layout, Links,
//! Commands and Notifications. Reads answer at once; changes are queued and carried out with the
//! transaction the entry came with.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_spec as spec;

use super::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsFn, JsResult, Val, arg_data, arg_decode, arg_f64,
    arg_opt_decode, arg_opt_str, arg_str, arg_val, async_method, data_to_val, method, with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;

const MAX_SCROLL_KEYS_PER_PLUGIN: usize = 512;
const MAX_SCROLL_KEY_LEN: usize = 256;
const MAX_MENU_SUBMENU_DEPTH: usize = 8;

/// Kernel slot holding per-window plugin scroll offsets (`Layout.ScrollGet` / `Layout.ScrollSet`).
pub(crate) static LAYOUT_SCROLL: opencode_kernel::Slot<LayoutScrollSlot> =
    opencode_kernel::Slot::new();

#[derive(Default)]
pub(crate) struct LayoutScrollSlot {
    pub offsets: HashMap<Rc<str>, HashMap<String, f64>>,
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
    Data::from_val(ctx, v)
        .decode()
        .map_err(|e| JsError::runtime(format!("{what}: {e}")))
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    let p = vmx.half.id.clone();
    match name {
        "Toast" => toast(ctx, &p, obj),
        "Popover" => {
            for (method_name, toggle) in [("Open", false), ("Toggle", true)] {
                let p = p.clone();
                method(ctx, obj, method_name, move |ctx, args| {
                    let s: spec::PopoverOpenSpec = arg_decode(ctx, args, 0, "PopoverOpenSpec")?;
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
                    let data = s.data.map_or(Data::Nil, |d| {
                        super::json_to_data(&serde_json::Value::Object(d.into_iter().collect()))
                    });
                    cx::ask(
                        &p,
                        Request::OpenPopover {
                            id: s.id,
                            anchor: s.anchor_key,
                            trigger: s.trigger_key,
                            side,
                            align,
                            gap: s.gap.unwrap_or(4.0) as f32,
                            data,
                            toggle,
                        },
                    );
                    Ok(Val::UNDEFINED)
                });
            }
            let q = p.clone();
            method(ctx, obj, "Close", move |_, _| {
                cx::ask(&q, Request::ClosePopover);
                Ok(Val::UNDEFINED)
            });
            method(ctx, obj, "IsOpen", move |ctx, args| {
                let id = arg_str(ctx, args, 0)?;
                cx::read(Dep::Popover(p.clone(), id.clone()));
                with_app("Popover.IsOpen", |app| {
                    Ok(Val::bool(app.plugins.overlay.popover_open(&p, &id)))
                })
            });
            Ok(())
        }
        "Dialog" => {
            let q = p.clone();
            method(ctx, obj, "Open", move |ctx, args| {
                let id = arg_str(ctx, args, 0)?;
                let data = arg_data(ctx, args, 1)?;
                cx::ask(&q, Request::OpenDialog { id, data });
                Ok(Val::UNDEFINED)
            });
            let q = p.clone();
            method(ctx, obj, "Close", move |_, _| {
                cx::ask(&q, Request::CloseDialog);
                Ok(Val::UNDEFINED)
            });
            let q = p.clone();
            method(ctx, obj, "IsOpen", move |ctx, args| {
                let id = arg_str(ctx, args, 0)?;
                cx::read(Dep::Dialog(q.clone(), id.clone()));
                with_app("Dialog.IsOpen", |app| {
                    Ok(Val::bool(
                        app.plugins.dialog.as_ref().is_some_and(|o| o.plugin == q && o.id == id),
                    ))
                })
            });
            method(ctx, obj, "AnyOpen", move |_, _| {
                cx::read(Dep::AnyDialog);
                with_app("Dialog.AnyOpen", |app| Ok(Val::bool(any_dialog_open(app))))
            });
            let q = p.clone();
            async_method(ctx, obj, "ConfirmAsync", move |ctx, a, d| dialog_confirm(ctx, &q, a, d))?;
            let q = p.clone();
            async_method(ctx, obj, "AlertAsync", move |ctx, a, d| dialog_alert(ctx, &q, a, d))?;
            let q = p.clone();
            async_method(ctx, obj, "PromptAsync", move |ctx, a, d| dialog_prompt(ctx, &q, a, d))?;
            async_method(ctx, obj, "SelectAsync", move |ctx, a, d| dialog_select(ctx, &p, a, d))
        }
        "Menu" => async_method(ctx, obj, "OpenAsync", move |ctx, args, done| {
            open_menu(ctx, &p, args, done)
        }),
        "Layout" => layout(ctx, &p, obj),
        "Links" => {
            let q = p.clone();
            method(ctx, obj, "Open", move |ctx, args| {
                let link: spec::Link = arg_decode(ctx, args, 0, "Link")?;
                #[cfg(not(target_arch = "wasm32"))]
                let (tool_sid, in_flight) = super::super::commands::current_tool_scope(ctx);
                #[cfg(target_arch = "wasm32")]
                let (tool_sid, in_flight): (Option<Option<String>>, Vec<String>) = (None, Vec::new());
                let in_tool = tool_sid.is_some() || !in_flight.is_empty();
                cx::ask(&q, Request::OpenLink { href: link.href, tool_sid, in_tool });
                Ok(Val::bool(true))
            });
            method(ctx, obj, "Exists", |ctx, args| {
                let link: spec::Link = arg_decode(ctx, args, 0, "Link")?;
                if browser_policy::is_raw_unc_href(&link.href) {
                    return Ok(Val::bool(false));
                }
                let path = if browser_policy::is_file_scheme(&link.href) {
                    let Some(p) = browser_policy::local_file_path(&link.href) else {
                        return Ok(Val::bool(false));
                    };
                    p
                } else {
                    link.href
                };
                Ok(Val::bool(browser_policy::verify_local_path(&path).is_ok()))
            });
            Ok(())
        }
        "Commands" => {
            let q = p.clone();
            method(ctx, obj, "Run", move |ctx, args| {
                let id = arg_str(ctx, args, 0)?;
                let input = arg_opt_str(ctx, args, 1)?;
                let known = with_app("Commands.Run", |app| {
                    let builtin = app.kernel.commands.iter_with_chords().any(|(c, _)| c.id == id);
                    let plugin = !builtin
                        && app.plugins.listed().any(|(_, p)| {
                            p.half.contribs.borrow().commands.iter().any(|c| c.key == id)
                        });
                    Ok(builtin || plugin)
                })?;
                if known {
                    cx::ask(&q, Request::RunCommand { id, input });
                }
                Ok(Val::bool(known))
            });
            method(ctx, obj, "Keybind", |ctx, args| {
                let id = arg_str(ctx, args, 0)?;
                let label = with_app("Commands.Keybind", |app| {
                    // A chord Settings bound it reads stroke by stroke ("Ctrl+K Ctrl+C", opencode#64395).
                    if let Some(strokes) = crate::keymap::sequence::first(&id) {
                        return Ok(Some(crate::keymap::sequence::label(&strokes)));
                    }
                    let chord = crate::keymap::overrides::command(&id)
                        .and_then(|k| k.chords().first().copied())
                        .or_else(|| {
                            app.kernel
                                .commands
                                .iter_with_chords()
                                .find(|(c, _)| c.id == id)
                                .and_then(|(c, chord)| {
                                    if c.bind_id.and_then(crate::keymap::Bind::by_id).is_some() {
                                        None
                                    } else {
                                        chord
                                    }
                                })
                        })
                        .or_else(|| {
                            app.plugins.listed().find_map(|(_, p)| {
                                p.half
                                    .contribs
                                    .borrow()
                                    .commands
                                    .iter()
                                    .find(|c| c.key == id)
                                    .and_then(|c| c.spec.bind.as_deref())
                                    .and_then(|b| b.parse::<rune::Keybind>().ok())
                                    .and_then(|k| k.chords().first().copied())
                            })
                        });
                    Ok(chord.map(crate::keymap::label))
                })?;
                Ok(match label {
                    Some(s) => ctx.new_str(&s),
                    None => Val::NULL,
                })
            });
            Ok(())
        }
        _ => super::notifications::build(ctx, vmx, obj),
    }
}

fn toast(ctx: &mut HostCtx<'_>, p: &Rc<str>, obj: Val) -> JsResult<()> {
    let q = p.clone();
    method(ctx, obj, "Show", move |ctx, args| {
        let spec_val = arg_val(args, 0);
        let buttons = buttons(ctx, &q, spec_val);
        let s: spec::ToastSpec = decode(ctx, spec_val, "ToastSpec")?;
        let reveal =
            s.actions.iter().flatten().find_map(|a| Some((a.label.clone(), a.reveal_path.clone()?)));
        let handle = next_handle();
        cx::ask(&q, Request::Toast {
            variant: s.variant.unwrap_or_default().as_str().to_owned(),
            title: s.title,
            description: s.description.unwrap_or_default(),
            reveal,
            persistent: s.persistent == Some(true),
            buttons,
            handle,
        });
        Ok(toast_handle(ctx, &q, handle))
    });
    for (name, variant) in [("Info", "default"), ("Success", "success"), ("Error", "error")] {
        let q = p.clone();
        method(ctx, obj, name, move |ctx, args| {
            let title = arg_str(ctx, args, 0)?;
            let description = arg_opt_str(ctx, args, 1)?;
            let handle = next_handle();
            cx::ask(&q, Request::Toast {
                variant: variant.to_owned(),
                title,
                description: description.unwrap_or_default(),
                reveal: None,
                persistent: variant == "error",
                buttons: Vec::new(),
                handle,
            });
            Ok(toast_handle(ctx, &q, handle))
        });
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
fn buttons(ctx: &mut HostCtx<'_>, plugin: &Rc<str>, spec: Val) -> Vec<crate::status_toast::PluginButton> {
    if !ctx.is_object(spec) {
        return Vec::new();
    }
    let k_actions = ctx.key("actions");
    let Some(actions) = ctx.obj_get(spec, k_actions) else {
        return Vec::new();
    };
    let Some(len) = ctx.array_len(actions) else {
        return Vec::new();
    };
    let (k_reveal, k_label, k_variant, k_run, k_url) = (
        ctx.key("revealPath"),
        ctx.key("label"),
        ctx.key("variant"),
        ctx.key("run"),
        ctx.key("openUrl"),
    );
    let mut out = Vec::new();
    for i in 0..len {
        let action = ctx.array_get(actions, i).unwrap_or(Val::UNDEFINED);
        if !ctx.is_object(action) {
            continue;
        }
        if ctx.obj_get(action, k_reveal).and_then(|v| ctx.as_str(v)).is_some() {
            continue;
        }
        let label = ctx.obj_get(action, k_label).and_then(|v| ctx.as_str(v)).unwrap_or_default();
        let secondary = ctx.obj_get(action, k_variant).and_then(|v| ctx.as_str(v)).as_deref() == Some("secondary");
        let run = ctx.obj_get(action, k_run).filter(|v| !v.is_nullish()).and_then(|v| JsFn::pin(ctx, v));
        let url = ctx.obj_get(action, k_url).and_then(|v| ctx.as_str(v));
        out.push(crate::status_toast::PluginButton { label, secondary, plugin: plugin.clone(), run, url });
    }
    out
}

/// A `ToastHandle`: `Dismiss` closes its toast while it shows, `Update` replaces what it shows.
fn toast_handle(ctx: &mut HostCtx<'_>, plugin: &Rc<str>, handle: u64) -> Val {
    let h = ctx.new_object(2);
    let q = plugin.clone();
    method(ctx, h, "Dismiss", move |_, _| {
        cx::ask(&q, Request::DismissToast(handle));
        Ok(Val::UNDEFINED)
    });
    let q = plugin.clone();
    method(ctx, h, "Update", move |ctx, args| {
        let spec_val = arg_val(args, 0);
        let buttons = buttons(ctx, &q, spec_val);
        let s: spec::ToastSpec = decode(ctx, spec_val, "ToastSpec")?;
        let reveal =
            s.actions.iter().flatten().find_map(|a| Some((a.label.clone(), a.reveal_path.clone()?)));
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

fn layout(ctx: &mut HostCtx<'_>, p: &Rc<str>, obj: Val) -> JsResult<()> {
    let q = p.clone();
    method(ctx, obj, "OpenPanel", move |ctx, args| {
        let panel = arg_str(ctx, args, 0)?;
        let o: spec::OpenPanelOptions = arg_opt_decode(ctx, args, 1, "OpenPanelOptions")?;
        cx::ask(&q, Request::OpenPanel {
            panel,
            session: o.session_id,
            instance: o.instance,
            pane: o.pane,
            background: o.background == Some(true),
            mode: o.mode,
            instant: o.transition == Some(spec::Transition::None),
        });
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "TogglePanel", move |ctx, args| {
        let panel = arg_str(ctx, args, 0)?;
        let o: spec::OpenPanelOptions = arg_opt_decode(ctx, args, 1, "OpenPanelOptions")?;
        cx::ask(&q, Request::TogglePanel { panel, session: o.session_id, instance: o.instance, pane: o.pane, instant: o.transition == Some(spec::Transition::None) });
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "ClosePanel", move |ctx, args| {
        let panel = arg_str(ctx, args, 0)?;
        let o: spec::OpenPanelOptions = arg_opt_decode(ctx, args, 1, "OpenPanelOptions")?;
        cx::ask(&q, Request::ClosePanel { panel, instance: o.instance });
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "HidePanel", move |ctx, args| {
        let panel = arg_str(ctx, args, 0)?;
        let o: spec::OpenPanelOptions = arg_opt_decode(ctx, args, 1, "OpenPanelOptions")?;
        cx::ask(&q, Request::HidePanel {
            panel,
            session: o.session_id,
            instance: o.instance,
            instant: o.transition == Some(spec::Transition::None),
        });
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "PanelState", move |ctx, args| {
        let panel = arg_str(ctx, args, 0)?;
        let session = arg_opt_str(ctx, args, 1)?;
        cx::read(Dep::Panel(q.clone(), panel.clone()));
        let state = with_app("Layout.PanelState", |app| {
            let session = session.as_deref().or(app.active_session_id()).unwrap_or_default();
            Ok(["closed", "listed", "selected", "visible"][panel_state(app, &q, &panel, session) as usize])
        })?;
        Ok(ctx.new_str(state))
    });
    method(ctx, obj, "SideWidth", |_, _| {
        cx::read(Dep::SideWidth);
        with_app("Layout.SideWidth", |app| {
            let laid_w = app.kernel.slots.get(&crate::panels::SIDE).laid_w.get();
            Ok(Val::num(f64::from(app.side_width(laid_w))))
        })
    });
    let q = p.clone();
    method(ctx, obj, "ResizeSide", move |_, args| {
        let width = arg_f64(args, 0)?;
        if width.is_finite() { cx::ask(&q, Request::ResizeSide(width as f32)); }
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "SetPanelCompact", move |ctx, args| {
        cx::ask(&q, Request::SetPanelCompact { panel: arg_str(ctx, args, 0)?, compact: super::arg_bool(args, 1)? });
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "StoredPanels", |ctx, args| {
        let session = arg_opt_str(ctx, args, 0)?;
        with_app("Layout.StoredPanels", |app| {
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
            Ok(data_to_val(ctx, &Data::List(list)))
        })
    });
    let q = p.clone();
    method(ctx, obj, "ScrollGet", move |ctx, args| {
        let key = arg_str(ctx, args, 0)?;
        cx::read(Dep::LayoutScroll(q.clone(), key.clone()));
        with_app("Layout.ScrollGet", |app| {
            let off = app.kernel.slots.untracked(&LAYOUT_SCROLL).offsets.get(q.as_ref()).and_then(|m| m.get(&key)).copied();
            Ok(off.map_or(Val::NULL, Val::num))
        })
    });
    let q = p.clone();
    method(ctx, obj, "ScrollSet", move |ctx, args| {
        let key = arg_str(ctx, args, 0)?;
        let offset = arg_f64(args, 1)?;
        if offset.is_finite() && !key.is_empty() && key.len() <= MAX_SCROLL_KEY_LEN {
            cx::ask(&q, Request::LayoutScroll { key, offset: offset.max(0.0) });
        }
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "OpenSettings", move |ctx, args| {
        let page = arg_opt_str(ctx, args, 0)?;
        cx::ask(&q, Request::OpenSettings(page));
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "NewDraft", move |ctx, args| {
        let directory = arg_str(ctx, args, 0)?;
        let prompt = arg_opt_str(ctx, args, 1)?;
        cx::ask(&q, Request::NewDraft { directory, prompt: prompt.unwrap_or_default() });
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "OpenDraft", move |ctx, args| {
        let spec: opencode_plugin_spec::DraftSpec = arg_decode(ctx, args, 0, "DraftSpec")?;
        cx::ask(&q, Request::OpenDraft {
            server: spec.server_key,
            directory: spec.directory,
            prompt: spec.prompt.unwrap_or_default(),
        });
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "OpenProject", move |ctx, args| {
        let server = arg_str(ctx, args, 0)?;
        let title = arg_opt_str(ctx, args, 1)?;
        cx::ask(&q, Request::OpenProject { server, title: title.unwrap_or_default() });
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "OpenDrawerView", move |ctx, args| {
        let title = arg_str(ctx, args, 0)?;
        let data = arg_data(ctx, args, 1)?;
        cx::ask(&q, Request::DrawerView { title, data });
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Narrow", |_, _| {
        cx::read(Dep::Narrow);
        with_app("Layout.Narrow", |app| Ok(Val::bool(narrow(app))))
    });
    method(ctx, obj, "PanelSidebar", |ctx, _| {
        cx::read(Dep::Sidebar);
        with_app("Layout.PanelSidebar", |app| {
            let pane_w = crate::plugin_host::native::sidebar::current_panel_width(app);
            let s = &app.workspace_panes.panel_sidebar;
            let width = s.width.unwrap_or(crate::plugin_host::native::sidebar::DEFAULT_W);
            let data = super::map([
                ("opened", Data::Bool(s.is_opened(pane_w))),
                ("width", Data::Number(f64::from(width))),
                ("side", Data::String(s.side.name().into())),
            ]);
            Ok(data_to_val(ctx, &data))
        })
    });
    method(ctx, obj, "RegionOpen", |ctx, args| {
        let session = arg_opt_str(ctx, args, 0)?;
        cx::read(Dep::Browser);
        with_app("Layout.RegionOpen", |app| {
            let session = session.as_deref().or(app.active_session_id()).unwrap_or_default();
            let open = app.kernel.slots.get(&crate::panels::SIDE).sessions.get(app.panel_root(session)).is_some_and(|st| st.visibility.open());
            Ok(Val::bool(open))
        })
    });
    method(ctx, obj, "RegionFocused", |_, _| {
        with_app("Layout.RegionFocused", |app| {
            Ok(Val::bool(
                app.kernel.slots.get(&crate::panels::SIDE).focus.is_focused()
                    && !app.composer.focused
                    && !app.popup.holds_focus(),
            ))
        })
    });
    let q = p.clone();
    method(ctx, obj, "Focus", move |ctx, args| {
        let key = arg_str(ctx, args, 0)?;
        cx::ask(&q, Request::Focus(key));
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "TogglePanelSidebar", |_, _| {
        with_app("Layout.TogglePanelSidebar", |app| {
            app.later(Box::new(|s: &mut App, tx: &mut rune::Tx| {
                tx.instant();
                let pane_w = crate::plugin_host::native::sidebar::current_panel_width(s);
                s.workspace_panes.panel_sidebar.toggle_for(pane_w);
                crate::plugin_host::bump();
            }));
            Ok(Val::UNDEFINED)
        })
    });
    // `PanelSidebar.move` (`packages/plugin/src/gui/solid.ts`): one edge for every side panel.
    method(ctx, obj, "MovePanelSidebar", |ctx, args| {
        let side = arg_str(ctx, args, 0)?;
        with_app("Layout.MovePanelSidebar", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut rune::Tx| {
                tx.instant();
                s.workspace_panes
                    .panel_sidebar
                    .move_to(crate::plugin_host::native::sidebar::Side::parse(&side));
                crate::plugin_host::bump();
            }));
            Ok(Val::UNDEFINED)
        })
    });
    Ok(())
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

fn dialog_confirm(ctx: &mut HostCtx<'_>, p: &Rc<str>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let s: spec::DialogConfirmSpec = arg_decode(ctx, args, 0, "DialogConfirmSpec")?;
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

fn dialog_alert(ctx: &mut HostCtx<'_>, p: &Rc<str>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let s: spec::DialogAlertSpec = arg_decode(ctx, args, 0, "DialogAlertSpec")?;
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

fn dialog_prompt(ctx: &mut HostCtx<'_>, p: &Rc<str>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let s: spec::DialogPromptSpec = arg_decode(ctx, args, 0, "DialogPromptSpec")?;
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

fn dialog_select(ctx: &mut HostCtx<'_>, p: &Rc<str>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let s: spec::DialogSelectSpec = arg_decode(ctx, args, 0, "DialogSelectSpec")?;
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
                    let sub_id = e
                        .id
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format!("sub-{prefix}{idx}"));
                    let sub = build_menu_entries(
                        app,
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
                    if let Some(detail) = e.detail.filter(|d| !d.is_empty()) {
                        item = item.note(detail);
                    }
                    let strokes = match (&e.keys, &e.keybind) {
                        (Some(keys), _) => keys
                            .parse::<rune::Keybind>()
                            .ok()
                            .and_then(|k| k.chords().first().copied())
                            .into_iter()
                            .collect(),
                        (None, Some(id)) => crate::keymap::command_strokes(app, id),
                        _ => Vec::new(),
                    };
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

fn open_menu(ctx: &mut HostCtx<'_>, p: &Rc<str>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let s: spec::MenuOpenSpec = arg_decode(ctx, args, 0, "MenuOpenSpec")?;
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
    let menu = with_app("Menu.OpenAsync", |app| Ok(build_menu_entries(app, menu, s.items, 0, "")))?;
    cx::ask(p, Request::Menu { anchor, menu, done });
    Ok(())
}

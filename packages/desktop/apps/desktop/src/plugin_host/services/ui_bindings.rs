//! Typed contract service hosts for `Popover`, `Dialog`, `Menu`, `Layout`, `Links`, and `Commands`
//! (split from `ui.rs`).

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, TypedCompleter, services as svc_bindings};
use opencode_plugin_spec as spec;

use super::{Data, HostCtx, JsResult, Val, arg_str, method, with_app};
use crate::App;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::ui::prompt_dialog::{
    AlertDialogSpec, ConfirmDialogSpec, PromptDialogRequest, PromptDialogRequestKind, PromptInputSpec,
    SelectDialogSpec, SelectOption,
};

struct PopoverHost(Rc<str>);

impl PopoverHost {
    fn open_or_toggle(&self, s: spec::PopoverOpenSpec, toggle: bool) -> JsResult<()> {
        let anchor_key = s.anchor_key.filter(|k| !k.is_empty());
        let point = match (s.x, s.y) {
            (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some([x as f32, y as f32]),
            (Some(_), Some(_)) => {
                return Err(rune_psychoscript::JsError::runtime("Popover.Open: x and y must be finite numbers"));
            }
            _ => None,
        };
        if anchor_key.is_none() && point.is_none() {
            return Err(rune_psychoscript::JsError::runtime("Popover.Open requires anchorKey or both x and y"));
        }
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
        cx::ask(&self.0, Request::OpenPopover {
            id: s.id,
            anchor: anchor_key.unwrap_or_default(),
            point,
            offset: s.offset.filter(|o| o.is_finite()).unwrap_or(0.0) as f32,
            trigger: s.trigger_key,
            side,
            align,
            gap: s.gap.unwrap_or(4.0) as f32,
            data,
            toggle,
        });
        Ok(())
    }
}

impl svc_bindings::popover::Service for PopoverHost {
    fn open(&self, _ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()> {
        self.open_or_toggle(spec, false)
    }

    fn toggle(&self, _ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()> {
        self.open_or_toggle(spec, true)
    }

    fn close(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        cx::ask(&self.0, Request::ClosePopover);
        Ok(())
    }

    fn is_open(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        cx::read(Dep::Popover(self.0.clone(), id.clone()));
        with_app("Popover.IsOpen", |app| Ok(app.plugins.overlay.popover_open(&self.0, &id)))
    }
}

struct DialogHost(Rc<str>);

impl DialogHost {
    fn ask_prompt(
        &self,
        title: String,
        body: Option<String>,
        done: rune_psychoscript::Completer,
        kind: PromptDialogRequestKind,
    ) -> JsResult<()> {
        cx::ask(&self.0, Request::PromptDialog(PromptDialogRequest::new(self.0.clone(), title, body, done, kind)));
        Ok(())
    }
}

impl svc_bindings::dialog::Service for DialogHost {
    fn open(&self, ctx: &mut HostCtx<'_>, id: String, data: Option<Val>) -> JsResult<()> {
        let data = data.map_or(Data::Nil, |v| Data::from_val(ctx, v));
        cx::ask(&self.0, Request::OpenDialog { id, data });
        Ok(())
    }

    fn close(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        cx::ask(&self.0, Request::CloseDialog);
        Ok(())
    }

    fn is_open(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        cx::read(Dep::Dialog(self.0.clone(), id.clone()));
        with_app("Dialog.IsOpen", |app| {
            Ok(app.plugins.dialog.as_ref().is_some_and(|o| o.plugin == self.0 && o.id == id))
        })
    }

    fn any_open(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::AnyDialog);
        with_app("Dialog.AnyOpen", |app| Ok(super::ui::any_dialog_open(app)))
    }

    fn confirm_async(&self, _ctx: &mut HostCtx<'_>, s: spec::DialogConfirmSpec, done: TypedCompleter<bool>) -> JsResult<()> {
        self.ask_prompt(
            s.title,
            s.body,
            done.into_raw(),
            PromptDialogRequestKind::Confirm(ConfirmDialogSpec {
                confirm_label: s.confirm_label.unwrap_or_else(|| opencode_i18n::t!("ui.common.confirm").to_owned()),
                cancel_label: s.cancel_label.unwrap_or_else(|| opencode_i18n::t!("common.cancel").to_owned()),
                destructive: s.destructive == Some(true),
            }),
        )
    }

    fn alert_async(&self, _ctx: &mut HostCtx<'_>, s: spec::DialogAlertSpec, done: TypedCompleter<()>) -> JsResult<()> {
        self.ask_prompt(
            s.title,
            s.body,
            done.into_raw(),
            PromptDialogRequestKind::Alert(AlertDialogSpec {
                ok_label: s.ok_label.unwrap_or_else(|| opencode_i18n::t!("common.ok").to_owned()),
            }),
        )
    }

    fn prompt_async(&self, _ctx: &mut HostCtx<'_>, s: spec::DialogPromptSpec, done: TypedCompleter<Option<String>>) -> JsResult<()> {
        self.ask_prompt(
            s.title,
            s.body,
            done.into_raw(),
            PromptDialogRequestKind::Prompt {
                spec: PromptInputSpec {
                    placeholder: s.placeholder.unwrap_or_default(),
                    confirm_label: s.confirm_label.unwrap_or_else(|| opencode_i18n::t!("common.ok").to_owned()),
                    cancel_label: s.cancel_label.unwrap_or_else(|| opencode_i18n::t!("common.cancel").to_owned()),
                    secret: s.secret == Some(true),
                },
                initial: s.initial.unwrap_or_default(),
            },
        )
    }

    fn select_async(&self, _ctx: &mut HostCtx<'_>, s: spec::DialogSelectSpec, done: TypedCompleter<Option<String>>) -> JsResult<()> {
        let options = s
            .options
            .into_iter()
            .map(|o| SelectOption { value: o.value, label: o.label, description: o.description, group: o.group })
            .collect();
        self.ask_prompt(
            s.title,
            s.body,
            done.into_raw(),
            PromptDialogRequestKind::Select {
                spec: SelectDialogSpec { options, placeholder: s.placeholder },
                initial_value: s.value,
            },
        )
    }
}

struct MenuHost(Rc<str>);

impl svc_bindings::menu::Service for MenuHost {
    fn open_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        spec: spec::MenuOpenSpec,
        done: TypedCompleter<Option<String>>,
    ) -> JsResult<()> {
        super::ui::open_menu_spec(&self.0, spec, done.into_raw())
    }
}

struct LayoutHost(Rc<str>, Option<std::sync::Arc<str>>);

impl LayoutHost {
    fn ask(&self, req: Request) -> JsResult<()> {
        cx::ask(&self.0, req);
        Ok(())
    }
}

impl svc_bindings::layout::Service for LayoutHost {
    fn open_panel(&self, _ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()> {
        super::require_active_server(self.1.as_deref(), "Layout.OpenPanel")?;
        let o = options.unwrap_or_default();
        let server = o.session_id.as_ref().and_then(|_| {
            cx::with_app(|app| (crate::servers::runtime::active(app).clone(), app.server_jobs_token()))
        });
        self.ask(Request::OpenPanel {
            panel: panel_id,
            session: o.session_id,
            server,
            instance: o.instance,
            pane: o.pane,
            background: o.background == Some(true),
            mode: o.mode,
            instant: o.transition == Some(spec::Transition::None),
        })
    }

    fn toggle_panel(&self, _ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()> {
        let o = options.unwrap_or_default();
        self.ask(Request::TogglePanel {
            panel: panel_id,
            session: o.session_id,
            instance: o.instance,
            pane: o.pane,
            instant: o.transition == Some(spec::Transition::None),
        })
    }

    fn close_panel(&self, _ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()> {
        self.ask(Request::ClosePanel { panel: panel_id, instance: options.unwrap_or_default().instance })
    }

    fn hide_panel(&self, _ctx: &mut HostCtx<'_>, panel_id: String, options: Option<spec::OpenPanelOptions>) -> JsResult<()> {
        let o = options.unwrap_or_default();
        self.ask(Request::HidePanel {
            panel: panel_id,
            session: o.session_id,
            instance: o.instance,
            instant: o.transition == Some(spec::Transition::None),
        })
    }

    fn panel_state(&self, _ctx: &mut HostCtx<'_>, panel_id: String, session_id: Option<String>) -> JsResult<spec::PanelState> {
        cx::read(Dep::Panel(self.0.clone(), panel_id.clone()));
        with_app("Layout.PanelState", |app| {
            let session = session_id.as_deref().or(app.active_session_id()).unwrap_or_default();
            Ok(match super::ui::panel_state(app, &self.0, &panel_id, session) {
                1 => spec::PanelState::Listed,
                2 => spec::PanelState::Selected,
                3 => spec::PanelState::Visible,
                _ => spec::PanelState::Closed,
            })
        })
    }

    fn side_width(&self, _ctx: &mut HostCtx<'_>) -> JsResult<f64> {
        cx::read(Dep::SideWidth);
        with_app("Layout.SideWidth", |app| Ok(f64::from(crate::plugin_host::ui::panels::side_width_for_plugin(app))))
    }

    fn resize_side(&self, _ctx: &mut HostCtx<'_>, width: f64) -> JsResult<()> {
        if width.is_finite() {
            cx::ask(&self.0, Request::ResizeSide(width as f32));
        }
        Ok(())
    }

    fn set_panel_compact(&self, _ctx: &mut HostCtx<'_>, panel_id: String, compact: bool) -> JsResult<()> {
        self.ask(Request::SetPanelCompact { panel: panel_id, compact })
    }

    fn stored_panels(&self, _ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<String>>> {
        with_app("Layout.StoredPanels", |app| {
            if !super::origin_matches_app(self.1.as_deref(), app) {
                return Ok(Vec::new().into());
            }
            let sid = session_id.as_deref().or(app.active_session_id()).unwrap_or_default().to_owned();
            let root = app.panel_root(&sid);
            let list: Vec<String> = app
                .kernel
                .slots
                .get(&crate::panels::SIDE)
                .sessions
                .get(root)
                .map(|st| {
                    st.tab_state
                        .tabs
                        .all
                        .iter()
                        .filter(|k| app.side_tab_on_active_server(k))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            // Records the same dependency as before the read, moving `sid` instead of cloning it.
            cx::read(Dep::StoredPanels(sid));
            Ok(list.into())
        })
    }

    fn scroll_get(&self, _ctx: &mut HostCtx<'_>, key: String) -> JsResult<Option<f64>> {
        cx::read(Dep::LayoutScroll(self.0.clone(), key.clone()));
        with_app("Layout.ScrollGet", |app| {
            Ok(app
                .kernel
                .slots
                .untracked(&super::ui::LAYOUT_SCROLL)
                .offsets
                .get(self.0.as_ref())
                .and_then(|m| m.get(&key))
                .copied())
        })
    }

    fn scroll_set(&self, _ctx: &mut HostCtx<'_>, key: String, offset: f64) -> JsResult<()> {
        if offset.is_finite() && !key.is_empty() && key.len() <= super::ui::MAX_SCROLL_KEY_LEN {
            cx::ask(&self.0, Request::LayoutScroll { key, offset: offset.max(0.0) });
        }
        Ok(())
    }

    fn open_settings(&self, _ctx: &mut HostCtx<'_>, page_id: Option<String>) -> JsResult<()> {
        self.ask(Request::OpenSettings(page_id))
    }

    fn new_draft(&self, _ctx: &mut HostCtx<'_>, directory: String, prompt: Option<String>) -> JsResult<()> {
        let prompt = prompt.unwrap_or_default();
        if let Some(origin) = self.1.as_deref() {
            return self.ask(Request::OpenDraft { server: Some(super::session_peer::origin_server_key(origin).as_str().to_owned()), directory, prompt });
        }
        self.ask(Request::NewDraft { directory, prompt })
    }

    fn open_draft(&self, _ctx: &mut HostCtx<'_>, spec: spec::DraftSpec) -> JsResult<()> {
        let Some(target) = super::session_peer::scoped_server_key(self.1.as_deref(), spec.server_key.as_deref().filter(|s| !s.is_empty())) else {
            return Err(super::JsError::runtime("Remote plugin cannot target another server"));
        };
        self.ask(Request::OpenDraft { server: target.map(|k| k.as_str().to_owned()), directory: spec.directory, prompt: spec.prompt.unwrap_or_default() })
    }

    fn open_project(&self, _ctx: &mut HostCtx<'_>, server_key: String, title: Option<String>) -> JsResult<()> {
        let Some(target) = super::session_peer::scoped_server_key(self.1.as_deref(), Some(server_key.as_str()).filter(|s| !s.is_empty())) else {
            return Err(super::JsError::runtime("Remote plugin cannot target another server"));
        };
        self.ask(Request::OpenProject { server: target.map_or(server_key, |k| k.as_str().to_owned()), title: title.unwrap_or_default() })
    }

    fn narrow(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::Narrow);
        with_app("Layout.Narrow", |app| Ok(super::ui::narrow(app)))
    }

    fn panel_sidebar(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::PanelSidebarInfo>> {
        cx::read(Dep::Sidebar);
        with_app("Layout.PanelSidebar", |app| {
            let pane_w = crate::plugin_host::native::sidebar::current_panel_width(app);
            let tree = crate::plugin_host::native::sidebar::Tree::of_plugin(&self.0);
            let s = &app.workspace_panes.panel_sidebar;
            let width = s.width.unwrap_or(crate::plugin_host::native::sidebar::DEFAULT_W);
            let side = match s.side {
                crate::plugin_host::native::sidebar::Side::Start => spec::PanelSidebarSide::Start,
                crate::plugin_host::native::sidebar::Side::End => spec::PanelSidebarSide::End,
            };
            Ok(spec::PanelSidebarInfo { opened: s.is_opened(tree, pane_w), width: f64::from(width), side }.into())
        })
    }

    fn toggle_panel_sidebar(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        let tree = crate::plugin_host::native::sidebar::Tree::of_plugin(&self.0);
        with_app("Layout.TogglePanelSidebar", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut rune::Tx| {
                tx.instant();
                let pane_w = crate::plugin_host::native::sidebar::current_panel_width(s);
                s.workspace_panes.panel_sidebar.toggle_for(tree, pane_w);
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            }));
            Ok(())
        })
    }

    fn open_drawer_view(&self, ctx: &mut HostCtx<'_>, title: String, data: Option<Val>) -> JsResult<()> {
        let data = data.map_or(Data::Nil, |v| Data::from_val(ctx, v));
        self.ask(Request::DrawerView { title, data })
    }

    fn region_open(&self, _ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<bool> {
        cx::read(Dep::Browser);
        with_app("Layout.RegionOpen", |app| {
            let session = session_id.as_deref().or(app.active_session_id()).unwrap_or_default();
            let open = app
                .kernel
                .slots
                .get(&crate::panels::SIDE)
                .sessions
                .get(app.panel_root(session))
                .is_some_and(|st| st.visibility.open());
            Ok(open)
        })
    }

    fn region_focused(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        with_app("Layout.RegionFocused", |app| {
            Ok(app.kernel.slots.get(&crate::panels::SIDE).focus.is_focused()
                && !app.composer.focused
                && !app.popup.holds_focus())
        })
    }

    fn focus(&self, _ctx: &mut HostCtx<'_>, key: String) -> JsResult<()> {
        self.ask(Request::Focus(key))
    }
}

struct LinksHost(Rc<str>, Option<std::sync::Arc<str>>);

impl svc_bindings::links::Service for LinksHost {
    fn open(&self, ctx: &mut HostCtx<'_>, link: spec::Link) -> JsResult<bool> {
        super::require_active_server(self.1.as_deref(), "Links.Open")?;
        #[cfg(not(target_arch = "wasm32"))]
        let (tool_sid, in_flight) = super::super::commands::current_tool_scope(ctx);
        #[cfg(target_arch = "wasm32")]
        let (tool_sid, in_flight): (Option<Option<String>>, Vec<String>) = {
            let _ = ctx;
            (None, Vec::new())
        };
        let in_tool = tool_sid.is_some() || !in_flight.is_empty();
        cx::ask(&self.0, Request::OpenLink { href: link.href, tool_sid, in_tool });
        Ok(true)
    }

    fn exists(&self, _ctx: &mut HostCtx<'_>, link: spec::Link) -> JsResult<bool> {
        let origin = self.1.as_deref();
        if let Some(handled) = cx::with_app(|app| {
            super::origin_matches_app(origin, app)
                .then(|| super::super::commands::link_handler_exists(app, &link.href))
                .flatten()
        })
        .flatten()
        {
            return Ok(handled);
        }
        if !super::can_reveal_for_origin(origin) || browser_policy::is_raw_unc_href(&link.href) {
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
    }
}

/// Non-destructive host navigation, picker, and session UI commands permitted without arguments
/// from unprivileged (`User` / `Package`) plugins. IDs match registered `CommandEntry` and
/// built-in plugin command IDs exactly.
fn is_safe_public_command(id: &str) -> bool {
    matches!(
        id,
        "session.new"
            | "session.fork"
            | "session.jumpToMessage"
            | "message.previous"
            | "message.next"
            | "model"
            | "variant"
            | "agent"
            | "agent-back"
            | "focus"
            | "commands"
            | "sessions"
            | "quick.open"
            | "file.open"
            | "settings"
            | "settings.openWindow"
            | "home"
            | "back"
            | "forward"
            | "sidebar"
            | "side"
            | "find"
            | "next-tab"
            | "previous-tab"
            | "next-unread"
            | "previous-unread"
            | "reopen-tab"
            | "zoom-in"
            | "zoom-out"
            | "zoom-reset"
            | "automations.open"
            | "select-project"
            | "session.location.select"
            | "session.branch.choose"
            | "review.open"
            | "terminal.toggle"
            | "file.browse"
            | "details.toggle"
            | "media.open"
    )
}

/// Session-mutating host commands permitted without arguments from unprivileged
/// (`User` / `Package`) plugins only when `Capability::ServerWrite` is granted.
fn is_mutating_public_command(id: &str) -> bool {
    matches!(id, "session.undo" | "session.redo" | "session.compact" | "prompt.stop")
}

struct CommandsHost(Rc<crate::plugin_host::plugin::Half>);

impl svc_bindings::commands::Service for CommandsHost {
    fn run(&self, _ctx: &mut HostCtx<'_>, id: String, input: Option<String>) -> JsResult<bool> {
        if !opencode_plugin_runtime::capabilities::is_privileged_tier(self.0.tier) {
            super::require_active_server(self.0.server.as_deref(), "Commands.Run")?;
            let reserved = id.starts_with("server:") || id == "automations.open" || id == "session.export";
            let declares_own = !reserved && self.0.contribs.borrow().commands.iter().any(|c| c.key == id);
            let shadowed = declares_own && cx::with_app(|app| {
                app.kernel.commands.get(&id).is_some()
                    || app.plugins.listed().any(|(_, p)| {
                        opencode_plugin_runtime::capabilities::is_privileged_tier(p.tier)
                            && p.half.contribs.borrow().commands.iter().any(|c| c.key == id)
                    })
            })
            .unwrap_or(true);
            if declares_own && !shadowed {
                cx::ask(&self.0.id, Request::RunCommand { id, input });
                return Ok(true);
            }
            if input.is_some() {
                return Err(super::JsError::runtime(format!(
                    "Commands.Run: plugin {:?} may not pass input to cross-plugin or host command {id:?}",
                    self.0.id
                )));
            }
            if is_mutating_public_command(&id) {
                self.0.require(spec::Capability::ServerWrite, "Commands.Run")?;
            } else if !is_safe_public_command(&id) {
                return Err(super::JsError::runtime(format!(
                    "Commands.Run: plugin {:?} may only run its own commands, allowlisted non-destructive UI commands, or (with `server-write`) session-mutating commands without input (denied {id:?})",
                    self.0.id
                )));
            }
        }
        let known = with_app("Commands.Run", |app| {
            let builtin = app.kernel.commands.iter_with_chords().any(|(c, _)| c.id == id);
            let plugin = !builtin
                && app.plugins.listed().any(|(_, p)| {
                    p.half.contribs.borrow().commands.iter().any(|c| c.key == id)
                });
            Ok(builtin || plugin)
        })?;
        if known {
            cx::ask(&self.0.id, Request::RunCommand { id, input });
        }
        Ok(known)
    }

    fn keybind(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<Option<String>> {
        with_app("Commands.Keybind", |app| {
            let strokes = crate::keymap::active_command_strokes(app, &id);
            Ok((!strokes.is_empty()).then(|| crate::keymap::sequence::label(&strokes)))
        })
    }
}

pub(super) fn register_popover(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, plugin: Rc<str>) -> JsResult<()> {
    svc_bindings::popover::register(ctx, obj, half, Rc::new(PopoverHost(plugin)))
}

pub(super) fn register_dialog(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, plugin: Rc<str>) -> JsResult<()> {
    svc_bindings::dialog::register(ctx, obj, half, Rc::new(DialogHost(plugin)))
}

pub(super) fn register_menu(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, plugin: Rc<str>) -> JsResult<()> {
    svc_bindings::menu::register(ctx, obj, half, Rc::new(MenuHost(plugin)))
}

pub(super) fn register_layout(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, plugin: Rc<str>, server: Option<std::sync::Arc<str>>) -> JsResult<()> {
    svc_bindings::layout::register(ctx, obj, half, Rc::new(LayoutHost(plugin, server)))?;
    // Handwritten opt-out (`rust: false`): `PanelSidebar.move` (`packages/plugin/src/gui/solid.ts`)
    // leniently delegates any string to `Side::parse`.
    method(ctx, obj, svc_bindings::layout::KEY_MOVE_PANEL_SIDEBAR.as_str(), |ctx, args| {
        let side = arg_str(ctx, args, 0)?;
        with_app("Layout.MovePanelSidebar", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut rune::Tx| {
                tx.instant();
                s.workspace_panes.panel_sidebar.move_to(crate::plugin_host::native::sidebar::Side::parse(&side));
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            }));
            Ok(Val::UNDEFINED)
        })
    });
    Ok(())
}

pub(super) fn register_links(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, plugin: Rc<str>, server: Option<std::sync::Arc<str>>) -> JsResult<()> {
    svc_bindings::links::register(ctx, obj, half, Rc::new(LinksHost(plugin, server)))
}

pub(super) fn register_commands(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    half: spec::Half,
    owner: Rc<crate::plugin_host::plugin::Half>,
) -> JsResult<()> {
    svc_bindings::commands::register(ctx, obj, half, Rc::new(CommandsHost(owner)))
}

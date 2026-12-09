//! Typed contract service hosts for `Popover`, `Links`, and `Commands` (split from `ui.rs`).

use std::rc::Rc;

use opencode_plugin_runtime::bindings::services as svc_bindings;
use opencode_plugin_spec as spec;

use super::{Data, HostCtx, JsResult, Val, with_app};
use crate::plugin_host::cx::{self, Dep, Request};

struct PopoverHost(Rc<str>);

impl PopoverHost {
    fn open_or_toggle(&self, s: spec::PopoverOpenSpec, toggle: bool) {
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
            anchor: s.anchor_key,
            trigger: s.trigger_key,
            side,
            align,
            gap: s.gap.unwrap_or(4.0) as f32,
            data,
            toggle,
        });
    }
}

impl svc_bindings::popover::Service for PopoverHost {
    fn open(&self, _ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()> {
        self.open_or_toggle(spec, false);
        Ok(())
    }

    fn toggle(&self, _ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()> {
        self.open_or_toggle(spec, true);
        Ok(())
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

struct LinksHost(Rc<str>);

impl svc_bindings::links::Service for LinksHost {
    fn open(&self, ctx: &mut HostCtx<'_>, link: spec::Link) -> JsResult<bool> {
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
    }
}

struct CommandsHost(Rc<str>);

impl svc_bindings::commands::Service for CommandsHost {
    fn run(&self, _ctx: &mut HostCtx<'_>, id: String, input: Option<String>) -> JsResult<bool> {
        let known = with_app("Commands.Run", |app| {
            let builtin = app.kernel.commands.iter_with_chords().any(|(c, _)| c.id == id);
            let plugin = !builtin
                && app.plugins.listed().any(|(_, p)| {
                    p.half.contribs.borrow().commands.iter().any(|c| c.key == id)
                });
            Ok(builtin || plugin)
        })?;
        if known {
            cx::ask(&self.0, Request::RunCommand { id, input });
        }
        Ok(known)
    }

    fn keybind(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<Option<String>> {
        with_app("Commands.Keybind", |app| {
            // A chord Settings bound it reads stroke by stroke ("Ctrl+K Ctrl+C", opencode#64395).
            if let Some(strokes) = crate::keymap::sequence::first(&id) {
                return Ok(Some(crate::keymap::sequence::label(&strokes)));
            }
            let chord = crate::keymap::overrides::command(&id)
                .and_then(|k| k.chords().first().copied())
                .or_else(|| {
                    app.kernel.commands.iter_with_chords().find(|(c, _)| c.id == id).and_then(
                        |(c, chord)| {
                            if c.bind_id.and_then(crate::keymap::Bind::by_id).is_some() {
                                None
                            } else {
                                chord
                            }
                        },
                    )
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
        })
    }
}

pub(super) fn register_popover(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    half: spec::Half,
    plugin: Rc<str>,
) -> JsResult<()> {
    svc_bindings::popover::register(ctx, obj, half, Rc::new(PopoverHost(plugin)))
}

pub(super) fn register_links(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    half: spec::Half,
    plugin: Rc<str>,
) -> JsResult<()> {
    svc_bindings::links::register(ctx, obj, half, Rc::new(LinksHost(plugin)))
}

pub(super) fn register_commands(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    half: spec::Half,
    plugin: Rc<str>,
) -> JsResult<()> {
    svc_bindings::commands::register(ctx, obj, half, Rc::new(CommandsHost(plugin)))
}

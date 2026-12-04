//! Contract contribution types, spec decoder, withdrawal helpers, and `@opencode/plugin` VM
//! module bootstrap shared across Rune plugin hosts.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::BTreeMap;

use opencode_plugin_spec::{self as spec, ContributionKind, Record};
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Data, Host, JsError, JsFn, JsObj, JsResult};
use serde::de::DeserializeOwned;

thread_local! {
    /// Set by wrapped `Slot` render functions when a JS callback returns `null` or `undefined`.
    static LAST_SLOT_RETURNED_NIL: Cell<bool> = const { Cell::new(false) };
}

/// Clears and returns whether the last `Slot` render call returned `null` / `undefined`.
pub fn take_last_slot_returned_nil() -> bool {
    LAST_SLOT_RETURNED_NIL.replace(false)
}

/// Which half of a plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Window,
    App,
}

/// What a half holds of a process-wide service, let go when the half goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// A `Power.KeepAwake` lock.
    Power(u64),
    /// An `Askpass.Listen` endpoint.
    Askpass(u64),
}

/// One contribution: its decoded spec, the functions it handed over, and its interned key.
pub struct Contrib<S> {
    pub spec: S,
    pub fns: BTreeMap<&'static str, JsFn>,
    /// `<plugin>.<id>`, interned: how the app's lists name it.
    pub key: &'static str,
}

impl<S> Contrib<S> {
    pub fn f(&self, name: &str) -> Option<&JsFn> {
        self.fns.get(name)
    }
}

/// What a setup contributed, by kind.
#[derive(Default)]
pub struct Contribs {
    pub commands: Vec<Contrib<spec::CommandSpec>>,
    pub panels: Vec<Contrib<spec::PanelSpec>>,
    pub settings: Vec<Contrib<spec::SettingSpec>>,
    pub settings_pages: Vec<Contrib<spec::SettingsPageSpec>>,
    pub menu_items: Vec<Contrib<spec::MenuItemSpec>>,
    pub menubar_items: Vec<Contrib<spec::MenubarItemSpec>>,
    pub link_handlers: Vec<Contrib<spec::LinkHandlerSpec>>,
    pub titlebar_items: Vec<Contrib<spec::TitlebarItemSpec>>,
    pub composer_pills: Vec<Contrib<spec::ComposerPillSpec>>,
    pub code_blocks: Vec<Contrib<spec::CodeBlockSpec>>,
    pub code_block_actions: Vec<Contrib<spec::CodeBlockActionSpec>>,
    pub slots: Vec<Contrib<spec::SlotSpec>>,
    pub themes: Vec<Contrib<spec::ThemeSpec>>,
    pub file_viewers: Vec<Contrib<spec::FileViewerSpec>>,
    pub server_sources: Vec<Contrib<spec::ServerSourceSpec>>,
    pub dialogs: Vec<Contrib<spec::DialogSpec>>,
    pub popovers: Vec<Contrib<spec::PopoverSpec>>,
    pub mcp_tools: Vec<Contrib<spec::McpToolSpec>>,
    pub windows: Vec<Contrib<spec::WindowSpec>>,
}

/// Which half may add contribution `kind` (the contract's `halves`).
pub fn allowed(kind: ContributionKind, half: Kind) -> bool {
    use ContributionKind as K;
    match kind {
        K::MenubarItem => half == Kind::App,
        K::ServerSource | K::McpTool => true,
        _ => half == Kind::Window,
    }
}

impl Contribs {
    /// Decodes `obj` as contribution `kind` (calling `warn` on unknown keys), keeps its callbacks,
    /// and replaces any earlier contribution with the same `key`.
    pub fn add(
        &mut self,
        ctx: &mut HostCtx<'_>,
        kind: ContributionKind,
        obj: Val,
        key: &'static str,
        warn: &dyn Fn(&str),
    ) -> JsResult<()> {
        use ContributionKind as K;
        match kind {
            K::Command => push(ctx, &mut self.commands, obj, key, warn),
            K::Panel => push(ctx, &mut self.panels, obj, key, warn),
            K::Setting => push(ctx, &mut self.settings, obj, key, warn),
            K::SettingsPage => push(ctx, &mut self.settings_pages, obj, key, warn),
            K::MenuItem => push(ctx, &mut self.menu_items, obj, key, warn),
            K::MenubarItem => push(ctx, &mut self.menubar_items, obj, key, warn),
            K::LinkHandler => push(ctx, &mut self.link_handlers, obj, key, warn),
            K::TitlebarItem => push(ctx, &mut self.titlebar_items, obj, key, warn),
            K::ComposerPill => push(ctx, &mut self.composer_pills, obj, key, warn),
            K::CodeBlock => push(ctx, &mut self.code_blocks, obj, key, warn),
            K::CodeBlockAction => push(ctx, &mut self.code_block_actions, obj, key, warn),
            K::Slot => {
                push(ctx, &mut self.slots, obj, key, warn)?;
                // Upstream `rune-psychoscript` turns nullish render returns into an opaque
                // `rune::el()` inside `take_root`, so we observe `out.is_nullish()` here to let
                // `surfaces.rs` collapse empty slots without wrapping them in host chrome.
                if let Some(slot) = self.slots.iter_mut().find(|c| c.key == key)
                    && let Some(orig) = slot.fns.remove("render")
                {
                    let wrapped_val = ctx.new_local_fn("slot.render", move |ctx, args| {
                        let f = orig.val(ctx);
                        let out = if args.len() <= 4 {
                            let mut stack = [Val::UNDEFINED; 4];
                            for (i, dst) in stack.iter_mut().enumerate().take(args.len()) {
                                *dst = args.get(i);
                            }
                            ctx.call_fn_val(f, Val::UNDEFINED, &stack[..args.len()])?
                        } else {
                            let call_args: Vec<Val> = (0..args.len()).map(|i| args.get(i)).collect();
                            ctx.call_fn_val(f, Val::UNDEFINED, &call_args)?
                        };
                        LAST_SLOT_RETURNED_NIL.set(out.is_nullish());
                        Ok(out)
                    });
                    if let Some(wrapped) = JsFn::pin(ctx, wrapped_val) {
                        slot.fns.insert("render", wrapped);
                    }
                }
                Ok(())
            }
            K::Theme => push(ctx, &mut self.themes, obj, key, warn),
            K::FileViewer => push(ctx, &mut self.file_viewers, obj, key, warn),
            K::ServerSource => push(ctx, &mut self.server_sources, obj, key, warn),
            K::Dialog => push(ctx, &mut self.dialogs, obj, key, warn),
            K::Popover => push(ctx, &mut self.popovers, obj, key, warn),
            K::McpTool => push(ctx, &mut self.mcp_tools, obj, key, warn),
            K::Window => push(ctx, &mut self.windows, obj, key, warn),
        }
    }

    /// Takes contribution `kind`/`id` out (`Contribution.Withdraw`). True when it was there.
    pub fn withdraw(&mut self, kind: ContributionKind, id: &str) -> bool {
        use ContributionKind as K;
        fn drop_id<S>(list: &mut Vec<Contrib<S>>, id: &str, of: impl Fn(&S) -> &str) -> bool {
            let before = list.len();
            list.retain(|c| of(&c.spec) != id);
            list.len() != before
        }
        match kind {
            K::Command => drop_id(&mut self.commands, id, |s| &s.id),
            K::Panel => drop_id(&mut self.panels, id, |s| &s.id),
            K::Setting => drop_id(&mut self.settings, id, |s| &s.id),
            K::SettingsPage => drop_id(&mut self.settings_pages, id, |s| &s.id),
            K::MenuItem => drop_id(&mut self.menu_items, id, |s| &s.id),
            K::MenubarItem => drop_id(&mut self.menubar_items, id, |s| &s.id),
            K::LinkHandler => drop_id(&mut self.link_handlers, id, |s| &s.id),
            K::TitlebarItem => drop_id(&mut self.titlebar_items, id, |s| &s.id),
            K::ComposerPill => drop_id(&mut self.composer_pills, id, |s| &s.id),
            K::CodeBlock => drop_id(&mut self.code_blocks, id, |s| &s.id),
            K::CodeBlockAction => drop_id(&mut self.code_block_actions, id, |s| &s.id),
            K::Slot => drop_id(&mut self.slots, id, |s| &s.id),
            K::Theme => drop_id(&mut self.themes, id, |s| &s.id),
            K::FileViewer => drop_id(&mut self.file_viewers, id, |s| &s.id),
            K::ServerSource => drop_id(&mut self.server_sources, id, |s| &s.id),
            K::Dialog => drop_id(&mut self.dialogs, id, |s| &s.id),
            K::Popover => drop_id(&mut self.popovers, id, |s| &s.id),
            K::McpTool => drop_id(&mut self.mcp_tools, id, |s| &s.name),
            K::Window => drop_id(&mut self.windows, id, |s| &s.id),
        }
    }
}

/// Decodes `obj` as `S` (calling `warn` per unknown key), keeps its functions, and replaces any
/// earlier contribution with the same key.
fn push<S: DeserializeOwned + Record>(
    ctx: &mut HostCtx<'_>,
    list: &mut Vec<Contrib<S>>,
    obj: Val,
    key: &'static str,
    warn: &dyn Fn(&str),
) -> JsResult<()> {
    let data = Data::from_val(ctx, obj);
    if let Data::Map(fields) = &data {
        for name in fields.keys().filter(|k| !S::knows(k)) {
            warn(&format!("{}: unknown key {name:?}", S::NAME));
        }
    }
    let spec: S = data
        .decode()
        .map_err(|e| JsError::runtime(format!("{}: {e}", S::NAME)))?;
    let mut fns = BTreeMap::new();
    // A key that takes a value or a function (`enabled`) keeps only a function here; its value
    // decoded into the spec.
    for &name in S::CALLBACKS {
        let k = ctx.key(name);
        if let Some(v) = ctx.obj_get(obj, k)
            && let Some(f) = JsFn::pin(ctx, v)
        {
            fns.insert(name, f);
        }
    }
    list.retain(|c| c.key != key);
    list.push(Contrib { spec, fns, key });
    Ok(())
}

const PLUGIN_MODULE: &str = r#"
return (function(hot, contract) {
  function define(half) {
    return function(setup) {
      if (typeof setup !== "function") {
        throw new TypeError("plugin.define" + (half === "window" ? "Window" : "App") + " needs a setup function");
      }
      return {
        __half: half,
        __setup: setup,
        saveHotState() {
          if (typeof hot.save === "function") {
            return hot.save();
          }
          return null;
        },
        loadHotState(state) {
          if (typeof hot.load === "function" && state != null) {
            hot.load(state);
          }
        },
      };
    };
  }
  return {
    contract: contract,
    defineWindow: define("window"),
    defineApp: define("app"),
  };
});
"#;

/// Registers `@opencode/plugin` and `@opencode/ui` in `host`'s VM,
/// returning the pinned hot-state object shared with `ctx.BindHotState`.
pub fn register_modules(host: &mut Host<'_>) -> JsResult<JsObj> {
    let (hot_obj, plugin_val) = {
        let ctx = host.ctx();
        let hot_val = ctx.new_object(2);
        let hot_obj = JsObj::pin(ctx, hot_val)
            .ok_or_else(|| JsError::runtime("register_modules: failed to pin hot-state object"))?;
        let contract_val = ctx.new_str(spec::CONTRACT);
        let plugin_val =
            crate::chunk::eval_call(ctx, "=@opencode/plugin", PLUGIN_MODULE, &[hot_val, contract_val])?;
        (hot_obj, plugin_val)
    };
    host.register_module("@opencode/plugin", plugin_val);
    if let Some(ui) = host.get_module("@rune/ui") {
        host.register_module("@opencode/ui", ui);
    }
    Ok(hot_obj)
}

/// Checks that `module` returned from a plugin entrypoint matches `kind` (`defineWindow` / `defineApp`).
pub fn verify_module_half(ctx: &mut HostCtx<'_>, module: Val, kind: Kind) -> JsResult<()> {
    let want = if kind == Kind::Window { "window" } else { "app" };
    let key = ctx.key("__half");
    let half = ctx.obj_get(module, key).and_then(|v| ctx.as_str(v));
    if half.as_deref() != Some(want) {
        let define = if kind == Kind::Window { "defineWindow" } else { "defineApp" };
        return Err(JsError::runtime(format!(
            "the module must return plugin.{define}(function(ctx) {{ ... }})"
        )));
    }
    Ok(())
}

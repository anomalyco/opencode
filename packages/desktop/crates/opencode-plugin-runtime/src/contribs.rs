//! Contract contribution types, spec decoder, withdrawal helpers, and `@opencode/plugin` VM
//! module bootstrap shared across Rune plugin hosts.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;

use opencode_plugin_spec::{self as spec, ContributionKind, Record};
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Data, Host, JsError, JsFn, JsObj, JsResult};
use serde::Serialize;
use serde::de::DeserializeOwned;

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

/// One contribution: its decoded spec, the functions it handed over, its interned key, and a
/// precomputed fingerprint of the encoded spec.
pub struct Contrib<S> {
    pub spec: S,
    pub fns: BTreeMap<&'static str, JsFn>,
    /// `<plugin>.<id>`, interned: how the app's lists name it.
    pub key: &'static str,
    /// Precomputed SipHash fingerprint of `spec`'s JSON encoding for the three synced kinds
    /// (`CodeBlockActionSpec`, `ThemeSpec`, `McpToolSpec`), or `0` for all other kinds so
    /// change detection hashes them in O(1) without pulling `Serialize` for unused specs.
    pub fp: u64,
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
    pub mention_providers: Vec<Contrib<spec::MentionProviderSpec>>,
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
            K::Slot => push(ctx, &mut self.slots, obj, key, warn),
            K::Theme => push(ctx, &mut self.themes, obj, key, warn),
            K::FileViewer => push(ctx, &mut self.file_viewers, obj, key, warn),
            K::ServerSource => push(ctx, &mut self.server_sources, obj, key, warn),
            K::Dialog => push(ctx, &mut self.dialogs, obj, key, warn),
            K::Popover => push(ctx, &mut self.popovers, obj, key, warn),
            K::McpTool => push(ctx, &mut self.mcp_tools, obj, key, warn),
            K::Window => push(ctx, &mut self.windows, obj, key, warn),
            K::MentionProvider => push(ctx, &mut self.mention_providers, obj, key, warn),
        }
    }

    /// Takes contribution `kind`/`id` out (`Contribution.Withdraw`). True when it was there.
    pub fn withdraw(&mut self, kind: ContributionKind, id: &str) -> bool {
        use ContributionKind as K;
        #[inline(never)]
        fn drop_id<S>(list: &mut Vec<Contrib<S>>, id: &str, of: impl Fn(&S) -> &str) -> bool {
            let before = list.len();
            list.retain(|c| str_ne(of(&c.spec), id));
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
            K::MentionProvider => drop_id(&mut self.mention_providers, id, |s| &s.id),
        }
    }
}

#[inline(never)]
fn str_ne(a: &str, b: &str) -> bool {
    a != b
}

/// Decodes a contribution spec via `&serde_json::Value` so `contribs::push` and
/// `dormant::contribs_of` share one non-inlined `Deserialize` monomorphization per spec type.
#[inline(never)]
pub(crate) fn decode_spec<S: DeserializeOwned>(
    value: &serde_json::Value,
) -> Result<S, serde_json::Error> {
    S::deserialize(value)
}

/// Streaming `std::io::Write` sink over [`DefaultHasher`] so `opencode_kit::json::to_writer_dyn`
/// fingerprints `#[non_exhaustive]` contract specs with zero intermediate buffer allocation while
/// staying automatically complete as `contract.json` adds fields.
struct HashWriter<'a>(&'a mut DefaultHasher);

impl Write for HashWriter<'_> {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Hasher::write(self.0, buf);
        Ok(buf.len())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Computes a deterministic SipHash fingerprint of `spec`'s JSON encoding so
/// `contribs::push` and `dormant::contribs_of` share one non-inlined `Serialize` monomorphization
/// per synced spec type and produce identical fingerprints for equal decoded specs.
#[inline(never)]
fn spec_fp<S: Serialize>(spec: &S) -> u64 {
    let mut h = DefaultHasher::new();
    let ok = opencode_kit::json::to_writer_dyn(&mut HashWriter(&mut h), spec).is_ok();
    ok.hash(&mut h);
    0xffu8.hash(&mut h);
    h.finish()
}

/// Compile-time fingerprint hook for contribution specs.
///
/// Only the three kinds inspected by `contrib::sync` (`CodeBlockActionSpec`, `ThemeSpec`,
/// `McpToolSpec`) serialize and hash their decoded spec; the remaining 17 return `0` without a
/// `Serialize` bound so `app_bg.wasm` does not pull unused serializers.
pub(crate) trait ContribSpecFp {
    fn fingerprint(&self) -> u64 {
        0
    }
}

macro_rules! impl_fp {
    ($($t:ty),* $(,)?) => {
        $(
            impl ContribSpecFp for $t {
                fn fingerprint(&self) -> u64 {
                    spec_fp(self)
                }
            }
        )*
    };
}

macro_rules! no_fp {
    ($($t:ty),* $(,)?) => {
        $(impl ContribSpecFp for $t {})*
    };
}

impl_fp!(spec::CodeBlockActionSpec, spec::ThemeSpec, spec::McpToolSpec);
no_fp!(
    spec::CommandSpec,
    spec::PanelSpec,
    spec::SettingSpec,
    spec::SettingsPageSpec,
    spec::MenuItemSpec,
    spec::MenubarItemSpec,
    spec::LinkHandlerSpec,
    spec::TitlebarItemSpec,
    spec::ComposerPillSpec,
    spec::CodeBlockSpec,
    spec::SlotSpec,
    spec::FileViewerSpec,
    spec::ServerSourceSpec,
    spec::DialogSpec,
    spec::PopoverSpec,
    spec::WindowSpec,
    spec::MentionProviderSpec,
);

#[cold]
#[inline(never)]
fn warn_unknown_key(type_name: &str, name: &str, warn: &dyn Fn(&str)) {
    warn(&format!("{type_name}: unknown key {name:?}"));
}

#[inline(never)]
fn prepare_spec_json(
    ctx: &HostCtx<'_>,
    obj: Val,
    type_name: &'static str,
    knows: fn(&str) -> bool,
    warn: &dyn Fn(&str),
) -> serde_json::Value {
    let data = Data::from_val(ctx, obj);
    if let Data::Map(fields) = &data {
        for name in fields.keys().filter(|k| !knows(k)) {
            warn_unknown_key(type_name, name, warn);
        }
    }
    data.to_json()
}

#[inline(never)]
fn pin_callbacks(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    callbacks: &[&'static str],
) -> BTreeMap<&'static str, JsFn> {
    let mut fns = BTreeMap::new();
    // A key that takes a value or a function (`enabled`) keeps only a function here; its value
    // decoded into the spec.
    for &name in callbacks {
        let k = ctx.key(name);
        if let Some(v) = ctx.obj_get(obj, k)
            && let Some(f) = JsFn::pin(ctx, v)
        {
            fns.insert(name, f);
        }
    }
    fns
}

/// Decodes `obj` as `S` (calling `warn` per unknown key), caches its synced spec fingerprint,
/// keeps its functions, and replaces any earlier contribution with the same key.
#[inline(never)]
fn push<S: DeserializeOwned + ContribSpecFp + Record>(
    ctx: &mut HostCtx<'_>,
    list: &mut Vec<Contrib<S>>,
    obj: Val,
    key: &'static str,
    warn: &dyn Fn(&str),
) -> JsResult<()> {
    let decoded = {
        let json = prepare_spec_json(ctx, obj, S::NAME, S::knows, warn);
        decode_spec::<S>(&json)
    };
    let spec = decoded.map_err(|e| crate::js::decode_err(S::NAME, e))?;
    let fp = spec.fingerprint();
    let fns = pin_callbacks(ctx, obj, S::CALLBACKS);
    list.retain(|c| str_ne(c.key, key));
    list.push(Contrib { spec, fns, key, fp });
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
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
        #[cfg(not(target_arch = "wasm32"))]
        let plugin_val = crate::chunk::eval_call(
            ctx,
            "=@opencode/plugin",
            PLUGIN_MODULE,
            &[hot_val, contract_val],
        )?;
        #[cfg(target_arch = "wasm32")]
        let plugin_val =
            crate::chunk::eval_call_precompiled(ctx, "=@opencode/plugin", &[hot_val, contract_val])?;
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

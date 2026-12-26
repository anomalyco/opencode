//! The `ctx` a plugin half's setup receives: `GetService`, lazy `services`, `CreateSignal`,
//! `CreateEditor`, `BindHotState`, the `Add*` contribution methods of its half, and its
//! `Disposing` signal. Spec decoding and contribution storage delegate to
//! `opencode_plugin_runtime::contribs`.

use std::rc::Rc;
use std::sync::OnceLock;

use opencode_plugin_runtime::contribs::allowed;
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsObj, JsResult, Val, arg_fn, arg_i64, arg_opt_bool, arg_opt_str,
    arg_str, arg_val, call_fn_val, json_to_val, method,
};
use opencode_plugin_spec::{
    self as spec, Capability, ContributionKind, Half as SpecHalf, ServiceName, SlotName,
};
use opencode_ui::virtual_key::with_stack_key_parts;

use crate::plugin_host::icons::intern;
use crate::plugin_host::plugin::{Contribs, Kind};
use crate::plugin_host::services;
use crate::plugin_host::vm::Vmx;

const CREATE_SIGNAL_WRAP: &str = r#"
return (function(make, redraw) {
  return function() {
    const s = make();
    s.Connect(redraw);
    return s;
  };
});
"#;

/// Installs a lazy `ctx.services` getter whose per-service properties call `GetService(name)`
/// on first access and self-replace with the cached service object, so destructuring
/// (`const { Server, Layout, I18n } = ctx.services`) never eagerly boots unused services.
const LAZY_SERVICES_JS: &str = r#"
return (function(ctx, namesCsv, getService) {
  Object.defineProperty(ctx, "services", {
    enumerable: false,
    configurable: true,
    get() {
      const names = namesCsv.split(",");
      const out = Object.create(null);
      for (let i = 0; i < names.length; i++) {
        const key = names[i];
        if (!key) continue;
        Object.defineProperty(out, key, {
          enumerable: false,
          configurable: true,
          get() {
            const svc = getService(key);
            Object.defineProperty(out, key, {
              value: svc,
              enumerable: false,
              writable: false,
              configurable: true,
            });
            return svc;
          },
        });
      }
      Object.defineProperty(ctx, "services", {
        value: out,
        enumerable: false,
        writable: false,
        configurable: true,
      });
      return out;
    },
  });
});
"#;

/// Deep-freezes `opts` and installs it as read-only `ctx.options` (`contract 1.20`).
const FREEZE_OPTIONS_JS: &str = r#"
return (function(ctx, obj) {
  function freeze(v) {
    if (v && typeof v === "object" && !Object.isFrozen(v)) {
      Object.freeze(v);
      const vals = Array.isArray(v) ? v : Object.values(v);
      for (let i = 0; i < vals.length; i++) freeze(vals[i]);
    }
    return v;
  }
  Object.defineProperty(ctx, "options", {
    value: freeze(obj),
    enumerable: true,
    writable: false,
    configurable: false,
  });
});
"#;

/// Installs all allowed `ctx.Add*` contribution methods backed by a single host dispatcher closure
/// so window VMs do not eagerly allocate 18 separate Rust `local_fn` host closures at boot.
const ADD_METHODS_JS: &str = r#"
return (function(ctx, namesCsv, addContrib) {
  const names = namesCsv.split(",");
  for (let i = 0; i < names.length; i++) {
    const idx = i;
    const key = names[idx];
    if (!key) continue;
    ctx[key] = function(spec) {
      return addContrib(idx, spec);
    };
  }
});
"#;

fn allowed_kinds(kind: Kind) -> &'static [ContributionKind] {
    static WINDOW: OnceLock<Vec<ContributionKind>> = OnceLock::new();
    static APP: OnceLock<Vec<ContributionKind>> = OnceLock::new();
    let slot = match kind {
        Kind::Window => &WINDOW,
        Kind::App => &APP,
    };
    slot.get_or_init(|| {
        ContributionKind::ALL
            .iter()
            .copied()
            .filter(|k| allowed(*k, kind))
            .collect()
    })
}

fn contrib_methods_csv(kind: Kind) -> &'static str {
    static WINDOW: OnceLock<String> = OnceLock::new();
    static APP: OnceLock<String> = OnceLock::new();
    let slot = match kind {
        Kind::Window => &WINDOW,
        Kind::App => &APP,
    };
    slot.get_or_init(|| {
        allowed_kinds(kind)
            .iter()
            .map(|k| k.method())
            .collect::<Vec<_>>()
            .join(",")
    })
}

fn service_names_csv(kind: Kind) -> &'static str {
    static WINDOW: OnceLock<String> = OnceLock::new();
    static APP: OnceLock<String> = OnceLock::new();
    let (slot, target) = match kind {
        Kind::Window => (&WINDOW, SpecHalf::Window),
        Kind::App => (&APP, SpecHalf::App),
    };
    slot.get_or_init(|| {
        ServiceName::ALL
            .iter()
            .copied()
            .filter(|s| s.halves().contains(&target))
            .filter(|s| cfg!(feature = "office") || *s != ServiceName::Office)
            .filter(|s| {
                !cfg!(target_arch = "wasm32")
                    || !matches!(
                        s,
                        ServiceName::Askpass
                            | ServiceName::Browser
                            | ServiceName::Embeds
                            | ServiceName::Office
                            | ServiceName::Power
                            | ServiceName::Process
                            | ServiceName::Qr
                            | ServiceName::Updater
                            | ServiceName::Windows
                    )
            })
            .map(ServiceName::as_str)
            .collect::<Vec<_>>()
            .join(",")
    })
}

/// Builds the `ctx` JS object for VM `vmx`.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, hot: &JsObj) -> JsResult<Val> {
    let half = &vmx.half;
    let obj = ctx.new_object(if half.kind == Kind::Window { 28 } else { 12 });

    let k_id = ctx.key("id");
    let v_id = ctx.new_str(&half.id);
    ctx.obj_set(obj, k_id, v_id);

    let k_half = ctx.key("half");
    let v_half = ctx.new_str(if half.kind == Kind::Window { "window" } else { "app" });
    ctx.obj_set(obj, k_half, v_half);

    let k_contract = ctx.key("contract");
    let v_contract = ctx.new_str(spec::CONTRACT);
    ctx.obj_set(obj, k_contract, v_contract);

    let opts_val = json_to_val(ctx, &half.resolved_options());
    opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=ctx.options",
        FREEZE_OPTIONS_JS,
        &[obj, opts_val],
    )?;

    let v = vmx.clone();
    let get_service = ctx.new_local_fn("GetService", move |ctx, args| {
        let name = arg_str(ctx, args, 0).map_err(|e| e.to_val(ctx))?;
        services::get(ctx, &v, &name).map_err(|e| e.to_val(ctx))
    });
    let k_get_service = ctx.key("GetService");
    ctx.obj_set(obj, k_get_service, get_service);

    let names_csv = ctx.new_str(service_names_csv(half.kind));
    opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=ctx.services",
        LAZY_SERVICES_JS,
        &[obj, names_csv, get_service],
    )?;

    // A plugin's own signal is how it says what it draws changed: each fire advances its half
    // epoch so surfaces and `panel_tabs_stamp` redraw without bumping global `plugin_host::EPOCH`
    // (including legacy `Kind::Window` halves invoked via `Script::eval_fn`, which does not
    // advance `Script::version`).
    let signal = vmx.script_signal.clone();
    if half.owns_redraw || half.kind == Kind::Window {
        let owner = Rc::downgrade(half);
        let redraw = ctx.new_local_fn("ctx.CreateSignal.redraw", move |_, _| {
            if let Some(half) = owner.upgrade() {
                half.epoch.set(half.epoch.get().wrapping_add(1));
            }
            Ok(Val::UNDEFINED)
        });
        let sig_ctor = signal.val(ctx);
        let new_fn = opencode_plugin_runtime::chunk::eval_call(
            ctx,
            "=ctx.CreateSignal",
            CREATE_SIGNAL_WRAP,
            &[sig_ctor, redraw],
        )?;
        let k_create_signal = ctx.key("CreateSignal");
        ctx.obj_set(obj, k_create_signal, new_fn);
    } else {
        method(ctx, obj, "CreateSignal", move |ctx, _| {
            let sig_ctor = signal.val(ctx);
            call_fn_val(ctx, sig_ctor, Val::UNDEFINED, &[])
        });
    }

    let hot = hot.clone();
    method(ctx, obj, "BindHotState", move |ctx, args| {
        let save = arg_fn(ctx, args, 0)?;
        let load = arg_fn(ctx, args, 1)?;
        let save_v = save.val(ctx);
        let load_v = load.val(ctx);
        hot.set(ctx, "save", save_v);
        hot.set(ctx, "load", load_v);
        Ok(Val::UNDEFINED)
    });

    if half.kind == Kind::Window {
        let v = vmx.clone();
        method(ctx, obj, "CreateEditor", move |ctx, args| {
            let initial = arg_opt_str(ctx, args, 0)?;
            services::editor(ctx, &v, initial)
        });
    }

    let ctx_signals: &'static [&'static str] = if half.kind == Kind::Window {
        &["Disposing", "FocusChanged"]
    } else {
        &["Disposing"]
    };
    services::lazy_signals(ctx, vmx, obj, "ctx", ctx_signals)?;

    let kinds = allowed_kinds(half.kind);
    let v = vmx.clone();
    let add_contrib = ctx.new_local_fn("ctx.Add", move |ctx, args| {
        let idx = arg_i64(args, 0).map_err(|e| e.to_val(ctx))?;
        let Some(&kind) = usize::try_from(idx).ok().and_then(|i| kinds.get(i)) else {
            return Err(JsError::runtime("unknown contribution kind").to_val(ctx));
        };
        let spec_val = arg_val(args, 1);
        if !ctx.is_object(spec_val) {
            return Err(
                JsError::type_error(format!("{}: spec must be an object", kind.method()))
                    .to_val(ctx),
            );
        }
        add(ctx, &v, kind, spec_val).map_err(|e| e.to_val(ctx))
    });
    let add_names_csv = ctx.new_str(contrib_methods_csv(half.kind));
    opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=ctx.Add",
        ADD_METHODS_JS,
        &[obj, add_names_csv, add_contrib],
    )?;

    Ok(obj)
}

fn add(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, kind: ContributionKind, spec_val: Val) -> JsResult<Val> {
    let half = &vmx.half;
    match kind {
        ContributionKind::ServerSource => half.require(Capability::Servers, "ctx.AddServerSource")?,
        ContributionKind::Window => half.require(Capability::Windows, "ctx.AddWindow")?,
        _ => {}
    }
    let id_key = ctx.key(if kind == ContributionKind::McpTool { "name" } else { "id" });
    let id = ctx
        .obj_get(spec_val, id_key)
        .and_then(|v| ctx.as_str(v))
        .unwrap_or_default();
    if id.is_empty() {
        return Err(JsError::runtime(format!("{}: the spec needs an id", kind.method())));
    }
    let key = with_stack_key_parts(&[half.id.as_ref(), ".", id.as_str()], intern);
    let added_slot = vmx.with_contribs(|c| {
        c.add(ctx, kind, spec_val, key, &|msg| vmx.warn(msg))?;
        JsResult::Ok((kind == ContributionKind::Slot).then(|| c.slots.last().map(|s| s.spec.at)).flatten())
    })?;
    half.epoch.set(half.epoch.get() + 1);
    crate::plugin_host::contrib::bump();
    crate::plugin_host::bump_contribution(kind, added_slot);
    contribution(ctx, vmx, kind, id, added_slot)
}

/// The `Contribution` an `Add*` returns: `Withdraw` takes it out, `Refresh` redraws it.
fn contribution(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    kind: ContributionKind,
    id: String,
    added_slot: Option<SlotName>,
) -> JsResult<Val> {
    let is_server_source = kind == ContributionKind::ServerSource;
    let handle = ctx.new_object(if is_server_source { 3 } else { 2 });

    let v = vmx.clone();
    method(ctx, handle, "Refresh", move |_, _| {
        v.half.epoch.set(v.half.epoch.get().wrapping_add(1));
        if v.half.kind != Kind::Window {
            crate::plugin_host::bump_contribution(kind, added_slot);
        }
        Ok(Val::UNDEFINED)
    });

    if is_server_source {
        let order = vmx
            .with_contribs(|c| c.server_sources.iter().find(|s| s.spec.id == id).and_then(|s| s.spec.order))
            .unwrap_or(0);
        super::server_sources::add(&vmx.half.id, &id, order);

        let (v, source) = (vmx.clone(), id.clone());
        method(ctx, handle, "SetEntries", move |ctx, args| {
            let entries_data = Data::from_val(ctx, arg_val(args, 0));
            let ready = arg_opt_bool(args, 1)?;
            let entries: Vec<spec::ServerEntry> = spec::lenient::list(entries_data.to_json())
                .map_err(|e| JsError::runtime(format!("ServerSource.SetEntries: {e}")))?;
            super::server_sources::set_entries(&v.half.id, &source, entries, ready.unwrap_or(true));
            super::cx::ask(&v.half.id, super::cx::Request::ServersChanged);
            Ok(Val::UNDEFINED)
        });

        let (v, source) = (vmx.clone(), id);
        method(ctx, handle, "Withdraw", move |_, _| {
            v.with_contribs(|c: &mut Contribs| c.withdraw(kind, &source));
            v.half.epoch.set(v.half.epoch.get().wrapping_add(1));
            crate::plugin_host::contrib::bump();
            super::server_sources::withdraw(&v.half.id, &source);
            super::cx::ask(&v.half.id, super::cx::Request::ServersChanged);
            Ok(Val::UNDEFINED)
        });
    } else {
        let (v, gone) = (vmx.clone(), id);
        method(ctx, handle, "Withdraw", move |_, _| {
            let on_close = (kind == ContributionKind::Window)
                .then(|| {
                    v.with_contribs(|c: &mut Contribs| {
                        c.windows
                            .iter()
                            .find(|w| w.spec.id == gone)
                            .and_then(|w| w.f("onClose").cloned())
                    })
                })
                .flatten();
            let gone_slot = v.with_contribs(|c: &mut Contribs| {
                let slot = (kind == ContributionKind::Slot)
                    .then(|| c.slots.iter().find(|s| s.spec.id == gone).map(|s| s.spec.at))
                    .flatten();
                c.withdraw(kind, &gone);
                slot
            });
            if kind == ContributionKind::Window {
                super::cx::ask(
                    &v.half.id,
                    super::cx::Request::Window(
                        crate::plugin_host::aux_windows::WindowAction::Withdraw {
                            id: gone.clone(),
                            on_close,
                        },
                    ),
                );
            }
            v.half.epoch.set(v.half.epoch.get() + 1);
            crate::plugin_host::contrib::bump();
            crate::plugin_host::bump_contribution(kind, gone_slot);
            Ok(Val::UNDEFINED)
        });
    }

    Ok(handle)
}

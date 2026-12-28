//! Bind the plugin-facing Embeds service and dispatch its requests.

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, TypedCompleter, services::embeds as binding};
use opencode_plugin_runtime::console::DataJson;
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsResult, Key, Val, arg_i64, arg_opt_decode,
    async_method, val_to_data,
};
use rune::time::Instant;

use super::adapter::{caller_identity, defer_on_owner, with_host, with_host_opt};
use super::host::EmbedsHost;
use super::machine::{PendingEmbedCdp, PendingEmbedCdpKind};
use super::{EVAL_TIMEOUT, EmbedAction, EmbedPhase, bridge, create};
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::services::{lazy_signals, signal, spec_half};
use crate::plugin_host::vm::Vmx;

struct EmbedsServiceHost(Rc<str>);

impl EmbedsServiceHost {
    fn ask(&self, action: EmbedAction) -> JsResult<()> {
        cx::ask(&self.0, Request::Embed(action));
        Ok(())
    }
}

impl binding::Service for EmbedsServiceHost {
    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::EmbedEngine);
        with_host("Embeds.Available", |host| Ok(!host.browser_unsupported()))
    }

    fn navigate(&self, _ctx: &mut HostCtx<'_>, id: String, url: String) -> JsResult<()> {
        self.ask(EmbedAction::Navigate { id, url })
    }

    fn reload(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
        self.ask(EmbedAction::Reload { id })
    }

    fn back(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
        self.ask(EmbedAction::Back { id })
    }

    fn forward(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
        self.ask(EmbedAction::Forward { id })
    }

    fn close(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
        self.ask(EmbedAction::Close { id })
    }

    fn state(
        &self,
        _ctx: &mut HostCtx<'_>,
        id: String,
    ) -> JsResult<Encoded<opencode_plugin_spec::EmbedState>> {
        cx::read(Dep::Embed(self.0.clone(), id.clone()));
        with_host("Embeds.State", |host| {
            let embeds = host.embeds();
            Ok(embeds
                .get_owned(&self.0, &id)
                .map_or_else(|| EmbedPhase::Closed.to_spec(), |e| e.phase.to_spec())
                .into())
        })
    }

    fn eval_async(
        &self,
        ctx: &mut HostCtx<'_>,
        id: String,
        js: String,
        done: TypedCompleter<Data>,
    ) -> JsResult<()> {
        eval_async(ctx, id, js, done.into_raw())
    }

    fn insert_css(&self, _ctx: &mut HostCtx<'_>, id: String, css: String) -> JsResult<Option<String>> {
        if css.len() > bridge::MAX_EMBED_CSS_BYTES {
            return Ok(None);
        }
        let key = with_host("Embeds.InsertCss", |host| {
            let embeds = host.embeds();
            let Some(entry) = embeds.get_owned(&self.0, &id) else { return Ok(None) };
            let used: usize = entry.injected_css.values().map(String::len).sum();
            if entry.phase.tab_id().is_none()
                || entry.injected_css.len() >= bridge::MAX_CSS_PER_EMBED
                || used.saturating_add(css.len()) > bridge::MAX_TOTAL_CSS_BYTES_PER_EMBED
            {
                return Ok(None);
            }
            Ok(Some(embeds.alloc_css_key()))
        })?;
        if let Some(ref k) = key {
            cx::ask(&self.0, Request::Embed(EmbedAction::InsertCss { id, key: k.clone(), css }));
        }
        Ok(key)
    }

    fn remove_css(&self, _ctx: &mut HostCtx<'_>, id: String, css_key: String) -> JsResult<()> {
        self.ask(EmbedAction::RemoveCss { id, key: css_key })
    }

    fn post_message(&self, ctx: &mut HostCtx<'_>, id: String, payload: Val) -> JsResult<bool> {
        let data = val_to_data(ctx, payload)?;
        let Ok(payload_json) = serde_json::to_string(&DataJson(&data)) else {
            return Ok(false);
        };
        if payload_json.len() > bridge::MAX_EMBED_MSG_BYTES {
            return Ok(false);
        }
        let ok = with_host("Embeds.PostMessage", |host| {
            Ok(host.embeds().get_owned(&self.0, &id).and_then(|e| e.phase.tab_id()).is_some())
        })?;
        if ok {
            cx::ask(&self.0, Request::Embed(EmbedAction::PostMessage { id, payload_json }));
        }
        Ok(ok)
    }

    fn capture_async(
        &self,
        ctx: &mut HostCtx<'_>,
        id: String,
        done: TypedCompleter<Option<opencode_plugin_spec::ImageId>>,
    ) -> JsResult<()> {
        let (plugin_id, vm_id) = caller_identity(ctx)?;
        let done = done.into_raw();
        defer_on_owner("Embeds.CaptureAsync", move |host, _| {
            bridge::start_capture(host, plugin_id, vm_id, id, done);
        })
    }
}

/// Builds the `Embeds` JS service object for VM `vmx`.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    const KEY_MESSAGE: Key = Key::new("Message");
    let plugin = vmx.half.id.clone();
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(EmbedsServiceHost(plugin)))?;
    async_method(ctx, obj, binding::KEY_CREATE_ASYNC.as_str(), create_async)?;
    let msg_sig = build_message_signal(ctx, vmx)?;
    ctx.obj_set(obj, KEY_MESSAGE, msg_sig);
    lazy_signals(ctx, vmx, obj, binding::SERVICE, &["Changed"])
}

fn build_message_signal(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>) -> JsResult<Val> {
    let p_track = vmx.half.id.clone();
    let vm_track = vmx.vm.clone();
    let on_msg_delta = ctx.new_local_fn("Embeds.Message.delta", move |ctx, args| {
        let delta = arg_i64(args, 0).map_err(|e| e.to_val(ctx))?;
        let vm = vm_track.get();
        if vm != 0 {
            with_host_opt(|host| {
                bridge::update_message_listeners(host, p_track.clone(), vm, delta);
            });
        }
        Ok(Val::UNDEFINED)
    });
    let raw_msg_sig = signal(ctx, vmx, "Embeds.Message")?;
    bridge::wrap_message_signal(ctx, raw_msg_sig, on_msg_delta)
}

fn create_async(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let opts: opencode_plugin_spec::EmbedCreateOptions =
        arg_opt_decode(ctx, args, 0, "Embeds.CreateAsync")?;
    let (plugin_id, vm_id) = caller_identity(ctx)?;
    let req = match create::validate_request(opts) {
        Ok(req) => req,
        Err(err) => {
            done.reject(err);
            return Ok(());
        }
    };
    defer_on_owner("Embeds.CreateAsync", move |host, tx| {
        tx.instant();
        match create::create_in_host(host, Rc::from(plugin_id), vm_id, req) {
            Ok(embed_id) => {
                host.bump_panels_scope();
                done.complete(Data::String(embed_id));
            }
            Err(err) => done.reject(err),
        }
    })
}

fn eval_async(ctx: &mut HostCtx<'_>, embed_id: String, js: String, done: Completer) -> JsResult<()> {
    let (plugin_id, _) = caller_identity(ctx)?;
    defer_on_owner("Embeds.EvalAsync", move |host, _| {
        start_eval(host, plugin_id, embed_id, js, done);
    })
}

fn start_eval(
    host: &mut dyn EmbedsHost,
    plugin_id: String,
    embed_id: String,
    js: String,
    done: Completer,
) {
    let tab_id = match host.embeds().get_owned(&plugin_id, &embed_id) {
        Some(entry) => match entry.phase.tab_id() {
            Some(tid) => tid,
            None => {
                return done.reject(format!(
                    "Embed {embed_id} is not backed by an active web surface ({}).",
                    entry.phase.status()
                ));
            }
        },
        None => {
            return done.reject(format!("Embed {embed_id} was not found or belongs to another plugin."));
        }
    };
    if !host.has_live_sidecar() {
        return done.reject("Embedded web engine is not running yet.");
    }
    host.freeze_tab(tab_id, false);
    let params = serde_json::json!({ "expression": js, "returnByValue": true, "awaitPromise": true });
    match host.send_cdp(tab_id, "Runtime.evaluate", params) {
        Ok(req_id) => {
            host.embeds_mut().pending_cdp.insert(
                req_id,
                PendingEmbedCdp {
                    embed_id,
                    tab_id,
                    deadline: Instant::now() + EVAL_TIMEOUT,
                    kind: PendingEmbedCdpKind::Eval(done),
                },
            );
        }
        Err(err) => done.reject(err),
    }
}

//! Bind the plugin-facing Embeds service and dispatch its requests.

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, TypedCompleter, services::embeds as binding};
use opencode_plugin_runtime::js::{
    Completer, Data, HostCtx, JsResult, Key, Val, async_method, val_to_data,
};
#[cfg(not(target_arch = "wasm32"))]
use rune::{Tx, time::Instant};

use super::create::create_async;
use super::{EMBEDS, EmbedAction, EmbedPhase, bridge, caller_identity};
#[cfg(not(target_arch = "wasm32"))]
use super::{
    EVAL_TIMEOUT, defer_to_owner,
    machine::{PendingEmbedCdp, PendingEmbedCdpKind},
};
#[cfg(target_arch = "wasm32")]
use super::UNAVAILABLE_MSG;
#[cfg(not(target_arch = "wasm32"))]
use crate::App;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::services::{lazy_signals, spec_half, with_app};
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
        #[cfg(not(target_arch = "wasm32"))]
        {
            with_app("Embeds.Available", |app| Ok(!app.browser_unsupported()))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Ok(false)
        }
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
        with_app("Embeds.State", |app| {
            let embeds = app.kernel.slots.get(&EMBEDS);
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
        let key = with_app("Embeds.InsertCss", |app| {
            let embeds = app.kernel.slots.get(&EMBEDS);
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
        let Ok(payload_json) = serde_json::to_string(&data.to_json()) else {
            return Ok(false);
        };
        if payload_json.len() > bridge::MAX_EMBED_MSG_BYTES {
            return Ok(false);
        }
        let ok = with_app("Embeds.PostMessage", |app| {
            Ok(app
                .kernel
                .slots
                .get(&EMBEDS)
                .get_owned(&self.0, &id)
                .and_then(|e| e.phase.tab_id())
                .is_some())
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
        bridge::capture_async(ctx, id, done.into_raw())
    }
}

/// Builds the `Embeds` JS service object for VM `vmx`.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    const KEY_MESSAGE: Key = Key::new("Message");
    let plugin = vmx.half.id.clone();
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(EmbedsServiceHost(plugin)))?;
    async_method(ctx, obj, binding::KEY_CREATE_ASYNC.as_str(), create_async)?;
    let msg_sig = bridge::build_message_signal(ctx, vmx)?;
    ctx.obj_set(obj, KEY_MESSAGE, msg_sig);
    lazy_signals(ctx, vmx, obj, binding::SERVICE, &["Changed"])
}

fn eval_async(ctx: &mut HostCtx<'_>, embed_id: String, js: String, done: Completer) -> JsResult<()> {
    let (plugin_id, _) = caller_identity(ctx)?;
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (embed_id, js, plugin_id);
        done.reject(UNAVAILABLE_MSG);
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    with_app("Embeds.EvalAsync", |app| {
        defer_to_owner(app, move |s: &mut App, _: &mut Tx| {
            let tab_id = match s.kernel.slots.get(&EMBEDS).get_owned(&plugin_id, &embed_id) {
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
            if !s.workspace_panes.browser.host.has_live_sidecar() {
                return done.reject("Embedded web engine is not running yet.");
            }
            s.workspace_panes.browser.host.freeze_tab(tab_id, false);
            let params = serde_json::json!({ "expression": js, "returnByValue": true, "awaitPromise": true });
            match s.workspace_panes.browser.host.send_cdp(tab_id, "Runtime.evaluate".to_owned(), params, None) {
                Ok(req_id) => {
                    s.kernel.slots.get_mut(&EMBEDS).pending_cdp.insert(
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
        });
        Ok(())
    })
}

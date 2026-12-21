//! Isolated `CefRequestContext` entries, pre-init resource blocking, and context creation.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use cef::rc::Rc as _;
use cef::{
    Browser, Callback, CefString, CompletionCallback, Frame, ImplCompletionCallback,
    ImplCookieManager, ImplRequest, ImplRequestContext, ImplRequestContextHandler,
    ImplResourceRequestHandler, Request, RequestContext, RequestContextHandler,
    RequestContextSettings, ResourceRequestHandler, Response, ReturnValue, WrapCompletionCallback,
    WrapRequestContextHandler, WrapResourceRequestHandler, sys, wrap_completion_callback,
    wrap_request_context_handler, wrap_resource_request_handler,
};

use super::{DeferredOutcome, failure_reason, prefs};
use crate::wire::RemoteProxyConfig;

// CEF 156.0.26 dereferences a null `CefCompletionCallback*` (`0xC0000005` at `libcef.dll+0x2e7810`)
// when `NetworkContext::CloseAllConnections` completes on a live `CefBrowserContext`.
wrap_completion_callback! {
    struct NoopCompletion;
    impl CompletionCallback {
        fn on_complete(&self) {}
    }
}

pub(super) fn close_connections(ctx: &RequestContext) {
    let mut cb = NoopCompletion::new();
    ctx.close_all_connections(Some(&mut cb));
}

/// Optional context-wide `CefResourceRequestHandler` callback (used by PREVIEWS `#281` to confine
/// Web Workers, `sendBeacon`, WebSockets, and subresources on `oc-preview://` contexts).
pub type ResourceHook = Arc<
    dyn Fn(
            Option<&mut Browser>,
            Option<&mut Frame>,
            Option<&mut Request>,
            i32,
            i32,
            Option<&CefString>,
            Option<&mut i32>,
        ) -> Option<ResourceRequestHandler>
        + Send
        + Sync,
>;

/// Per-creation hooks allowing callers such as PREVIEWS (`#281`) to register custom scheme
/// factories and context-wide resource filters without duplicating `request_context_create_context`.
#[derive(Default)]
pub struct ContextHooks {
    pub resource_filter: Option<ResourceHook>,
    pub exclude_default_cookie_schemes: bool,
    /// Retained for compatibility with `#281` callers; all isolated contexts enforce verified
    /// lockdown preferences unconditionally.
    #[allow(dead_code)]
    pub require_lockdown_prefs: bool,
    /// Invoked inside `on_request_context_initialized` ONLY AFTER `apply_context_prefs` succeeds
    /// (e.g. registering `PreviewSchemeHandlerFactory` only once lockdown prefs are verified).
    pub on_initialized: Option<Box<dyn FnOnce(&RequestContext) + Send>>,
}

pub(super) enum ProxyApplyResult {
    Applied(Option<Arc<AtomicBool>>),
    Failed,
}

pub(super) struct ContextEntry {
    pub(super) ctx: RequestContext,
    pub(super) tabs: HashSet<u64>,
    pub(super) require_proxy: bool,
    pub(super) initialized: Arc<AtomicBool>,
    pub(super) prefs_ok: Arc<AtomicBool>,
    pub(super) suspended: Arc<AtomicBool>,
    /// True ONLY when `initialized && prefs_ok && !suspended` (and `on_initialized` has run).
    /// For `RemoteServer`, `require_proxy` guarantees a verified live proxy is active whenever `ready`.
    pub(super) ready: Arc<AtomicBool>,
    pub(super) proxy: Arc<Mutex<Option<RemoteProxyConfig>>>,
    /// `(tab_id, generation, url)` loads waiting for `on_request_context_initialized`.
    pub(super) deferred_loads: Arc<Mutex<Vec<(u64, u64, String)>>>,
}

impl ContextEntry {
    pub(super) fn teardown(&self) {
        self.suspended.store(true, Ordering::Release);
        self.ready.store(false, Ordering::Release);
        self.deferred_loads.lock().unwrap().clear();
        self.ctx.clear_scheme_handler_factories();
        close_connections(&self.ctx);
        if let Some(mgr) = self.ctx.cookie_manager(None) {
            let _ = mgr.delete_cookies(None, None, None);
        }
    }

    pub(super) fn apply_proxy_update(&self, cfg: &RemoteProxyConfig) -> ProxyApplyResult {
        *self.proxy.lock().unwrap() = Some(cfg.clone());
        if self.initialized.load(Ordering::Acquire) {
            // Gate off BEFORE rotating prefs and closing old connections; caller flips
            // `ready = true` LAST only after syncing `t.prompts.proxy` on all live tabs.
            self.ready.store(false, Ordering::Release);
            let ok = prefs::apply_context_prefs(&self.ctx, Some(cfg), true);
            self.prefs_ok.store(ok, Ordering::Release);
            self.suspended.store(!ok, Ordering::Release);
            close_connections(&self.ctx);
            if ok { ProxyApplyResult::Applied(Some(self.ready.clone())) } else { ProxyApplyResult::Failed }
        } else {
            self.suspended.store(false, Ordering::Release);
            ProxyApplyResult::Applied(None)
        }
    }

    pub(super) fn queue_deferred_load(&self, tab_id: u64, generation: u64, url: &str) {
        let mut loads = self.deferred_loads.lock().unwrap();
        loads.retain(|(id, _, _)| *id != tab_id);
        loads.push((tab_id, generation, url.to_owned()));
    }
}

fn is_about_blank(url: &str) -> bool {
    url.trim().eq_ignore_ascii_case("about:blank")
}

fn deny_all(_: &str) -> bool {
    false
}

// Shared fail-closed `CefResourceRequestHandler` enforcing URL load/redirect predicates and
// unconditionally forbidding external OS protocol execution (`extensions.rs` & `!ready` contexts).
wrap_resource_request_handler! {
    pub struct UrlFilterResourceHandler {
        allow_load: fn(&str) -> bool,
        allow_redirect: fn(&str) -> bool,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let url = request.map(|r| CefString::from(&r.url()).to_string()).unwrap_or_default();
            if (self.allow_load)(&url) { ReturnValue::CONTINUE } else { ReturnValue::CANCEL }
        }

        fn on_resource_redirect(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _response: Option<&mut Response>,
            new_url: Option<&mut CefString>,
        ) {
            if let Some(target) = new_url && !(self.allow_redirect)(&target.to_string()) {
                *target = CefString::from("");
            }
        }

        fn on_protocol_execution(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            allow_os_execution: Option<&mut ::std::os::raw::c_int>,
        ) {
            if let Some(allow) = allow_os_execution {
                *allow = 0;
            }
        }
    }
}

wrap_request_context_handler! {
    struct IsolatedContextHandler {
        require_proxy: bool,
        initialized: Arc<AtomicBool>,
        prefs_ok: Arc<AtomicBool>,
        suspended: Arc<AtomicBool>,
        ready: Arc<AtomicBool>,
        proxy: Arc<Mutex<Option<RemoteProxyConfig>>>,
        ready_loads: Arc<Mutex<Vec<DeferredOutcome>>>,
        deferred_loads: Arc<Mutex<Vec<(u64, u64, String)>>>,
        on_initialized: Arc<Mutex<Option<Box<dyn FnOnce(&RequestContext) + Send>>>>,
        resource_filter: Option<ResourceHook>,
        pump: Sender<crate::Event>,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, request_context: Option<&mut RequestContext>) {
            let proxy = self.proxy.lock().unwrap().clone();
            // Preview and artifact contexts (the ones with a resource filter) never print: nobody
            // need be watching them, and a native print dialog stops the whole engine (#662).
            let applied = request_context.as_deref().is_some_and(|ctx| {
                prefs::apply_context_prefs(ctx, proxy.as_ref(), self.require_proxy)
                    && (self.resource_filter.is_none() || prefs::set_and_verify_bool_pref(ctx, "printing.enabled", false))
            });
            if applied && let Some(ctx) = request_context.as_deref() {
                crate::preview::handler::ban_file_scheme(ctx);
                let hook = self.on_initialized.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook(ctx);
                }
            }
            let is_suspended = self.suspended.load(Ordering::Acquire);
            self.prefs_ok.store(applied, Ordering::Release);
            self.ready.store(applied && !is_suspended, Ordering::Release);
            self.initialized.store(true, Ordering::Release);
            let pending = std::mem::take(&mut *self.deferred_loads.lock().unwrap());
            if !pending.is_empty() {
                let mut out = self.ready_loads.lock().unwrap();
                for (tab_id, generation, url) in pending {
                    if applied {
                        if !is_suspended {
                            out.push(DeferredOutcome::Load { tab_id, generation, url });
                        }
                    } else {
                        out.push(DeferredOutcome::Refuse {
                            tab_id,
                            generation,
                            reason: failure_reason(self.require_proxy),
                        });
                    }
                }
                let _ = self.pump.send(crate::Event::Pump(0));
            }
        }

        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            is_navigation: ::std::os::raw::c_int,
            is_download: ::std::os::raw::c_int,
            request_initiator: Option<&CefString>,
            disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            // Cancel every non-`about:blank` request before `on_request_context_initialized`
            // finishes or while a remote context is suspended (`!ready`).
            if !self.ready.load(Ordering::Acquire) {
                return Some(UrlFilterResourceHandler::new(is_about_blank, deny_all));
            }
            self.resource_filter.as_ref().and_then(|hook| {
                hook(browser, frame, request, is_navigation, is_download, request_initiator, disable_default_handling)
            })
        }
    }
}

pub(super) fn create_isolated_context(
    proxy: Option<RemoteProxyConfig>,
    require_proxy: bool,
    ready_loads: Arc<Mutex<Vec<DeferredOutcome>>>,
    pump: Sender<crate::Event>,
    hooks: ContextHooks,
) -> Result<ContextEntry, &'static str> {
    let initialized = Arc::new(AtomicBool::new(false));
    let prefs_ok = Arc::new(AtomicBool::new(false));
    let suspended = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let proxy_arc = Arc::new(Mutex::new(proxy));
    let deferred_loads = Arc::new(Mutex::new(Vec::new()));
    let mut handler = IsolatedContextHandler::new(
        require_proxy,
        initialized.clone(),
        prefs_ok.clone(),
        suspended.clone(),
        ready.clone(),
        proxy_arc.clone(),
        ready_loads,
        deferred_loads.clone(),
        Arc::new(Mutex::new(hooks.on_initialized)),
        hooks.resource_filter,
        pump,
    );
    // Empty `cache_path` + `persist_session_cookies: 0` creates a strictly ephemeral in-memory
    // storage/cookie/cache/SW partition isolated from `OPENCODE_BROWSER_PROFILE` and extensions.
    let settings = RequestContextSettings {
        size: std::mem::size_of::<sys::_cef_request_context_settings_t>(),
        cache_path: CefString::default(),
        persist_session_cookies: 0,
        accept_language_list: CefString::default(),
        cookieable_schemes_list: CefString::default(),
        cookieable_schemes_exclude_defaults: i32::from(hooks.exclude_default_cookie_schemes),
    };
    let Some(ctx) = cef::request_context_create_context(Some(&settings), Some(&mut handler)) else {
        return Err("browser.context.unavailable");
    };
    Ok(ContextEntry {
        ctx,
        tabs: HashSet::new(),
        require_proxy,
        initialized,
        prefs_ok,
        suspended,
        ready,
        proxy: proxy_arc,
        deferred_loads,
    })
}

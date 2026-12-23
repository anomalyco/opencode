//! Remote-server partition proxies and non-default context teardown for a [`crate::BrowserHost`].

use crate::protocol::{ContextKind, HostMsg, RemoteProxyConfig};

fn validate_remote_proxy(cfg: &RemoteProxyConfig) -> Result<(), &'static str> {
    crate::policy::validate_proxy_endpoint(
        &cfg.host,
        cfg.port,
        cfg.username.as_deref(),
        cfg.password.as_deref(),
    )
}

impl crate::BrowserHost {
    fn sync_remote_server_tabs(&mut self, sid: &str, proxy: Option<&RemoteProxyConfig>) {
        for t in &mut self.tabs {
            if let ContextKind::RemoteServer { server_id: id, proxy: cur } = &mut t.context
                && id.trim() == sid
            {
                *cur = proxy.cloned();
                if proxy.is_none() {
                    t.prompts.visit_permissions.clear();
                } else if t.refusal.as_deref() == Some("browser.proxy.required") {
                    t.refusal = None;
                }
            }
        }
    }

    /// Returns the currently registered loopback tunnel proxy for `server_id`, if any.
    pub fn remote_proxy(&self, server_id: &str) -> Option<&RemoteProxyConfig> {
        self.remote_proxies.get(server_id.trim())
    }

    /// Resolves & validates a `RemoteServer` context's loopback proxy before opening a tab;
    /// when a valid explicit `Some(cfg)` updates `remote_proxies`, clears suspended banners on
    /// existing tabs for that server.
    pub(crate) fn resolve_remote_context(&mut self, context: &mut ContextKind) -> Option<&'static str> {
        let ContextKind::RemoteServer { server_id, proxy } = context else { return None };
        let sid = server_id.trim().to_owned();
        server_id.clone_from(&sid);
        if sid.is_empty() { return Some("browser.context.invalid"); }
        let explicit = proxy.is_some();
        if !explicit {
            *proxy = self.remote_proxies.get(&sid).cloned();
        }
        let Some(cfg) = proxy.as_ref() else { return Some("browser.proxy.required") };
        if let Err(reason) = validate_remote_proxy(cfg) {
            return Some(reason);
        }
        if explicit {
            let cfg = cfg.clone();
            self.remote_proxies.insert(sid.clone(), cfg.clone());
            self.sync_remote_server_tabs(&sid, Some(&cfg));
        }
        None
    }

    /// Updates or suspends the local loopback tunnel proxy on a remote server partition.
    /// Rejects invalid proxy configs (must be a strict loopback IP literal + non-empty Basic creds).
    /// Clearing (`None`) suspends live tabs in the engine without destroying unsaved user state;
    /// supplying `Some(cfg)` clears the suspended refusal banner on matching tabs.
    pub fn set_partition_proxy(&mut self, server_id: &str, proxy: Option<RemoteProxyConfig>) -> bool {
        let sid = server_id.trim();
        if sid.is_empty() { return false; }
        if let Some(cfg) = &proxy {
            if validate_remote_proxy(cfg).is_err() { return false; }
            self.remote_proxies.insert(sid.to_owned(), cfg.clone());
        } else {
            self.remote_proxies.remove(sid);
            self.site_permissions.clear_session(sid);
        }
        self.sync_remote_server_tabs(sid, proxy.as_ref());
        if self.is_connected() && self.engine_partitions() && self.engine_remote_proxy() {
            self.send(HostMsg::SetPartitionProxy { server_id: sid.to_owned(), proxy });
        }
        true
    }

    /// Closes connections and releases a non-default preview or remote server context in the engine.
    pub fn drop_context(&mut self, context: ContextKind) {
        if let ContextKind::RemoteServer { server_id, .. } = &context {
            let sid = server_id.trim();
            self.remote_proxies.remove(sid);
            self.site_permissions.clear_session(sid);
            for t in &mut self.tabs {
                if let ContextKind::RemoteServer { server_id: id, .. } = &t.context && id.trim() == sid {
                    t.prompts.visit_permissions.clear();
                }
            }
        }
        if !context.is_default() {
            self.send(HostMsg::DropContext { context });
        }
    }
}

//! Export-time approximate heap byte accounting for [`BrowserHost`].

use std::mem::size_of;

use serde_json::Value;

use crate::extensions::PopupState;
use crate::protocol::{
    DownloadFile, EngineMsg, ExtensionActionSnapshot, PageContextMenu, PickedElement,
    RemoteProxyConfig, TabSnapshot,
};

use super::{BrowserHost, BrowserTab, CdpEvent};

fn opt_str_cap(s: &Option<String>) -> usize {
    s.as_ref().map_or(0, String::capacity)
}

fn json_bytes(root: &Value) -> usize {
    const MAX_NODES: usize = 256;
    let mut total = 0usize;
    let mut visited = 0usize;
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        visited += 1;
        if visited > MAX_NODES {
            break;
        }
        let room = MAX_NODES.saturating_sub(visited.saturating_add(stack.len()));
        match v {
            Value::String(s) => total = total.saturating_add(s.capacity()),
            Value::Array(items) => {
                total = total.saturating_add(items.capacity().saturating_mul(size_of::<Value>()));
                for item in items.iter().take(room) {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                total = total.saturating_add(map.len().saturating_mul(size_of::<(String, Value)>()));
                for (k, val) in map.iter().take(room) {
                    total = total.saturating_add(k.capacity());
                    stack.push(val);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    total
}

fn download_bytes(f: &DownloadFile) -> usize {
    f.id.capacity()
        .saturating_add(f.name.capacity())
        .saturating_add(f.mime.capacity())
        .saturating_add(f.path.capacity())
        .saturating_add(opt_str_cap(&f.error))
        .saturating_add(opt_str_cap(&f.source_url))
}

fn tab_snapshot_bytes(t: &TabSnapshot) -> usize {
    t.url
        .capacity()
        .saturating_add(t.title.capacity())
        .saturating_add(opt_str_cap(&t.load_error))
        .saturating_add(opt_str_cap(&t.favicon))
}

fn extension_action_bytes(a: &ExtensionActionSnapshot) -> usize {
    a.ext_id
        .capacity()
        .saturating_add(a.name.capacity())
        .saturating_add(a.version.capacity())
        .saturating_add(a.title.capacity())
        .saturating_add(opt_str_cap(&a.popup))
        .saturating_add(opt_str_cap(&a.options))
        .saturating_add(opt_str_cap(&a.icon))
        .saturating_add(a.badge_text.capacity())
        .saturating_add(opt_str_cap(&a.badge_color))
        .saturating_add(opt_str_cap(&a.badge_text_color))
}

fn engine_msg_heap_bytes(msg: &EngineMsg) -> usize {
    match msg {
        EngineMsg::CopiedImage { png_b64, .. } => png_b64.capacity(),
        EngineMsg::CopiedText { text, .. } => text.capacity(),
        EngineMsg::CpuFrame { bgra_b64, .. } => bgra_b64.capacity(),
        EngineMsg::CdpResponse { result, .. } => json_bytes(result),
        EngineMsg::CdpEvent { method, params, session_id, .. } => method
            .capacity()
            .saturating_add(opt_str_cap(session_id))
            .saturating_add(json_bytes(params)),
        EngineMsg::PageDiagnostic { level, event, fields, .. } => level
            .capacity()
            .saturating_add(event.capacity())
            .saturating_add(json_bytes(fields)),
        EngineMsg::TabList { tabs } => tabs
            .capacity()
            .saturating_mul(size_of::<TabSnapshot>())
            .saturating_add(tabs.iter().fold(0usize, |a, t| a.saturating_add(tab_snapshot_bytes(t)))),
        EngineMsg::TabUpdate { tab } => tab_snapshot_bytes(tab),
        EngineMsg::Download { file, .. } => download_bytes(file),
        EngineMsg::ExtensionsState { extensions, .. } => extensions
            .capacity()
            .saturating_mul(size_of::<ExtensionActionSnapshot>())
            .saturating_add(extensions.iter().fold(0usize, |a, e| a.saturating_add(extension_action_bytes(e)))),
        EngineMsg::ExtensionAction { action } => extension_action_bytes(action),
        EngineMsg::PreviewFetch { path, method, range, .. } => {
            path.capacity().saturating_add(method.capacity()).saturating_add(opt_str_cap(range))
        }
        EngineMsg::Refused { reason, .. } | EngineMsg::CopyImageFailed { reason, .. } => reason.capacity(),
        EngineMsg::PopupOpen { url, .. }
        | EngineMsg::PopupBlocked { url, .. }
        | EngineMsg::AppLinkBlocked { url, .. } => url.capacity(),
        EngineMsg::SharedFrame { texture, release_fence, .. } => {
            texture.capacity().saturating_add(release_fence.capacity())
        }
        _ => 0,
    }
}

impl BrowserHost {
    /// Approximate heap bytes retained by [`BrowserHost`]: open/hibernated tab metadata,
    /// software-fallback CPU frames (`ByteFrame` or pure-CPU `Pixels`), favicon caches, queued CDP/IPC payloads (`held`),
    /// site permissions & zoom tables, remote proxy configs, and extension action snapshots.
    /// Excludes GPU-backed shared textures (`SharedTexture`, `IOSurface`, `dmabuf`) which live
    /// outside Rust `GlobalAlloc`.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .tabs
            .capacity()
            .saturating_mul(size_of::<BrowserTab>())
            .saturating_add(self.visible_tabs.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.unthrottled_tabs.capacity().saturating_mul(size_of::<u64>() + 1))
            .saturating_add(self.retained_hidden.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.site_permissions.estimated_bytes())
            .saturating_add(self.site_zoom.estimated_bytes());

        for t in &self.tabs {
            total = total
                .saturating_add(t.url.capacity())
                .saturating_add(t.title.capacity())
                .saturating_add(opt_str_cap(&t.load_error))
                .saturating_add(opt_str_cap(&t.favicon))
                .saturating_add(opt_str_cap(&t.refusal))
                .saturating_add(t.find.query().len())
                .saturating_add(t.files.capacity().saturating_mul(size_of::<DownloadFile>()))
                .saturating_add(t.files.iter().fold(0usize, |a, f| a.saturating_add(download_bytes(f))))
                .saturating_add(t.file_roots.capacity().saturating_mul(size_of::<String>()))
                .saturating_add(t.file_roots.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
                .saturating_add(t.surface.cpu_frame_bytes());
        }

        total = total
            .saturating_add(
                self.extensions
                    .actions
                    .capacity()
                    .saturating_mul(size_of::<ExtensionActionSnapshot>()),
            )
            .saturating_add(
                self.extensions
                    .actions
                    .iter()
                    .fold(0usize, |a, act| a.saturating_add(extension_action_bytes(act))),
            )
            .saturating_add(
                self.extensions
                    .launched_ext_ids
                    .capacity()
                    .saturating_mul(size_of::<String>() + 1),
            )
            .saturating_add(
                self.extensions
                    .launched_ext_ids
                    .iter()
                    .fold(0usize, |a, id| a.saturating_add(id.capacity())),
            );

        if let PopupState::Open { ext_id, url, surface, .. } = &self.extensions.popup {
            total = total
                .saturating_add(ext_id.capacity())
                .saturating_add(url.capacity())
                .saturating_add(surface.cpu_frame_bytes());
        }

        total = total.saturating_add(
            self.remote_proxies
                .capacity()
                .saturating_mul(size_of::<String>() + size_of::<RemoteProxyConfig>() + 1),
        );
        for (k, cfg) in &self.remote_proxies {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(cfg.host.capacity())
                .saturating_add(opt_str_cap(&cfg.username))
                .saturating_add(opt_str_cap(&cfg.password))
                .saturating_add(opt_str_cap(&cfg.realm));
        }

        total = total.saturating_add(
            self.tab_favicons
                .capacity()
                .saturating_mul(size_of::<(u64, (Option<String>, std::collections::HashMap<String, String>))>() + 1),
        );
        for (last, map) in self.tab_favicons.values() {
            total = total
                .saturating_add(opt_str_cap(last))
                .saturating_add(map.capacity().saturating_mul(size_of::<String>() * 2 + 1));
            for (u, fav) in map {
                total = total.saturating_add(u.capacity()).saturating_add(fav.capacity());
            }
        }

        total = total
            .saturating_add(
                self.cdp_responses
                    .capacity()
                    .saturating_mul(size_of::<(u64, (u64, Result<Value, Value>))>() + 1),
            )
            .saturating_add(self.cdp_response_order.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.cancelled_cdp.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.cdp_events.capacity().saturating_mul(size_of::<CdpEvent>()))
            .saturating_add(self.picked.capacity().saturating_mul(size_of::<PickedElement>()))
            .saturating_add(self.context_menus.capacity().saturating_mul(size_of::<(u64, PageContextMenu)>()))
            .saturating_add(
                self.copied_images
                    .capacity()
                    .saturating_mul(size_of::<Result<String, String>>()),
            )
            .saturating_add(self.copied_texts.capacity().saturating_mul(size_of::<crate::prompts::CopiedText>()));

        for (_, res) in self.cdp_responses.values() {
            let v = match res { Ok(v) | Err(v) => v };
            total = total.saturating_add(json_bytes(v));
        }
        for ev in &self.cdp_events {
            total = total
                .saturating_add(ev.method.capacity())
                .saturating_add(opt_str_cap(&ev.session_id))
                .saturating_add(json_bytes(&ev.params));
        }
        for img in &self.copied_images {
            let s = match img { Ok(s) | Err(s) => s };
            total = total.saturating_add(s.capacity());
        }
        for entry in &self.copied_texts {
            total = total.saturating_add(entry.text.capacity());
        }
        for (_, u) in &self.pending_opens {
            total = total.saturating_add(u.capacity());
        }
        for (_, u) in &self.app_links {
            total = total.saturating_add(u.capacity());
        }
        if let Ok(held) = self.held.try_borrow() {
            total = total.saturating_add(held.capacity().saturating_mul(size_of::<(u64, EngineMsg)>()));
            for (_, msg) in held.iter() {
                total = total.saturating_add(engine_msg_heap_bytes(msg));
            }
        }
        #[cfg(feature = "engine")]
        if let Ok(guard) = self.cpu_slots.try_lock()
            && let Some(slots) = guard.as_ref()
        {
            total = total.saturating_add(slots.estimated_bytes());
        }
        total
    }

    /// Current capacity in bytes of active engine RX line scratch buffers (`raw_buf` on
    /// Windows/macOS, excluding the fixed 256 KiB `BufReader`; `FdLines::buf` on Linux).
    /// Reported disjointly from [`Self::estimated_bytes`].
    pub fn rx_buf_bytes(&self) -> usize {
        #[cfg(feature = "engine")]
        {
            crate::transport::rx_buf_bytes()
        }
        #[cfg(not(feature = "engine"))]
        {
            0
        }
    }
}

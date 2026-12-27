//! Tab opening for a [`crate::BrowserHost`]: the `OpenTab` message and the opens that wait for a connect.

use std::sync::atomic::Ordering;

use crate::frame::TabSurface;
use crate::installer::EngineStatus;
use crate::protocol::{ContextKind, HostMsg, PreviewSpec};

impl crate::BrowserHost {
    #[allow(clippy::too_many_arguments)]
    fn build_open_tab_msg(
        &mut self,
        tab_id: u64,
        url: String,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        focused: bool,
        context: ContextKind,
        preview: Option<PreviewSpec>,
        agent_driven: bool,
        allow_extension_pages: bool,
        ext_open_request_id: Option<u64>,
    ) -> HostMsg {
        let initial_url = if !context.is_isolated()
            && preview.is_none()
            && self.extensions.filter_gate.maybe_hold(tab_id, &url)
        {
            "about:blank".to_owned()
        } else {
            url
        };
        let allow_extension_pages = allow_extension_pages && !context.is_isolated() && !agent_driven;
        HostMsg::OpenTab {
            tab_id,
            url: initial_url,
            width_pt,
            height_pt,
            scale,
            focused,
            file_roots: Vec::new(),
            context,
            preview,
            agent_driven,
            allow_extension_pages,
            is_popup: false,
            ext_open_request_id,
        }
    }

    /// Whether `tab_id` has been sent to a connected engine (`OpenTab` already flushed).
    pub fn tab_open_in_engine(&self, tab_id: u64) -> bool {
        self.is_connected()
            && self.tabs.iter().any(|t| t.id == tab_id && t.has_engine_tab)
            && !self.pending_opens.iter().any(|(id, _)| *id == tab_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_tab_full(
        &mut self,
        raw_url: &str,
        _file_roots: Vec<String>,
        mut context: ContextKind,
        from_address: bool,
        agent_driven: bool,
        allow_extension_pages: bool,
        ext_open_request_id: Option<u64>,
    ) -> u64 {
        rune::marks::mark("browser.tab.open");
        self.opened.fetch_add(1, Ordering::Relaxed);
        let proxy_err = self.resolve_remote_context(&mut context);
        let candidate = if from_address {
            crate::address::resolve_address(raw_url)
        } else {
            crate::policy::with_scheme(raw_url)
        };
        let connected = self.is_connected();
        let ready = self.status() == EngineStatus::Ready;
        let ctx_ok = !ready || context.is_supported(self.engine_partitions(), self.engine_remote_proxy());
        let allow_extension_pages = allow_extension_pages && !context.is_isolated() && !agent_driven;
        let allowed_ext = allow_extension_pages
            && self.is_loaded_extension_url(&candidate)
            && (self.engine_extensions() || !connected);
        let refused = if let Some(err) = proxy_err {
            Some(err.to_owned())
        } else if !ctx_ok {
            Some("browser.partitions.unsupported".to_owned())
        } else if allowed_ext {
            None
        } else {
            crate::policy::refusal(&candidate, &[]).map(|r| r.code().to_owned())
        };
        let url = if refused.is_some() { "about:blank".to_owned() } else { candidate };
        let can_open_in_engine = proxy_err.is_none() && ctx_ok;
        let (id, surface) = self.alloc_tab_surface(TabSurface::new());
        let initial_zoom = if !context.is_isolated() { self.site_zoom.get(&url) } else { 1.0 };
        let sync_site_zoom = !context.is_isolated() && crate::site_zoom::site_of(&url).is_some();
        let ((width_pt, height_pt), scale) = self.last_viewport;
        if can_open_in_engine {
            self.clear_stale_fault_if_empty();
        }
        let connected = self.is_connected();
        let status = self.status();
        let ready = status == EngineStatus::Ready;
        let engine_unavailable = matches!(status, EngineStatus::Failed(_) | EngineStatus::Unsupported);
        let mut tab = crate::preview::new_tab(id, url.clone(), surface, (width_pt, height_pt), scale, context.clone());
        tab.title = "New tab".into();
        tab.zoom = initial_zoom;
        tab.loading = refused.is_none() && !engine_unavailable;
        tab.refusal = refused.clone();
        tab.rejected = u64::from(refused.is_some());
        tab.prompts.agent_driven = agent_driven;
        tab.allow_extension_pages = allow_extension_pages;
        tab.sent_resize = (can_open_in_engine && connected && (context.is_default() || ready))
            .then_some((width_pt, height_pt, scale));
        tab.has_engine_tab = can_open_in_engine;
        tab.residency = self.initial_residency(id);
        self.tabs.push(tab);
        self.sync_has_tabs();
        self.focused_tab = Some(id);
        if can_open_in_engine {
            if connected && (context.is_default() || ready) {
                self.send_open_tab_with_ext(
                    id, url, width_pt, height_pt, scale, true, Vec::new(), context, None,
                    agent_driven, allow_extension_pages, ext_open_request_id,
                );
                if sync_site_zoom {
                    self.send(HostMsg::SetZoom { tab_id: id, factor: initial_zoom });
                }
            } else if !engine_unavailable {
                self.pending_opens.push((id, url));
                self.ensure_connected();
            }
        }
        id
    }

    /// Sends `HostMsg::OpenTab` (carrying `agent_driven`) and mirrors `HostMsg::SetAgentDriven`
    /// when `agent_driven` is true so older engines without `OpenTab.agent_driven` still guard the tab.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_open_tab(
        &mut self,
        tab_id: u64,
        url: String,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        focused: bool,
        file_roots: Vec<String>,
        context: ContextKind,
        preview: Option<PreviewSpec>,
        agent_driven: bool,
    ) {
        self.send_open_tab_with_ext(
            tab_id, url, width_pt, height_pt, scale, focused, file_roots, context, preview,
            agent_driven, false, None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_open_tab_with_ext(
        &mut self,
        tab_id: u64,
        url: String,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        focused: bool,
        _file_roots: Vec<String>,
        context: ContextKind,
        preview: Option<PreviewSpec>,
        agent_driven: bool,
        allow_extension_pages: bool,
        ext_open_request_id: Option<u64>,
    ) {
        let fps = self.display_fps.load(Ordering::Relaxed);
        if fps != 0 {
            self.send(HostMsg::SetFrameRate { tab_id: Some(tab_id), fps });
        }
        let msg = self.build_open_tab_msg(
            tab_id, url, width_pt, height_pt, scale, focused, context, preview, agent_driven,
            allow_extension_pages, ext_open_request_id,
        );
        self.send(msg);
        if agent_driven {
            self.send(HostMsg::SetAgentDriven { tab_id, agent_driven: true });
        }
    }

    /// What `flush_pending_opens` would send for the tabs that wait now, for a connect to send
    /// itself. `file:`, `chrome-extension:`, and isolated/remote/preview tabs wait for `Ready`
    /// so an older engine never opens one.
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) fn pending_open_msgs(&mut self) -> Vec<(u64, HostMsg)> {
        let focused = self.focused_tab;
        let candidates: Vec<(u64, String)> = self
            .pending_opens
            .iter()
            .filter(|(tab_id, url)| {
                !crate::policy::is_file_scheme(url)
                    && !crate::policy::extension_origin(url)
                    && self
                        .tabs
                        .iter()
                        .any(|t| t.id == *tab_id && t.context.is_default() && t.preview_spec.is_none())
            })
            .cloned()
            .collect();
        let mut out = Vec::with_capacity(candidates.len());
        for (tab_id, url) in candidates {
            let (((width_pt, height_pt), scale), agent_driven, allow_extension_pages) = self
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .map_or((((800.0, 600.0), 2.0), false, false), |t| {
                    ((t.viewport_pt, t.scale), t.prompts.agent_driven, t.allow_extension_pages)
                });
            let msg = self.build_open_tab_msg(
                tab_id, url, width_pt, height_pt, scale, focused == Some(tab_id),
                ContextKind::Default, None, agent_driven, allow_extension_pages, None,
            );
            out.push((tab_id, msg));
        }
        out
    }
}

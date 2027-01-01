//! Tab lifecycle, navigation, pending-open queue flush, zoom, inspect, and site data commands.

use std::sync::PoisonError;

use crate::address::resolve_address;
use crate::installer::EngineStatus;
#[cfg(feature = "engine")]
use crate::machine::{EngineEffect, EngineEvent};
use crate::protocol::{ContextKind, HostMsg, PickedElement, PreviewSpec, RemoteScope};

use super::BrowserHost;

pub(super) struct ReadyTabOpen {
    pub(super) tab_id: u64,
    pub(super) url: String,
    pub(super) viewport_pt: (f32, f32),
    pub(super) scale: f32,
    pub(super) focused: bool,
    pub(super) context: ContextKind,
    pub(super) preview: Option<PreviewSpec>,
    pub(super) agent_driven: bool,
    pub(super) allow_extension_pages: bool,
    pub(super) zoom: f64,
    pub(super) emulate: Option<(crate::device::Device, f32)>,
}

impl BrowserHost {
    pub fn open_tab(&mut self, raw_url: &str) -> u64 {
        self.open_tab_with_context(raw_url, Vec::new(), ContextKind::Default, true, false)
    }

    pub fn open_tab_with_context(
        &mut self,
        raw_url: &str,
        file_roots: Vec<String>,
        context: ContextKind,
        from_address: bool,
        agent_driven: bool,
    ) -> u64 {
        let id = self.open_tab_full(raw_url, file_roots, context, from_address, agent_driven, false, None);
        self.bump_tabs_seq();
        id
    }

    pub fn focus_tab(&mut self, id: u64) -> bool {
        if !self.has_tab(id) {
            return false;
        }
        let changed = self.focused_tab != Some(id);
        if changed {
            if let Some(prev) = self.focused_tab {
                self.reset_zoom_wheel(prev);
            }
            self.clear_suppressed_keys();
            self.close_extension_popup_inner(true, false);
            self.rearm_tab_prompts(id);
            self.focused_tab = Some(id);
        }
        self.send(HostMsg::FocusTab { tab_id: id });
        changed
    }

    pub(super) fn detach_tab_tracking(&mut self, tab_id: u64) {
        self.tab_favicons.remove(&tab_id);
        self.visible_tabs.retain(|&x| x != tab_id);
        self.unthrottled_tabs.remove(&tab_id);
        self.retained_hidden.retain(|&x| x != tab_id);
    }

    pub fn close_tab(&mut self, id: u64) {
        self.reset_zoom_wheel(id);
        self.preview_chunk_budget.cancel_tab(id);
        self.detach_tab_tracking(id);
        self.close_dmabuf_pool(id);
        if let Some(pos) = self.tabs.iter().position(|t| t.id == id) {
            let removed = self.tabs.remove(pos);
            self.bump_tabs_seq();
            super::release_claimed_tab_id(id);
            removed.surface.clear();
            self.surfaces.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
            self.pending_opens.retain(|(tid, _)| *tid != id);
            self.on_tab_closed_extensions(id);
            self.cancel_download_save_requests(id);
            self.send(HostMsg::CloseTab { tab_id: id });
            if self.focused_tab == Some(id) {
                self.clear_suppressed_keys();
                self.focused_tab = if self.tabs.is_empty() {
                    None
                } else {
                    Some(self.tabs[pos.min(self.tabs.len() - 1)].id)
                };
                if let Some(next_id) = self.focused_tab
                    && self.tabs.iter().any(|t| t.id == next_id && t.has_engine_tab)
                {
                    self.send(HostMsg::FocusTab { tab_id: next_id });
                }
            }
            self.sync_has_tabs();
            if self.tabs.is_empty() && !self.keep_engine {
                self.shutdown_sidecar();
            }
        }
    }

    pub(crate) fn has_engine_tabs(&self) -> bool {
        self.tabs.iter().any(|t| t.has_engine_tab)
    }

    pub(crate) fn sync_has_tabs(&self) {
        #[cfg(feature = "engine")]
        self.lock_shared().step(EngineEvent::SetHasTabs(self.has_engine_tabs()));
    }

    pub(crate) fn clear_stale_fault_if_empty(&self) {
        #[cfg(feature = "engine")]
        if !self.has_engine_tabs() {
            self.clear_stale_fault();
        }
    }

    pub(crate) fn clear_stale_fault(&self) {
        #[cfg(feature = "engine")]
        {
            let (old_gen, effect) = {
                let mut s = self.lock_shared();
                let old_gen = s.generation;
                (old_gen, s.step(EngineEvent::ClearStaleFault))
            };
            if let EngineEffect::EndHung { kill_sidecar, sock, outbox } = effect {
                self.preview_chunk_budget.reset_generation(old_gen);
                if let Some(sidecar) = kill_sidecar {
                    crate::transport::kill_sidecar(sidecar);
                }
                if let Some(tx) = outbox {
                    tx.send(HostMsg::Shutdown).ok();
                }
                if let Some(sock) = sock.or_else(|| self.engine_socket().ok()) {
                    std::fs::remove_file(sock).ok();
                }
            }
        }
    }

    pub(crate) fn note_tab_confirmed(&self) {
        #[cfg(feature = "engine")]
        self.lock_shared().step(EngineEvent::TabConfirmed);
    }

    pub fn navigate(&mut self, tab_id: u64, raw_url: &str) {
        self.navigate_with_policy(tab_id, raw_url, true);
    }

    pub fn navigate_with_policy(&mut self, tab_id: u64, raw_url: &str, from_address: bool) {
        rune::marks::mark("browser.page.navigate");
        #[cfg(feature = "engine")]
        crate::transport::paint_event(crate::transport::PaintEvent::Navigate);
        let url = if from_address { resolve_address(raw_url) } else { crate::policy::with_scheme(raw_url) };
        let connected = self.is_connected();
        let ready = self.status() == EngineStatus::Ready;
        let engine_partitions = self.engine_partitions();
        let engine_remote_proxy = self.engine_remote_proxy();
        let loaded_ext = self.is_loaded_extension_url(&url) && (self.engine_extensions() || !connected);
        let had_engine_tabs = self.has_engine_tabs();
        let is_site = crate::site_zoom::site_of(&url).is_some();
        let want_zoom = if is_site && self.tabs.iter().any(|t| t.id == tab_id && !t.context.is_isolated()) {
            self.site_zoom.get(&url)
        } else {
            1.0
        };
        let remote_proxies = &self.remote_proxies;
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        let allow_ext =
            t.allow_extension_pages && !t.context.is_isolated() && !t.prompts.agent_driven && loaded_ext;
        if !allow_ext
            && let Some(why) = crate::policy::refusal(&url, &[])
        {
            t.fail_refusal(why.code());
            self.bump_tabs_seq();
            return;
        }
        // If this tab never opened in the engine (e.g. `RemoteServer` opened before proxy was live),
        // either promote it now that a valid proxy exists or keep failing closed (never infinite spin).
        type PromoteOpen = ((f32, f32), f32, ContextKind, bool, bool);
        let mut promote_open: Option<PromoteOpen> = None;
        if !t.has_engine_tab {
            if !t.context.resolve_cached_proxy(remote_proxies, false, false) {
                t.fail_refusal("browser.proxy.required");
                self.bump_tabs_seq();
                return;
            }
            if ready && !t.context.is_supported(engine_partitions, engine_remote_proxy) {
                t.fail_refusal("browser.partitions.unsupported");
                self.bump_tabs_seq();
                return;
            }
            t.has_engine_tab = true;
            if is_site && !t.context.is_isolated() {
                t.zoom = want_zoom;
            }
            crate::residency::step(&mut t.residency, crate::residency::ResidencyEvent::BeginWake);
            promote_open = Some((
                t.viewport_pt,
                t.scale,
                t.context.clone(),
                t.prompts.agent_driven,
                t.allow_extension_pages,
            ));
        } else if matches!(t.context, ContextKind::RemoteServer { proxy: None, .. }) {
            t.fail_refusal("browser.proxy.required");
            self.bump_tabs_seq();
            return;
        }
        let tab_isolated = t.context.is_isolated() || t.preview.is_some();
        t.refusal = None;
        if from_address || !t.prompts.agent_driven {
            t.prompts.on_user_nav();
        }
        if !connected {
            t.url.clone_from(&url);
            if t.url.capacity() > 4096 && t.url.len() < 512 {
                t.url.shrink_to(512);
            }
            if is_site && !t.context.is_isolated() {
                t.zoom = want_zoom;
            }
        }
        t.loading = true;
        self.bump_tabs_seq();
        if let Some(((width_pt, height_pt), scale, context, agent_driven, allow_ext_pages)) = promote_open {
            if !had_engine_tabs {
                self.clear_stale_fault();
            }
            let connected = self.is_connected();
            let status = self.status();
            let ready = status == EngineStatus::Ready;
            self.sync_has_tabs();
            if connected && (context.is_default() || ready) {
                let context_isolated = context.is_isolated();
                self.send_open_tab_with_ext(
                    tab_id,
                    url,
                    width_pt,
                    height_pt,
                    scale,
                    self.focused_tab == Some(tab_id),
                    Vec::new(),
                    context,
                    None,
                    agent_driven,
                    allow_ext_pages,
                    None,
                );
                if is_site && !context_isolated {
                    self.send(HostMsg::SetZoom { tab_id, factor: want_zoom });
                }
            } else if matches!(status, EngineStatus::Failed(_) | EngineStatus::Unsupported) {
                if let Some(t) = self.tab_mut(tab_id) {
                    t.loading = false;
                }
            } else {
                self.enqueue_pending_open(tab_id, url);
            }
            return;
        }
        if !connected && matches!(self.status(), EngineStatus::Failed(_) | EngineStatus::Unsupported) {
            self.pending_opens.retain(|(id, _)| *id != tab_id);
            if let Some(t) = self.tab_mut(tab_id) {
                t.loading = false;
            }
            return;
        }
        // If `tab_id` is still queued in `pending_opens` (e.g. `connected && !ready` for isolated
        // tabs), update the queued URL instead of sending `Navigate` ahead of `OpenTab`.
        if let Some((_, pending_url)) = self.pending_opens.iter_mut().find(|(id, _)| *id == tab_id) {
            *pending_url = url;
        } else if connected {
            if !tab_isolated && self.extensions.filter_gate.maybe_hold(tab_id, &url) {
                if let Some(t) = self.tab_mut(tab_id) {
                    t.url = url;
                    if is_site && !t.context.is_isolated() {
                        t.zoom = want_zoom;
                    }
                }
                return;
            }
            self.extensions.filter_gate.cancel_tab(tab_id);
            self.send(HostMsg::Navigate { tab_id, url });
        } else {
            self.enqueue_pending_open(tab_id, url);
        }
    }

    fn send_user_nav(&mut self, tab_id: u64, msg: HostMsg) {
        if let Some(t) = self.tab_mut(tab_id) {
            t.prompts.on_user_nav();
            self.bump_tabs_seq();
        }
        self.send(msg);
    }

    pub fn back(&mut self, tab_id: u64) {
        self.send_user_nav(tab_id, HostMsg::Back { tab_id });
    }

    pub fn forward(&mut self, tab_id: u64) {
        self.send_user_nav(tab_id, HostMsg::Forward { tab_id });
    }

    pub fn reload(&mut self, tab_id: u64) {
        self.send_user_nav(tab_id, HostMsg::Reload { tab_id, ignore_cache: false });
    }

    pub fn stop(&mut self, tab_id: u64) {
        if self.extensions.filter_gate.is_holding(tab_id) {
            self.extensions.filter_gate.cancel_tab(tab_id);
            if let Some(t) = self.tab_mut(tab_id) {
                t.loading = false;
                self.bump_tabs_seq();
            }
        }
        self.send(HostMsg::Stop { tab_id });
    }

    pub fn step_zoom(&mut self, tab_id: u64, dir: i32) {
        // Chromium's 17 zoom presets (`packages/gui-plugins/src/browser/chromium.ts:118, 144-150`).
        const STEPS: [f64; 17] = [
            0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
        ];
        let Some(cur) = self.tabs.iter().find(|t| t.id == tab_id).map(|t| t.zoom) else {
            return;
        };
        let z = if dir == 0 {
            1.0
        } else if dir > 0 {
            STEPS.into_iter().find(|&s| s > cur + 0.001).unwrap_or(cur)
        } else {
            STEPS.into_iter().rev().find(|&s| s < cur - 0.001).unwrap_or(cur)
        };
        self.apply_zoom(tab_id, z, dir == 0);
    }

    /// Sets an exact page zoom factor (`0.25..=5.0`) on `tab_id`. Isolated tabs
    /// (`ContextKind::Private`) never write to or sync through remembered `site_zoom`.
    pub fn set_zoom(&mut self, tab_id: u64, factor: f64) {
        if !factor.is_finite() {
            return;
        }
        self.apply_zoom(tab_id, factor.clamp(0.25, 5.0), false);
    }

    fn apply_zoom(&mut self, tab_id: u64, z: f64, force: bool) {
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        if !force && (z - t.zoom).abs() < 0.0005 {
            return;
        }
        t.zoom = z;
        let has_engine = t.has_engine_tab;
        let sync_site = if !t.context.is_isolated() {
            self.site_zoom.set(&t.url, t.zoom);
            crate::site_zoom::site_of(&t.url)
        } else {
            None
        };
        let mut synced_tabs = Vec::new();
        if let Some(site) = sync_site {
            for other in &mut self.tabs {
                if other.id != tab_id
                    && !other.context.is_isolated()
                    && crate::site_zoom::site_of(&other.url).as_deref() == Some(site.as_str())
                {
                    other.zoom = z;
                    if other.has_engine_tab {
                        synced_tabs.push(other.id);
                    }
                }
            }
        }
        self.bump_tabs_seq();
        if has_engine && !self.pending_opens.iter().any(|(id, _)| *id == tab_id) {
            self.send(HostMsg::SetZoom { tab_id, factor: z });
        }
        for other_id in synced_tabs {
            self.send(HostMsg::SetZoom { tab_id: other_id, factor: z });
        }
        if let Some(w) = &self.waker {
            w();
        }
    }

    pub fn toggle_inspect(&mut self, tab_id: u64) {
        let Some(t) = self.tab_mut(tab_id) else {
            return;
        };
        t.inspecting = !t.inspecting;
        let enabled = t.inspecting;
        self.bump_tabs_seq();
        self.send(HostMsg::SetInspect { tab_id, enabled });
    }

    pub fn highlight_node(&self, tab_id: u64, backend_node_id: Option<i64>) {
        self.send(HostMsg::HighlightNode { tab_id, backend_node_id });
    }

    /// Counts cookies for tab `tab_id`'s HTTP(S) destination without exposing cookie values.
    pub fn site_cookies(&mut self, tab_id: u64) -> Result<u64, String> {
        let url = self
            .tab(tab_id)
            .map(|t| t.url.clone())
            .ok_or_else(|| format!("No browser tab with tabID {tab_id}"))?;
        let request_id = self.alloc_request_id();
        if !self.engine_policy() || crate::policy::destination_origin(&url).is_none() {
            self.cdp_responses.insert(
                request_id,
                (self.cdp_barrier.popped, Ok(serde_json::json!({ "cookies": 0 }))),
            );
            return Ok(request_id);
        }
        self.send(HostMsg::SiteCookies { tab_id, request_id });
        Ok(request_id)
    }

    /// Deletes cookies and origin storage for tab `tab_id`'s HTTP(S) destination and reloads.
    pub fn clear_site(&mut self, tab_id: u64) -> Result<u64, String> {
        if !self.has_tab(tab_id) {
            return Err(format!("No browser tab with tabID {tab_id}"));
        }
        if !self.engine_policy() {
            return Err("Clearing site data requires an updated browser engine.".into());
        }
        let request_id = self.alloc_request_id();
        self.send(HostMsg::ClearSite { tab_id, request_id });
        Ok(request_id)
    }

    /// Whether the page picked an element since the last drain.
    pub fn has_picked(&self) -> bool {
        !self.picked.is_empty()
    }

    pub fn drain_picked_elements(&mut self) -> impl Iterator<Item = PickedElement> + '_ {
        self.picked.drain(..)
    }

    /// The engine went away with pages open: they open again in the next one, where they were.
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) fn requeue_tabs(&mut self) {
        let mut any = false;
        for t in &mut self.tabs {
            if t.has_engine_tab {
                t.refusal = None;
                t.engine_confirmed = false;
                t.loading = true;
                any = true;
                if !self.pending_opens.iter().any(|(id, _)| *id == t.id) {
                    self.pending_opens.push((t.id, t.url.clone()));
                }
            }
        }
        if any {
            self.bump_tabs_seq();
        }
    }

    pub(super) fn send_tab_zoom_and_emulation(
        &self,
        tab_id: u64,
        zoom: f64,
        emulate: Option<(crate::device::Device, f32)>,
    ) {
        self.send(HostMsg::SetZoom { tab_id, factor: zoom });
        if let Some((device, scale)) = emulate {
            self.send(HostMsg::Emulate { tab_id, device: Some(device), scale });
        }
    }

    pub(super) fn enqueue_pending_open(&mut self, tab_id: u64, url: String) {
        self.pending_opens.retain(|(id, _)| *id != tab_id);
        self.pending_opens.push((tab_id, url));
        self.ensure_connected();
    }

    pub(super) fn dispatch_ready_tab_open(&mut self, open: ReadyTabOpen) {
        self.send_open_tab_with_ext(
            open.tab_id,
            open.url,
            open.viewport_pt.0,
            open.viewport_pt.1,
            open.scale,
            open.focused,
            Vec::new(),
            open.context,
            open.preview,
            open.agent_driven,
            open.allow_extension_pages,
            None,
        );
        self.send_tab_zoom_and_emulation(open.tab_id, open.zoom, open.emulate);
        self.replay_tab_lifecycle(open.tab_id);
    }

    /// Sends the tabs that waited for the engine, as soon as it's connected: the engine opens
    /// them right after it says it's ready, without a turn of the app in between.
    pub(super) fn flush_pending_opens(&mut self) {
        let (ready, early) = {
            let mut shared = self.lock_shared();
            if !shared.is_connected() {
                return;
            }
            (shared.status() == EngineStatus::Ready, shared.take_early())
        };
        // Those the connect sent already (`transport::Link::opens`): one closed meanwhile closes;
        // one given another address or laid out at another size meanwhile gets them.
        let mut tabs_changed = false;
        for (&tab_id, (sent_url, sent_size)) in &early {
            let pending_url = self.pending_opens.iter().find(|(id, _)| *id == tab_id).map(|(_, u)| u.clone());
            let (size, zoom, nav_url, agent_driven, isolated) = {
                let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
                    self.send(HostMsg::CloseTab { tab_id });
                    continue;
                };
                tabs_changed = true;
                let size = (t.viewport_pt.0, t.viewport_pt.1, t.scale);
                t.sent_resize = Some(size);
                let held_same = self.extensions.filter_gate.held_url(tab_id) == pending_url.as_deref();
                let nav = match pending_url {
                    Some(url) if &url != sent_url && !held_same => {
                        if crate::policy::is_file_scheme(&url) {
                            t.fail_refusal(crate::policy::Refusal::Workspace.code());
                            None
                        } else {
                            Some(url)
                        }
                    }
                    _ => None,
                };
                (size, t.zoom, nav, t.prompts.agent_driven, t.context.is_isolated() || t.preview.is_some())
            };
            if agent_driven {
                self.send(HostMsg::SetAgentDriven { tab_id, agent_driven: true });
            }
            if size != *sent_size {
                self.send(HostMsg::Resize { tab_id, width_pt: size.0, height_pt: size.1, scale: size.2 });
            }
            self.send_tab_zoom_and_emulation(tab_id, zoom, None);
            if let Some(url) = nav_url {
                if !isolated && self.extensions.filter_gate.maybe_hold(tab_id, &url) {
                    continue;
                }
                self.send(HostMsg::Navigate { tab_id, url });
            }
        }
        let engine_partitions = self.engine_partitions();
        let engine_remote_proxy = self.engine_remote_proxy();
        let engine_preview = self.engine_preview();
        let engine_extensions = self.engine_extensions();
        let mut deferred = Vec::new();
        for (tab_id, url) in std::mem::take(&mut self.pending_opens)
            .into_iter()
            .filter(|(id, _)| !early.contains_key(id))
        {
            let is_ext_url = crate::policy::extension_origin(&url);
            let needs_ready = crate::policy::is_file_scheme(&url)
                || is_ext_url
                || self
                    .tabs
                    .iter()
                    .any(|t| t.id == tab_id && (!t.context.is_default() || t.preview_spec.is_some()));
            if needs_ready && !ready {
                deferred.push((tab_id, url));
                continue;
            }
            let focused = self.focused_tab == Some(tab_id);
            let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
                // Tab was closed before flush: never synthesize a `ContextKind::Default` open!
                continue;
            };
            tabs_changed = true;
            t.sent_resize = Some((t.viewport_pt.0, t.viewport_pt.1, t.scale));
            let mut skip_open = false;
            let (open_url, preview) = if let Some(spec) = t.preview_spec.clone() {
                if engine_preview {
                    ("about:blank".into(), Some(spec))
                } else {
                    match spec {
                        PreviewSpec::Local { document, .. } => self.unsupported_local_previews.push((tab_id, document)),
                        PreviewSpec::Remote { root, document, scope: RemoteScope::Document, .. } => {
                            // Files needs the absolute path, not a same-named workspace file.
                            self.unsupported_local_previews.push((tab_id, format!("{root}/{document}")));
                        }
                        _ => {}
                    }
                    t.abort_pending_open("browser.preview.unsupported");
                    skip_open = true;
                    ("about:blank".into(), None)
                }
            } else if !t.context.resolve_cached_proxy(&self.remote_proxies, false, false) {
                t.abort_pending_open("browser.proxy.required");
                skip_open = true;
                ("about:blank".into(), None)
            } else if !t.context.is_supported(engine_partitions, engine_remote_proxy) {
                t.abort_pending_open("browser.partitions.unsupported");
                skip_open = true;
                ("about:blank".into(), None)
            } else if crate::policy::is_file_scheme(&url) {
                t.abort_pending_open(crate::policy::Refusal::Workspace.code());
                skip_open = true;
                ("about:blank".into(), None)
            } else if is_ext_url && !engine_extensions {
                t.url = "about:blank".into();
                t.fail_refusal(crate::policy::Refusal::Web.code());
                ("about:blank".into(), None)
            } else {
                (url, None)
            };
            if skip_open {
                if t.residency.is_waking() {
                    crate::residency::step(
                        &mut t.residency,
                        crate::residency::ResidencyEvent::WakeFailed {
                            now: rune::time::Instant::now(),
                        },
                    );
                }
                continue;
            }
            t.has_engine_tab = true;
            let open = ReadyTabOpen {
                tab_id,
                url: open_url,
                viewport_pt: t.viewport_pt,
                scale: t.scale,
                focused,
                context: t.context.clone(),
                preview,
                agent_driven: t.prompts.agent_driven,
                allow_extension_pages: t.allow_extension_pages,
                zoom: t.zoom,
                emulate: t.device_emulation(),
            };
            self.dispatch_ready_tab_open(open);
        }
        if tabs_changed {
            self.bump_tabs_seq();
        }
        self.pending_opens = deferred;
        self.sync_has_tabs();
    }
}

//! Tier 2 CDP Freeze and Tier 3 Hibernate/Wake operations on [`BrowserHost`].

use rune::time::Instant;

use crate::extensions::PopupState;
use crate::installer::EngineStatus;
use crate::prompts::{PermissionScope, SiteSetting};
use crate::protocol::{ContextKind, HostMsg, PermissionKind, PreviewSpec};
use crate::residency::{ExtensionWakeRequest, HiddenSnapshot, ResidencyEvent, TabResidency, step};

use super::BrowserHost;
use super::navigation::ReadyTabOpen;

/// Persisted metadata for restoring a browser tab directly into `TabResidency::Hibernated`.
#[derive(Clone, Debug)]
pub struct RestoredTab {
    pub url: String,
    pub title: String,
    pub favicon: Option<String>,
    pub zoom: Option<f64>,
    pub context: ContextKind,
    pub agent_driven: bool,
}

pub(crate) fn same_origin_url(a: &str, b: &str) -> bool {
    let norm = |raw: &str| -> Option<String> {
        let mut origin = crate::policy::destination_origin(raw)?;
        if origin.starts_with("http://") && origin.ends_with(":80") {
            origin.truncate(origin.len() - 3);
        } else if origin.starts_with("https://") && origin.ends_with(":443") {
            origin.truncate(origin.len() - 4);
        }
        Some(origin)
    };
    norm(a).is_some_and(|oa| norm(b).as_deref() == Some(oa.as_str()))
}

impl BrowserHost {
    /// Whether the connected engine supports `FreezeTab`, `HibernateTab`, and `ExtensionWakeTab`.
    pub fn engine_tab_hibernation(&self) -> bool {
        self.caps.tab_hibernation()
    }

    /// Whether `tab_id` currently holds an active RPC unthrottle hold.
    pub fn is_tab_unthrottled(&self, tab_id: u64) -> bool {
        self.unthrottled_tabs.contains(&tab_id)
    }

    /// Whether `tab_id` holds an allowed `Notifications` grant (visit-scoped or persisted/session).
    pub fn tab_has_notification_grant(&self, tab_id: u64) -> bool {
        let Some(t) = self.tab(tab_id) else {
            return false;
        };
        let visit_allowed = t.prompts.visit_permissions.iter().any(|((_, kind), setting)| {
            *setting == SiteSetting::Allow && *kind == PermissionKind::Notifications
        });
        if visit_allowed {
            return true;
        }
        if !self.site_permissions.has_any_allowed(PermissionKind::Notifications) {
            return false;
        }
        let Some(origin) = crate::policy::destination_origin(&t.url) else {
            return false;
        };
        let scope = PermissionScope::from_context(&t.context);
        self.site_permissions
            .get_scoped(&scope, &origin, PermissionKind::Notifications)
            == Some(SiteSetting::Allow)
    }

    /// Whether an extension popup is currently open or opening anchored to `tab_id`.
    pub fn has_extension_popup_for(&self, tab_id: u64) -> bool {
        matches!(
            self.extensions.popup,
            PopupState::Open { about_tab: Some(tid), .. }
                | PopupState::AwaitingUrl { about_tab: Some(tid), .. }
                if tid == tab_id
        )
    }

    /// Whether any extension wake requests are queued for desktop to drain.
    pub fn has_pending_ext_wakes(&self) -> bool {
        !self.pending_ext_wakes.is_empty()
    }

    /// Drains extension wake requests emitted when an extension targeted a hibernated tab.
    pub fn drain_extension_wake_tabs(&mut self) -> impl Iterator<Item = ExtensionWakeRequest> + '_ {
        self.pending_ext_wakes.drain(..)
    }

    /// Initial residency for a newly added tab: `Active` if already visible/unthrottled,
    /// otherwise `Hidden { since: now }` so background-opened tabs enter the freeze timer
    /// even when `visible_tabs` does not change.
    pub(crate) fn initial_residency(&self, tab_id: u64) -> crate::residency::TabResidency {
        if self.visible_tabs.contains(&tab_id) || self.unthrottled_tabs.contains(&tab_id) {
            crate::residency::TabResidency::Active
        } else {
            crate::residency::TabResidency::Hidden {
                since: Instant::now(),
                snapshot: crate::residency::HiddenSnapshot::Dropped,
            }
        }
    }

    /// Synchronizes every tab's `TabResidency` against `visible_tabs` and `unthrottled_tabs`.
    pub(crate) fn sync_all_residency(&mut self, now: Instant) {
        let mut changed = false;
        let visible = &self.visible_tabs;
        let unthrottled = &self.unthrottled_tabs;
        for t in &mut self.tabs {
            let awake = visible.contains(&t.id) || unthrottled.contains(&t.id);
            let ev = if awake {
                ResidencyEvent::BecameAwake
            } else {
                ResidencyEvent::BecameHidden { now, retain_snapshot: self.retained_hidden.contains(&t.id) }
            };
            let prev = t.residency;
            step(&mut t.residency, ev);
            changed |= t.residency != prev;
        }
        if changed {
            self.bump_tabs_seq();
        }
    }

    /// Synchronizes one tab's `TabResidency` against `visible_tabs` and `unthrottled_tabs`.
    pub(crate) fn sync_tab_residency(&mut self, tab_id: u64, now: Instant) {
        let awake = self.visible_tabs.contains(&tab_id) || self.unthrottled_tabs.contains(&tab_id);
        let retain_snapshot = self.retained_hidden.contains(&tab_id);
        let mut changed = false;
        if let Some(t) = self.tab_mut(tab_id) {
            let ev = if awake {
                ResidencyEvent::BecameAwake
            } else {
                ResidencyEvent::BecameHidden { now, retain_snapshot }
            };
            let prev = t.residency;
            step(&mut t.residency, ev);
            changed = t.residency != prev;
        }
        if changed {
            self.bump_tabs_seq();
        }
    }

    /// Tier 2 CDP Freeze / Unfreeze for `tab_id`, gated on `Ready.tab_hibernation` and deduplicated
    /// via `BrowserTab::residency`. Returns `true` when a `HostMsg::FreezeTab` was sent.
    pub fn freeze_tab(&mut self, tab_id: u64, frozen: bool) -> bool {
        if !self.is_connected() || !self.caps.tab_hibernation() {
            return false;
        }
        let now = Instant::now();
        let send_freeze = if let Some(t) = self.tab_mut(tab_id) {
            if !t.has_engine_tab || !t.engine_confirmed {
                return false;
            }
            step(&mut t.residency, ResidencyEvent::SetFrozen { frozen, now }).send_freeze
        } else {
            return false;
        };
        if let Some(f) = send_freeze {
            if f {
                self.retained_hidden.retain(|&x| x != tab_id);
                if let Some(t) = self.tab(tab_id) {
                    t.surface.clear();
                }
                self.forget_dmabuf_pool(tab_id);
            }
            self.send(HostMsg::FreezeTab { tab_id, frozen: f });
            self.bump_tabs_seq();
            true
        } else {
            false
        }
    }

    /// Tier 3 hibernation: tears down `tab_id`'s backing CEF browser to reclaim its renderer
    /// process while preserving UI metadata, context, zoom, device emulation, downloads, and prompts.
    pub fn hibernate_tab(&mut self, tab_id: u64) -> bool {
        if !self.is_connected() || !self.caps.tab_hibernation() {
            return false;
        }
        if self.visible_tabs.contains(&tab_id) || self.unthrottled_tabs.contains(&tab_id) {
            return false;
        }
        let now = Instant::now();
        let Some(t) = self.tab_mut(tab_id) else {
            return false;
        };
        if !t.has_engine_tab || t.loading {
            return false;
        }
        if !step(&mut t.residency, ResidencyEvent::Hibernate { now }).send_hibernate {
            return false;
        }
        t.surface.clear();
        t.has_engine_tab = false;
        t.engine_confirmed = false;
        t.loading = false;
        t.audible = false;
        t.can_go_back = false;
        t.can_go_forward = false;
        t.sent_resize = None;
        t.scroll_cursor = Default::default();
        t.find.step(crate::find::FindEvent::DocumentChanged);
        t.compact_hibernated();
        self.tab_favicons.remove(&tab_id);
        if self.tab_favicons.is_empty() && self.tab_favicons.capacity() > 0 {
            self.tab_favicons.shrink_to_fit();
        }
        self.retained_hidden.retain(|&x| x != tab_id);
        self.forget_dmabuf_pool(tab_id);
        self.pending_opens.retain(|(tid, _)| *tid != tab_id);
        self.cancel_download_save_requests(tab_id);
        self.send(HostMsg::HibernateTab { tab_id });
        self.sync_has_tabs();
        self.bump_tabs_seq();
        true
    }

    /// Releases retained CPU frame buffers (`ByteFrame` or `Pixels`) and residual
    /// `SharedCpuSlots` on tabs that are already inactive without a Frame-0 snapshot
    /// (`Hidden { snapshot: Dropped }`, `Frozen`, or `Hibernated`), reclaiming late in-flight
    /// `CpuFrame`s and SHM allocations that raced a surface clear, then trims idle `BgraPool`
    /// and delta-history buffers only for remaining eligible inactive tabs (and `fallback_pool`
    /// only when no tab is active or waking).
    ///
    /// Leaves GPU-backed shared textures, visible/unthrottled tabs, and `HiddenSnapshot::Retained`
    /// Frame-0 snapshots untouched. Takes `&self` so callers never dirty `Tracked` wrappers.
    pub fn release_inactive_cpu_frames(&self) -> usize {
        let can_wake_hidden = !self.is_connected() || self.caps.tab_lifecycle();
        #[cfg(feature = "engine")]
        let shared_cpu_slots = self
            .cpu_slots
            .try_lock()
            .ok()
            .and_then(|guard| guard.clone());
        #[cfg(feature = "engine")]
        let mut inactive_ids = Vec::new();
        #[cfg(feature = "engine")]
        let mut any_active_tab = false;
        let mut released = 0usize;
        for t in &self.tabs {
            let is_awake =
                self.visible_tabs.contains(&t.id) || self.unthrottled_tabs.contains(&t.id);
            if is_awake || self.retained_hidden.contains(&t.id) {
                #[cfg(feature = "engine")]
                {
                    any_active_tab |= is_awake;
                }
                continue;
            }
            let eligible = match t.residency {
                TabResidency::Hibernated { .. } => true,
                TabResidency::Hidden {
                    snapshot: HiddenSnapshot::Dropped,
                    ..
                }
                | TabResidency::Frozen { .. } => can_wake_hidden,
                TabResidency::Active
                | TabResidency::Hidden {
                    snapshot: HiddenSnapshot::Retained,
                    ..
                }
                | TabResidency::Waking => false,
            };
            if !eligible {
                #[cfg(feature = "engine")]
                {
                    any_active_tab |=
                        matches!(t.residency, TabResidency::Active | TabResidency::Waking);
                }
                continue;
            }
            let frame_released = t.surface.release_cpu_frame();
            if frame_released {
                // Forget only the Linux dmabuf pool here; `forget_dmabuf_pool` calls blocking
                // `release_tab`, which clears `fallback_pool` even while active tabs paint.
                #[cfg(all(feature = "engine", target_os = "linux"))]
                if let Some(pools) = self
                    .dmabuf_pools
                    .try_lock()
                    .ok()
                    .and_then(|guard| guard.clone())
                {
                    pools.request(t.id, crate::dmabuf::PoolOp::Forget);
                }
                released += 1;
            }
            #[cfg(feature = "engine")]
            if let Some(shared) = shared_cpu_slots.as_ref() {
                if shared.try_release_tab(t.id) {
                    if !frame_released {
                        released += 1;
                    }
                } else {
                    inactive_ids.push(t.id);
                }
            }
        }
        #[cfg(feature = "engine")]
        if let Some(shared) = shared_cpu_slots
            && (!inactive_ids.is_empty() || !any_active_tab)
        {
            shared.trim_idle_pools(&inactive_ids, !any_active_tab);
        }
        released
    }

    /// Trims idle recycled `BgraPool` buffers and retained `DoubleBgra::history` rings across
    /// every non-unthrottled, non-waking tab owned by this host (including visible static tabs and
    /// `HiddenSnapshot::Retained` tabs), leaving `DoubleBgra::baseline` and displayed
    /// `NativeSurface` frames intact.
    ///
    /// Drains the shared base64 `fallback_pool` only when no tab on this host is active or waking
    /// (`visible_tabs`, `unthrottled_tabs`, `TabResidency::Active`, or `TabResidency::Waking`).
    /// Intended for `FullRest` sweeps after [`Self::release_inactive_cpu_frames`]. Strictly
    /// non-blocking (`try_lock`) with off-lock drops; takes `&self` so callers never dirty
    /// `Tracked` wrappers.
    pub fn trim_idle_cpu_pools(&self) {
        #[cfg(feature = "engine")]
        {
            let Some(shared) = self
                .cpu_slots
                .try_lock()
                .ok()
                .and_then(|guard| guard.clone())
            else {
                return;
            };
            let mut tab_ids = Vec::new();
            let mut any_active_tab = false;
            for t in &self.tabs {
                let is_unthrottled = self.unthrottled_tabs.contains(&t.id);
                let is_waking = t.residency.is_waking();
                if is_unthrottled || is_waking {
                    any_active_tab = true;
                    continue;
                }
                any_active_tab |=
                    self.visible_tabs.contains(&t.id) || t.residency == TabResidency::Active;
                tab_ids.push(t.id);
            }
            if !tab_ids.is_empty() || !any_active_tab {
                shared.trim_idle_pools(&tab_ids, !any_active_tab);
            }
        }
    }

    /// Tries to claim `preferred_id` process-wide for a restoring tab (Pass 1 of two-pass restore).
    pub fn try_claim_restored_tab_id(&mut self, preferred_id: u64) -> Option<u64> {
        if self.has_tab(preferred_id) {
            return None;
        }
        let claimed = super::claim_preferred_tab_id(preferred_id)?;
        self.next_tab_id = self.next_tab_id.max(claimed.saturating_add(1));
        Some(claimed)
    }

    /// Allocates a fresh collision-free tab ID for a restoring tab whose preferred ID collided
    /// (Pass 2 of two-pass restore, after all free preferred IDs in the batch are reserved).
    pub fn alloc_restored_tab_id(&mut self) -> u64 {
        self.alloc_tab_id()
    }

    /// Inserts a persisted web tab with an already-claimed `id` directly into
    /// `TabResidency::Hibernated` without spawning a backing CEF browser until woken.
    pub fn restore_hibernated_tab_with_id(&mut self, id: u64, init: RestoredTab) {
        let surface = self.alloc_tab_surface_with_id(id, crate::frame::TabSurface::new());
        let ((width_pt, height_pt), scale) = self.last_viewport;
        let initial_zoom = init
            .zoom
            .filter(|z| z.is_finite() && (0.25..=5.0).contains(z))
            .unwrap_or_else(|| if !init.context.is_isolated() { self.site_zoom.get(&init.url) } else { 1.0 });
        let mut tab = crate::preview::new_tab(id, init.url, surface, (width_pt, height_pt), scale, init.context);
        tab.title = init.title;
        tab.favicon = init.favicon;
        tab.zoom = initial_zoom;
        tab.loading = false;
        tab.has_engine_tab = false;
        tab.engine_confirmed = false;
        tab.prompts.agent_driven = init.agent_driven;
        if init.agent_driven {
            tab.prompts.driver = Some(crate::prompts::TabDriver::Agent);
        }
        tab.residency = crate::residency::TabResidency::Hibernated { since: Instant::now() };
        tab.compact_hibernated();
        self.tabs.push(tab);
        self.bump_tabs_seq();
    }

    /// Restores a single persisted web tab directly into `TabResidency::Hibernated`, claiming
    /// `preferred_id` when unclaimed or allocating a fresh collision-free ID.
    pub fn restore_hibernated_tab(&mut self, preferred_id: u64, init: RestoredTab) -> u64 {
        let id = self.try_claim_restored_tab_id(preferred_id).unwrap_or_else(|| self.alloc_restored_tab_id());
        self.restore_hibernated_tab_with_id(id, init);
        id
    }

    /// Hydrates a lazy-loaded favicon onto a restored tab if it has not yet received a live icon.
    pub fn set_hibernated_favicon(&mut self, tab_id: u64, favicon: String) -> bool {
        if !favicon.starts_with("data:image/") {
            return false;
        }
        let Some(t) = self.tab_mut(tab_id) else {
            return false;
        };
        if t.favicon.is_some() {
            return false;
        }
        t.favicon = Some(favicon);
        if t.residency.is_hibernated() {
            t.compact_hibernated();
        }
        self.bump_tabs_seq();
        true
    }

    /// Wakes a hibernated `tab_id` at its preserved URL and context.
    pub fn wake_tab(&mut self, tab_id: u64, focused: bool) -> bool {
        let Some((url, context)) = self.tab(tab_id).and_then(|t| {
            (t.residency.is_hibernated() && !t.has_engine_tab).then(|| (t.url.clone(), t.context.clone()))
        }) else {
            return false;
        };
        self.wake_tab_inner(tab_id, url, context, focused, false, None)
    }

    /// Wakes a hibernated preview `tab_id` at `display_url` and `spec`, preserving preview kind
    /// and rejecting non-hibernated or live-engine tabs so no duplicate engine tab is opened.
    pub fn wake_tab_to_preview(
        &mut self,
        tab_id: u64,
        display_url: &str,
        spec: PreviewSpec,
        focused: bool,
    ) -> bool {
        if !self.tab(tab_id).is_some_and(|t| {
            t.residency.is_hibernated()
                && !t.has_engine_tab
                && t.preview_spec.as_ref().is_some_and(|cur| cur.tag() == spec.tag())
        }) {
            return false;
        }
        let context = spec.context_kind(tab_id);
        self.wake_tab_inner(tab_id, display_url.to_owned(), context, focused, true, Some(spec))
    }

    /// Wakes a hibernated `tab_id` directly to `raw_url` in `context`.
    /// Rejects preview tabs and enforces `policy::refusal` before waking.
    pub fn wake_tab_to_url(&mut self, tab_id: u64, raw_url: &str, context: ContextKind, focused: bool) -> bool {
        let url = crate::policy::with_scheme(raw_url);
        let connected = self.is_connected();
        let loaded_ext = self.is_loaded_extension_url(&url) && (self.engine_extensions() || !connected);
        let Some(t) = self.tab_mut(tab_id) else {
            return false;
        };
        if !t.residency.is_hibernated() || t.has_engine_tab || t.preview_spec.is_some() {
            return false;
        }
        let allow_ext =
            t.allow_extension_pages && !context.is_isolated() && !t.prompts.agent_driven && loaded_ext;
        if !allow_ext
            && let Some(why) = crate::policy::refusal(&url, &[])
        {
            t.fail_refusal(why.code());
            self.bump_tabs_seq();
            return false;
        }
        self.wake_tab_inner(tab_id, url, context, focused, true, None)
    }

    fn wake_tab_inner(
        &mut self,
        tab_id: u64,
        url: String,
        mut context: ContextKind,
        focused: bool,
        update_url: bool,
        preview_spec: Option<PreviewSpec>,
    ) -> bool {
        // Refresh `RemoteServer` loopback proxy from live `remote_proxies` and fail closed if absent.
        if !context.resolve_cached_proxy(&self.remote_proxies, true, true) {
            if let Some(t) = self.tab_mut(tab_id) {
                t.fail_refusal("browser.proxy.required");
                self.bump_tabs_seq();
            }
            return false;
        }
        let ready = self.status() == EngineStatus::Ready;
        let has_preview = preview_spec.is_some() || self.tab(tab_id).is_some_and(|t| t.preview_spec.is_some());
        if ready && !context.is_supported(self.engine_partitions(), self.engine_remote_proxy()) {
            if let Some(t) = self.tab_mut(tab_id) {
                t.fail_refusal("browser.partitions.unsupported");
                self.bump_tabs_seq();
            }
            return false;
        }
        if has_preview && ready && !self.engine_preview() {
            if let Some(t) = self.tab_mut(tab_id) {
                t.fail_refusal("browser.preview.unsupported");
                self.bump_tabs_seq();
            }
            return false;
        }

        let had_engine_tabs = self.has_engine_tabs();
        let connected = self.is_connected();
        let is_ext_url = crate::policy::extension_origin(&url);
        let can_send_now = connected
            && ((context.is_default()
                && !has_preview
                && !is_ext_url
                && !crate::policy::is_file_scheme(&url))
                || ready);

        let Some(open) = self.tab_mut(tab_id).map(|t| {
            if update_url {
                if t.url != url && !same_origin_url(&t.url, &url) {
                    t.title.clear();
                    t.favicon = None;
                }
                t.url.clone_from(&url);
                if t.url.capacity() > 4096 && t.url.len() < 512 {
                    t.url.shrink_to(512);
                }
            }
            if let Some(spec) = preview_spec {
                t.preview = Some(spec.tag());
                t.preview_spec = Some(spec);
            }
            t.context.clone_from(&context);
            t.refusal = None;
            t.load_error = None;
            t.loading = true;
            t.has_engine_tab = true;
            t.engine_confirmed = false;
            step(&mut t.residency, ResidencyEvent::BeginWake);
            if can_send_now {
                t.sent_resize = Some((t.viewport_pt.0, t.viewport_pt.1, t.scale));
            }
            let preview = t.preview_spec.clone();
            ReadyTabOpen {
                tab_id,
                url: if preview.is_some() { "about:blank".to_owned() } else { url.clone() },
                viewport_pt: t.viewport_pt,
                scale: t.scale,
                focused,
                context,
                preview,
                agent_driven: t.prompts.agent_driven,
                allow_extension_pages: t.allow_extension_pages,
                zoom: t.zoom,
                emulate: t.device_emulation(),
            }
        }) else {
            return false;
        };
        self.bump_tabs_seq();

        if focused {
            self.focused_tab = Some(tab_id);
        }
        if !had_engine_tabs {
            self.clear_stale_fault();
        }
        self.sync_has_tabs();

        if can_send_now {
            self.dispatch_ready_tab_open(open);
        } else {
            self.enqueue_pending_open(tab_id, url);
        }
        true
    }
}

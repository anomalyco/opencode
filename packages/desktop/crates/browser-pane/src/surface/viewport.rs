//! Out-of-line UI-thread viewport reconciliation for browser surfaces.
//!
//! `on_layout_tx` and `on_drawn_layout_tx` dispatch immediately so continuous drags and
//! pointer/IME `surface_origin` mapping stay live, matching `dev` while skipping redundant mutable
//! borrows when already synced. Under `Feedback::Quiet`, Rune's `live_width` reflow writes
//! `Node::target` (`static_layout`), so `report_drawn` treats the move as layout feedback and
//! suppresses `on_drawn_layout_tx`. The `drawn_rect_into` fallback below stays active under
//! `Feedback::Quiet`: initial sizes (`sent_resize.is_none()`), disconnected updates, and origin-only
//! / sub-tolerance moves apply immediately, while subsequent engine resizes wait for
//! `(rect, scale, view_zoom)` to hold steady for [`SETTLE_DELAY`].

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rune::time::Instant;
use rune::Tx;

use crate::client::{BrowserHost, BrowserTab};
use crate::machine::EngineProbe;
use crate::protocol::HostMsg;

const MAX_VIEWPORT_HOSTS: usize = 32;
/// Quiet dwell time (~2 frames at 60 Hz) a changed `drawn_rect_into` must remain unchanged before
/// the `Feedback::Quiet` fallback dispatches `HostMsg::Resize` / `HostMsg::Emulate`.
const SETTLE_DELAY: Duration = Duration::from_millis(32);

type SettleKey = ([u32; 4], u32, u32);

#[inline]
fn f32_key(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

#[inline]
fn settle_key(rect: [f32; 4], scale: f32, view_zoom: f32) -> SettleKey {
    (rect.map(f32_key), f32_key(scale.max(1.0)), f32_key(view_zoom.max(0.01)))
}

#[derive(Clone, Copy, Default)]
enum DrawnSettle {
    #[default]
    Idle,
    Settling { key: SettleKey, due: Instant },
}

#[derive(Clone, Copy)]
struct UnsyncedDrawn {
    tab_id: u64,
    x: f32,
    y: f32,
    width_pt: f32,
    height_pt: f32,
    sc: f32,
    z: f32,
    debounce: bool,
}

struct DrawnEntry {
    live: rune::Live<[f32; 4]>,
    scale: f32,
    view_zoom: f32,
    sub: Option<Arc<rune::live::Subscription>>,
    settle: DrawnSettle,
}

#[derive(Clone, Copy)]
struct SyncedViewport {
    origin: (f32, f32),
    view_zoom: f32,
    viewport_pt: (f32, f32),
    scale: f32,
    sent_resize: Option<(f32, f32, f32)>,
    status_seq: u64,
    renderer_epoch: u64,
}

#[derive(Default)]
struct HostViewportState {
    /// Coalesced wake firing `BrowserHost::waker` on the first change while idle; stays pending
    /// while any visible tab is in `DrawnSettle::Settling` so intermediate spring frames do not
    /// trigger extra wakes.
    drawn_wake: Option<(usize, Arc<rune::live::Wake>)>,
    drawn_rects: HashMap<u64, DrawnEntry>,
    /// Last synced viewport snapshot per tab so `surface_el` (`read: None`) skips redundant `access(s)`.
    synced_viewports: HashMap<u64, SyncedViewport>,
    last_viewport: Option<((f32, f32), f32)>,
}

thread_local! {
    static SURFACE_VIEWPORTS: RefCell<VecDeque<(usize, HostViewportState)>> =
        const { RefCell::new(VecDeque::new()) };
}

fn with_host_viewport<R>(host_key: usize, f: impl FnOnce(Option<&HostViewportState>) -> R) -> R {
    SURFACE_VIEWPORTS.with_borrow(|entries| {
        f(entries.iter().find(|(k, _)| *k == host_key).map(|(_, st)| st))
    })
}

fn with_host_viewport_mut<R>(host_key: usize, f: impl FnOnce(&mut HostViewportState) -> R) -> R {
    SURFACE_VIEWPORTS.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().position(|(k, _)| *k == host_key) {
            return f(&mut entries[pos].1);
        }
        if entries.len() >= MAX_VIEWPORT_HOSTS {
            entries.pop_front();
        }
        entries.push_back((host_key, HostViewportState::default()));
        let last = entries.len() - 1;
        f(&mut entries[last].1)
    })
}

#[inline]
fn waker_addr(waker: &rune::Waker) -> usize {
    Arc::as_ptr(waker).cast::<()>().addr()
}

fn ensure_drawn_wake(st: &mut HostViewportState, waker: &rune::Waker) {
    let addr = waker_addr(waker);
    let wake = match &st.drawn_wake {
        Some((a, wake)) if *a == addr => Arc::clone(wake),
        _ => {
            let wake = rune::live::Wake::new(Arc::clone(waker));
            for entry in st.drawn_rects.values_mut() {
                if let Some(prev) = entry.sub.take() {
                    prev.active.store(false, Ordering::Release);
                }
            }
            st.drawn_wake = Some((addr, Arc::clone(&wake)));
            wake
        }
    };
    for entry in st.drawn_rects.values_mut() {
        if entry.sub.is_none() {
            entry.sub = Some(entry.live.source.subscribe(&wake));
        }
    }
}

fn rearm_wake_if_idle(st: &HostViewportState) {
    let any_settling = st.drawn_rects.values().any(|e| matches!(e.settle, DrawnSettle::Settling { .. }));
    if !any_settling && let Some((_, wake)) = &st.drawn_wake {
        let _ = wake.take_visible();
    }
}

#[derive(Clone, Copy)]
struct ViewportFields {
    origin: (f32, f32),
    view_zoom: f32,
    viewport_pt: (f32, f32),
    scale: f32,
    sent_resize: Option<(f32, f32, f32)>,
}

impl ViewportFields {
    #[inline]
    fn from_tab(t: &BrowserTab) -> Self {
        Self {
            origin: t.surface_origin,
            view_zoom: t.view_zoom,
            viewport_pt: t.viewport_pt,
            scale: t.scale,
            sent_resize: t.sent_resize,
        }
    }

    #[inline]
    fn should_debounce(self, connected: bool, width_pt: f32, height_pt: f32, sc: f32) -> bool {
        connected
            && self.sent_resize.is_some_and(|(pw, ph, ps)| {
                (pw - width_pt).abs() > 0.5 || (ph - height_pt).abs() > 0.5 || (ps - sc).abs() > 0.01
            })
    }
}

#[inline]
fn same_last_viewport(last: ((f32, f32), f32), width_pt: f32, height_pt: f32, sc: f32) -> bool {
    last.0.0.to_bits() == width_pt.to_bits()
        && last.0.1.to_bits() == height_pt.to_bits()
        && last.1.to_bits() == sc.to_bits()
}

#[inline]
fn viewport_fields_match(
    connected: bool,
    cur: ViewportFields,
    origin_zoom: ((f32, f32), f32),
    width_pt: f32,
    height_pt: f32,
    sc: f32,
) -> bool {
    let ((x, y), z) = origin_zoom;
    let origin_same = cur.origin.0.to_bits() == x.to_bits()
        && cur.origin.1.to_bits() == y.to_bits()
        && cur.view_zoom.to_bits() == z.to_bits();
    let vp_same = cur.viewport_pt.0.to_bits() == width_pt.to_bits()
        && cur.viewport_pt.1.to_bits() == height_pt.to_bits()
        && cur.scale.to_bits() == sc.to_bits();
    let needs_resize = connected
        && cur.sent_resize.is_none_or(|(pw, ph, ps)| {
            (pw - width_pt).abs() > 0.5 || (ph - height_pt).abs() > 0.5 || (ps - sc).abs() > 0.01
        });
    origin_same && vp_same && !needs_resize
}

#[allow(clippy::too_many_arguments)]
fn probe_cached_layout(
    host_key: usize,
    probe: &EngineProbe,
    tab_id: u64,
    check_last: bool,
    origin_zoom: ((f32, f32), f32),
    width_pt: f32,
    height_pt: f32,
    sc: f32,
) -> bool {
    let snap = probe.load();
    let epoch = probe.renderer_epoch();
    with_host_viewport(host_key, |st| {
        let Some(st) = st else { return false };
        let Some(sv) = st.synced_viewports.get(&tab_id) else { return false };
        if sv.status_seq != snap.status_seq || sv.renderer_epoch != epoch {
            return false;
        }
        let same_last = !check_last || st.last_viewport.is_some_and(|l| same_last_viewport(l, width_pt, height_pt, sc));
        let cur = ViewportFields {
            origin: sv.origin,
            view_zoom: sv.view_zoom,
            viewport_pt: sv.viewport_pt,
            scale: sv.scale,
            sent_resize: sv.sent_resize,
        };
        same_last && viewport_fields_match(snap.connected, cur, origin_zoom, width_pt, height_pt, sc)
    })
}

/// Handles `on_layout_tx` (`check_last = true`) and `on_drawn_layout_tx` (`check_last = false`)
/// immediately so continuous drags and pointer/IME `surface_origin` mapping stay live, matching
/// `dev` while skipping redundant mutable borrows when already synced. Syncing calls
/// `record_synced_viewport`, clearing any pending `DrawnSettle::Settling` fallback entry for the tab.
#[inline]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn on_surface_layout<S>(
    s: &mut S,
    host_key: usize,
    probe: Option<&EngineProbe>,
    read: Option<fn(&S) -> &BrowserHost>,
    access: fn(&mut S) -> &mut BrowserHost,
    sync_layout: Option<fn(&mut S, &mut dyn FnMut(&mut BrowserHost))>,
    target: (u64, f32, f32, bool),
    rect: [f32; 4],
    tx: &mut Tx,
) {
    let (tab_id, scale, z, check_last) = target;
    if let Some(l) = validate_surface_layout(scale, z, rect) {
        let host = read.map(|r| r(s));
        if !surface_layout_synced(host_key, probe, host, tab_id, check_last, l) {
            if let Some(with_host) = sync_layout {
                with_host(s, &mut |host: &mut BrowserHost| {
                    host.sync_tab_viewport(tab_id, l.origin_zoom, l.width_pt, l.height_pt, l.sc);
                });
            } else {
                access(s).sync_tab_viewport(tab_id, l.origin_zoom, l.width_pt, l.height_pt, l.sc);
            }
        }
    }
    tx.live_only();
}

#[derive(Clone, Copy)]
struct ValidLayout {
    origin_zoom: ((f32, f32), f32),
    width_pt: f32,
    height_pt: f32,
    sc: f32,
}

#[inline(never)]
fn validate_surface_layout(scale: f32, z: f32, rect: [f32; 4]) -> Option<ValidLayout> {
    let [x, y, w, h] = rect;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.5 && h > 0.5) {
        return None;
    }
    let (width_pt, height_pt, sc) = ((w * z).max(1.0), (h * z).max(1.0), scale.max(1.0));
    if !(width_pt.is_finite() && height_pt.is_finite() && sc.is_finite()) {
        return None;
    }
    Some(ValidLayout {
        origin_zoom: ((x, y), z),
        width_pt,
        height_pt,
        sc,
    })
}

#[inline(never)]
fn surface_layout_synced(
    host_key: usize,
    probe: Option<&EngineProbe>,
    host: Option<&BrowserHost>,
    tab_id: u64,
    check_last: bool,
    layout: ValidLayout,
) -> bool {
    let ValidLayout {
        origin_zoom,
        width_pt,
        height_pt,
        sc,
    } = layout;
    match host {
        Some(host) => {
            let same_last =
                !check_last || same_last_viewport(host.last_viewport, width_pt, height_pt, sc);
            let same_tab = host.tab(tab_id).is_none_or(|t| {
                viewport_fields_match(
                    host.is_connected(),
                    ViewportFields::from_tab(t),
                    origin_zoom,
                    width_pt,
                    height_pt,
                    sc,
                )
            });
            same_last && same_tab
        }
        None => probe.is_some_and(|p| {
            probe_cached_layout(
                host_key,
                p,
                tab_id,
                check_last,
                origin_zoom,
                width_pt,
                height_pt,
                sc,
            )
        }),
    }
}

impl BrowserHost {
    #[inline]
    pub(super) fn viewport_host_key(&self) -> usize {
        Arc::as_ptr(&self.shared).addr()
    }

    fn tab_alive_for_viewport(&self, tab_id: u64) -> bool {
        self.tabs.iter().any(|t| t.id == tab_id) || self.popup_tab_id() == Some(tab_id)
    }

    fn prune_stale_viewports(&self, st: &mut HostViewportState) {
        st.drawn_rects.retain(|&id, entry| {
            let alive = self.tab_alive_for_viewport(id);
            if !alive && let Some(sub) = &entry.sub {
                sub.active.store(false, Ordering::Release);
            }
            alive
        });
        st.synced_viewports.retain(|&id, _| self.tab_alive_for_viewport(id));
        if st.drawn_rects.is_empty() {
            st.drawn_wake = None;
        }
    }

    fn snapshot_synced_viewport(&self, tab_id: u64) -> Option<SyncedViewport> {
        let t = self.tab(tab_id)?;
        Some(SyncedViewport {
            origin: t.surface_origin,
            view_zoom: t.view_zoom,
            viewport_pt: t.viewport_pt,
            scale: t.scale,
            sent_resize: t.sent_resize,
            status_seq: self.shared_probe.status_seq(),
            renderer_epoch: self.shared_probe.renderer_epoch(),
        })
    }

    pub(super) fn record_synced_viewport(&self, tab_id: u64) {
        let sv = self.snapshot_synced_viewport(tab_id);
        let last_vp = self.last_viewport;
        with_host_viewport_mut(self.viewport_host_key(), |st| {
            st.last_viewport = Some(last_vp);
            if let Some(sv) = sv {
                st.synced_viewports.insert(tab_id, sv);
            }
            if let Some(entry) = st.drawn_rects.get_mut(&tab_id) {
                entry.settle = DrawnSettle::Idle;
            }
            rearm_wake_if_idle(st);
        });
    }

    fn drawn_wake_needs_sync(&self, st: &HostViewportState) -> bool {
        !st.drawn_rects.is_empty()
            && self.waker.as_ref().is_some_and(|waker| {
                st.drawn_wake.as_ref().is_none_or(|(a, _)| *a != waker_addr(waker))
                    || st.drawn_rects.values().any(|e| e.sub.is_none())
            })
    }

    pub(super) fn bind_surface_drawn_rect(&self, tab_id: u64, scale: f32, view_zoom: f32) -> rune::Live<[f32; 4]> {
        with_host_viewport_mut(self.viewport_host_key(), |st| {
            self.prune_stale_viewports(st);
            let live = match st.drawn_rects.get_mut(&tab_id) {
                Some(entry) => {
                    entry.scale = scale;
                    entry.view_zoom = view_zoom;
                    entry.live.clone()
                }
                None => {
                    let live = rune::Live::new([0.0; 4]);
                    st.drawn_rects.insert(
                        tab_id,
                        DrawnEntry {
                            live: live.clone(),
                            scale,
                            view_zoom,
                            sub: None,
                            settle: DrawnSettle::Idle,
                        },
                    );
                    live
                }
            };
            st.last_viewport = Some(self.last_viewport);
            if let Some(sv) = self.snapshot_synced_viewport(tab_id) {
                st.synced_viewports.insert(tab_id, sv);
            }
            if let Some(waker) = &self.waker {
                ensure_drawn_wake(st, waker);
            }
            live
        })
    }

    fn unsynced_drawn_rect(
        &self,
        tab_id: u64,
        raw: [f32; 4],
        scale: f32,
        view_zoom: f32,
    ) -> Option<UnsyncedDrawn> {
        let [x, y, w, h] = raw;
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.5 && h > 0.5) {
            return None;
        }
        let z = view_zoom.max(0.01);
        let (width_pt, height_pt, sc) = ((w * z).max(1.0), (h * z).max(1.0), scale.max(1.0));
        if !(width_pt.is_finite() && height_pt.is_finite() && sc.is_finite() && z.is_finite()) {
            return None;
        }
        let t = self.tab(tab_id)?;
        let cur = ViewportFields::from_tab(t);
        let connected = self.is_connected();
        if viewport_fields_match(connected, cur, ((x, y), z), width_pt, height_pt, sc) {
            return None;
        }
        let debounce = cur.should_debounce(connected, width_pt, height_pt, sc);
        Some(UnsyncedDrawn { tab_id, x, y, width_pt, height_pt, sc, z, debounce })
    }

    /// Updates only non-semantic viewport bookkeeping (`last_viewport`, `surface_origin`,
    /// `view_zoom`, `viewport_pt`, `scale`, `sent_resize`), sends `HostMsg::{Resize, Emulate}`,
    /// and updates TLS `SURFACE_VIEWPORTS`. Must never mutate tab lifecycle, popup, or prompt
    /// state because desktop callers absorb its `Tracked` bump.
    pub(super) fn sync_tab_viewport(
        &mut self,
        tab_id: u64,
        origin_zoom: ((f32, f32), f32),
        width_pt: f32,
        height_pt: f32,
        sc: f32,
    ) {
        self.last_viewport = ((width_pt, height_pt), sc);
        if self.apply_tab_viewport(tab_id, Some(origin_zoom), width_pt, height_pt, sc) {
            self.send(HostMsg::Resize { tab_id, width_pt, height_pt, scale: sc });
            if let Some(device) = self.tab(tab_id).and_then(|t| t.device.clone()) {
                // CEF receives ordinary surface-local input; the CDP metrics scale
                // maps the composited page to that surface's window points.
                let scale = device.fit([width_pt, height_pt]);
                self.send(HostMsg::Emulate { tab_id, device: Some(device), scale });
            }
        }
        self.record_synced_viewport(tab_id);
    }

    /// Evaluates visible tabs' quiet `drawn_rect_into` state, returning `(ready_now, earliest_due)`.
    /// A changed rect dwells in `Settling` for [`SETTLE_DELAY`] so intermediate spring frames do
    /// not dispatch `HostMsg::Resize` / `Emulate`.
    pub fn drawn_viewport_poll_or_wake(&self, now: Instant) -> (bool, Option<Instant>) {
        let host_key = self.viewport_host_key();
        let fast = with_host_viewport(host_key, |st| {
            let Some(st) = st else { return Some((false, None)) };
            if self.drawn_wake_needs_sync(st)
                || st.drawn_rects.keys().any(|&id| !self.tab_alive_for_viewport(id))
            {
                return None;
            }
            let mut needs_mut = false;
            let mut earliest: Option<Instant> = None;
            let mut ready = false;
            for (&tab_id, entry) in &st.drawn_rects {
                let visible = self.visible_tabs.contains(&tab_id);
                if !visible {
                    if !matches!(entry.settle, DrawnSettle::Idle) {
                        needs_mut = true;
                        break;
                    }
                    continue;
                }
                let raw = entry.live.get();
                let Some(unsynced) = self.unsynced_drawn_rect(tab_id, raw, entry.scale, entry.view_zoom) else {
                    if !matches!(entry.settle, DrawnSettle::Idle) {
                        needs_mut = true;
                        break;
                    }
                    continue;
                };
                if !unsynced.debounce {
                    ready = true;
                    continue;
                }
                let key = settle_key(raw, entry.scale, entry.view_zoom);
                match entry.settle {
                    DrawnSettle::Settling { key: prev, due } if prev == key => {
                        if now >= due {
                            ready = true;
                        } else {
                            earliest = Some(earliest.map_or(due, |e| e.min(due)));
                        }
                    }
                    _ => {
                        needs_mut = true;
                        break;
                    }
                }
            }
            if needs_mut {
                return None;
            }
            if !ready && earliest.is_none() && let Some((_, wake)) = &st.drawn_wake {
                let _ = wake.take_visible();
            }
            Some((ready, earliest))
        });
        if let Some(res) = fast {
            return res;
        }
        with_host_viewport_mut(host_key, |st| {
            self.prune_stale_viewports(st);
            if let Some(waker) = &self.waker && self.drawn_wake_needs_sync(st) {
                ensure_drawn_wake(st, waker);
            }
            let mut earliest: Option<Instant> = None;
            let mut ready = false;
            for (&tab_id, entry) in &mut st.drawn_rects {
                if !self.visible_tabs.contains(&tab_id) {
                    entry.settle = DrawnSettle::Idle;
                    continue;
                }
                let raw = entry.live.get();
                let Some(unsynced) = self.unsynced_drawn_rect(tab_id, raw, entry.scale, entry.view_zoom) else {
                    entry.settle = DrawnSettle::Idle;
                    continue;
                };
                if !unsynced.debounce {
                    ready = true;
                    continue;
                }
                let key = settle_key(raw, entry.scale, entry.view_zoom);
                match entry.settle {
                    DrawnSettle::Settling { key: prev, due } if prev == key => {
                        if now >= due {
                            ready = true;
                        } else {
                            earliest = Some(earliest.map_or(due, |e| e.min(due)));
                        }
                    }
                    _ => {
                        let due = now + SETTLE_DELAY;
                        entry.settle = DrawnSettle::Settling { key, due };
                        earliest = Some(earliest.map_or(due, |e| e.min(due)));
                    }
                }
            }
            if !ready && earliest.is_none() {
                rearm_wake_if_idle(st);
            }
            (ready, earliest)
        })
    }

    /// Earliest pending rest-dwell deadline among visible settling tabs (for `BrowserPollWake`).
    pub fn drawn_viewport_wake_at(&self) -> Option<Instant> {
        if self.visible_tabs.is_empty() {
            return None;
        }
        with_host_viewport(self.viewport_host_key(), |st| {
            let st = st.filter(|s| !s.drawn_rects.is_empty())?;
            st.drawn_rects
                .iter()
                .filter(|(id, _)| self.visible_tabs.contains(id))
                .filter_map(|(_, e)| match e.settle {
                    DrawnSettle::Settling { due, .. } => Some(due),
                    DrawnSettle::Idle => None,
                })
                .min()
        })
    }

    /// Applies any visible tab whose unsynced `drawn_rect_into` has rested through `SETTLE_DELAY`.
    pub fn reconcile_drawn_viewports(&mut self, now: Instant) -> bool {
        let host_key = self.viewport_host_key();
        let pending: Vec<_> = with_host_viewport_mut(host_key, |st| {
            self.prune_stale_viewports(st);
            let mut out = Vec::new();
            for (&tab_id, entry) in &mut st.drawn_rects {
                if !self.visible_tabs.contains(&tab_id) {
                    entry.settle = DrawnSettle::Idle;
                    continue;
                }
                let raw = entry.live.get();
                let Some(unsynced) = self.unsynced_drawn_rect(tab_id, raw, entry.scale, entry.view_zoom) else {
                    entry.settle = DrawnSettle::Idle;
                    continue;
                };
                if !unsynced.debounce {
                    out.push(unsynced);
                    continue;
                }
                let key = settle_key(raw, entry.scale, entry.view_zoom);
                match entry.settle {
                    DrawnSettle::Settling { key: prev, due } if prev == key && now >= due => {
                        out.push(unsynced);
                    }
                    DrawnSettle::Settling { key: prev, .. } if prev == key => {}
                    _ => {
                        entry.settle = DrawnSettle::Settling { key, due: now + SETTLE_DELAY };
                    }
                }
            }
            if out.is_empty() {
                rearm_wake_if_idle(st);
            }
            out
        });
        if pending.is_empty() {
            return false;
        }
        for u in pending {
            self.sync_tab_viewport(u.tab_id, ((u.x, u.y), u.z), u.width_pt, u.height_pt, u.sc);
        }
        true
    }
}
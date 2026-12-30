//! Real-pixel bottom-band luminance sampling with scroll-triggered CDP fallback, low-pass,
//! dwell and lock stabilization (`tone/stabilizer.rs`), and a smooth crossfade so Focus Mode's
//! floating HUD adapts to the actual browser content behind it.

use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::{Spring, Tracked, WakeKey};
#[cfg(not(target_arch = "wasm32"))]
use session_view::TimelineHost as _;

#[cfg(not(target_arch = "wasm32"))]
use super::FOCUS_MODE;
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use stabilizer::{StabilizeEffect, StabilizeEvent, ToneStabilizer};

#[cfg(not(target_arch = "wasm32"))]
mod stabilizer;

/// Detected luminance tone of the active browser tab behind the floating composer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageTone {
    #[default]
    Unknown,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Light,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Dark,
}

impl PageTone {
    pub const fn resolve_dark(self, fallback_app_dark: bool) -> bool {
        match self {
            Self::Light => false,
            Self::Dark => true,
            Self::Unknown => fallback_app_dark,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
const TONE_WAKE_KEY: WakeKey = WakeKey::new(0x6f63_5f66_6f63_746e);
#[cfg(not(target_arch = "wasm32"))]
const PENDING_POLL_SECS: f64 = 0.05;
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_MOMENTUM_SECS: f64 = 0.35;
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_REPROBE_SECS: f64 = 0.10;
#[cfg(not(target_arch = "wasm32"))]
const IDLE_REPROBE_SECS: f64 = 2.0;
#[cfg(not(target_arch = "wasm32"))]
const TIMEOUT_SECS: f64 = 3.0;
/// Critically damped glass crossfade; slow enough that a rare genuine flip reads as a fade.
#[cfg(not(target_arch = "wasm32"))]
const CROSSFADE_SECS: f32 = 0.30;
#[cfg(not(target_arch = "wasm32"))]
const TONE_CACHE_CAP: usize = 16;

#[cfg(not(target_arch = "wasm32"))]
const PROBE_JS: &str = "(()=>{const p=c=>{const m=c&&c.match(/rgba?\\(([\\d.]+),\\s*([\\d.]+),\\s*([\\d.]+)(?:,\\s*([\\d.]+))?\\)/);return m?[+m[1],+m[2],+m[3],m[4]==null?1:+m[4]]:null};const cm=new Map(),bg=e=>{if(!e)return null;if(cm.has(e))return cm.get(e);const v=p(getComputedStyle(e).backgroundColor);cm.set(e,v);return v};const at=(x,y)=>{for(const e of document.elementsFromPoint(x,y)){const g=bg(e);if(g&&g[3]>0.25)return g}for(const e of[document.body,document.documentElement]){const g=bg(e);if(g&&g[3]>0.25)return g}return[255,255,255,1]};const w=innerWidth||1,h=innerHeight||1,y0=Math.max(0,h-120),y1=Math.max(0,h-20);let s=0;for(let i=0;i<16;i++){const u=(0.5+0.7549*i)%1,v=(0.5+0.5698*i)%1;const[r,g,b]=at(w*(0.25+0.5*u),y0+(y1-y0)*v);s+=(0.2126*r+0.7152*g+0.0722*b)/255}return s/16})()";

/// Untracked probe lifecycle stored inside `RefCell` on [`super::FocusState`] so phase transitions,
/// sampling-tab changes, and scroll deadlines never invalidate `FOCUS_MODE`.
#[derive(Default)]
pub struct ToneProbe {
    #[cfg(not(target_arch = "wasm32"))]
    phase: ProbePhase,
    #[cfg(not(target_arch = "wasm32"))]
    stabilizer: ToneStabilizer,
    #[cfg(not(target_arch = "wasm32"))]
    armed_wake: Option<f64>,
    #[cfg(not(target_arch = "wasm32"))]
    cache: Vec<(u64, u64, PageTone)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ToneProbe {
    fn cache_get(&self, tab_id: u64, url_hash: u64) -> Option<PageTone> {
        self.cache
            .iter()
            .find_map(|&(tid, uh, tone)| (tid == tab_id && uh == url_hash).then_some(tone))
    }

    fn cache_put(&mut self, tab_id: u64, url_hash: u64, tone: PageTone) {
        if tone == PageTone::Unknown {
            return;
        }
        if let Some(entry) = self.cache.iter_mut().find(|(tid, uh, _)| *tid == tab_id && *uh == url_hash) {
            entry.2 = tone;
            return;
        }
        if self.cache.len() >= TONE_CACHE_CAP {
            self.cache.remove(0);
        }
        self.cache.push((tab_id, url_hash, tone));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum ScrollCadence {
    Quiet { seen_seq: u64 },
    Momentum { seen_seq: u64, until: f64 },
}

#[cfg(not(target_arch = "wasm32"))]
impl ScrollCadence {
    fn advance(self, seq: u64, now: f64) -> Self {
        let seen = match self {
            Self::Quiet { seen_seq } | Self::Momentum { seen_seq, .. } => seen_seq,
        };
        if seq != seen {
            return Self::Momentum { seen_seq: seq, until: now + SCROLL_MOMENTUM_SECS };
        }
        match self {
            Self::Momentum { seen_seq, until } if now < until => Self::Momentum { seen_seq, until },
            _ => Self::Quiet { seen_seq: seq },
        }
    }

    fn momentum(self, now: f64) -> bool {
        matches!(self, Self::Momentum { until, .. } if now < until)
    }

    fn interval(self, now: f64) -> f64 {
        match self {
            Self::Momentum { until, .. } if now < until => SCROLL_REPROBE_SECS,
            _ => IDLE_REPROBE_SECS,
        }
    }
}

/// Every non-`Idle` variant carries the exact `tab_id` that currently has pixel sampling enabled,
/// keeping `sampling_tab` and probe phase strictly in sync by construction.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ProbePhase {
    #[default]
    Idle,
    /// Sampling is enabled on `tab_id`; awaiting a pixel sample or initial CDP fallback seed.
    Ready {
        tab_id: u64,
        url_hash: u64,
        base: PageTone,
        scroll: ScrollCadence,
    },
    /// Driven by real-pixel [`browser_pane::BottomLuma`] readings; CDP fallback is idle.
    PixelDriven {
        tab_id: u64,
        url_hash: u64,
        generation: u32,
        scroll: ScrollCadence,
    },
    Pending {
        tab_id: u64,
        url_hash: u64,
        loading: bool,
        base: PageTone,
        req_id: u64,
        sent_at: f64,
        scroll: ScrollCadence,
    },
    Settled {
        tab_id: u64,
        url_hash: u64,
        loading: bool,
        at: f64,
        scroll: ScrollCadence,
    },
}

#[cfg(not(target_arch = "wasm32"))]
impl ProbePhase {
    fn tab_id(self) -> Option<u64> {
        match self {
            Self::Idle => None,
            Self::Ready { tab_id, .. }
            | Self::PixelDriven { tab_id, .. }
            | Self::Pending { tab_id, .. }
            | Self::Settled { tab_id, .. } => Some(tab_id),
        }
    }

    fn url_hash(self) -> Option<u64> {
        match self {
            Self::Idle => None,
            Self::Ready { url_hash, .. }
            | Self::PixelDriven { url_hash, .. }
            | Self::Pending { url_hash, .. }
            | Self::Settled { url_hash, .. } => Some(url_hash),
        }
    }

    fn scroll(self) -> Option<ScrollCadence> {
        match self {
            Self::Idle => None,
            Self::Ready { scroll, .. }
            | Self::PixelDriven { scroll, .. }
            | Self::Pending { scroll, .. }
            | Self::Settled { scroll, .. } => Some(scroll),
        }
    }

    fn hysteresis_base(self, fallback: PageTone) -> PageTone {
        match self {
            Self::Ready { base, .. } | Self::Pending { base, .. } => base,
            Self::Idle | Self::PixelDriven { .. } | Self::Settled { .. } => fallback,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_wake(armed: &mut Option<f64>, due: Option<f64>, tx: &mut Tx) {
    if *armed == due {
        return;
    }
    *armed = due;
    match due {
        Some(at) if at.is_finite() => tx.wake_at_key(TONE_WAKE_KEY, at),
        _ => tx.cancel_wake(TONE_WAKE_KEY),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn set_luma_sampling(s: &App, tab_id: u64, on: bool) {
    if let Some(tab) = Tracked::untracked(&s.workspace_panes.browser).host.tab(tab_id) {
        tab.surface.luma().set_enabled(on);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn min_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Whether a seed, tone flip, or lock release is awaiting its deadline (read strictly untracked so
/// tick-cadence fast exit never skips the one-shot `TONE_WAKE_KEY` wake).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn wake_active(s: &App) -> bool {
    s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| {
        st.tone_probe
            .try_borrow()
            .map_or(true, |p| p.stabilizer.awaits_deadline() || p.armed_wake.is_some())
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn commit_tone(
    s: &mut App,
    prev_tone: PageTone,
    next_tone: PageTone,
    cache_key: Option<(u64, u64)>,
    tx: &mut Tx,
) -> bool {
    if let Some((tab_id, url_hash)) = cache_key
        && next_tone != PageTone::Unknown
        && let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE)
    {
        st.tone_probe.borrow_mut().cache_put(tab_id, url_hash, next_tone);
    }
    if next_tone == prev_tone {
        return false;
    }
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    let st = s.kernel.slots.get_mut(&FOCUS_MODE);
    st.page_tone = next_tone;
    st.version = st.version.wrapping_add(1);
    if quiet {
        tx.instant();
    } else {
        tx.animated();
        tx.color_motion(Spring::new(CROSSFADE_SECS, 0.0));
    }
    true
}

/// Resets active probe phase (keeping the per-tab tone cache) and seeds `page_tone` immediately
/// when entering Focus Mode on a previously sampled `(tab_id, url_hash)`.
pub(super) fn on_enter(s: &mut App, tx: Option<&mut Tx>) {
    on_exit(s, tx);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let active = {
            let browser = Tracked::untracked(&s.workspace_panes.browser);
            live_browser_tab_info(s, &browser.host)
        };
        let cached = active.and_then(|(tab_id, url_hash, _)| {
            let st = s.kernel.slots.try_untracked(&FOCUS_MODE)?;
            let tone = st.tone_probe.borrow().cache_get(tab_id, url_hash)?;
            (st.page_tone != tone).then_some(tone)
        });
        if let Some(tone) = cached {
            let st = s.kernel.slots.get_mut(&FOCUS_MODE);
            st.page_tone = tone;
            st.version = st.version.wrapping_add(1);
        }
    }
}

/// Disables pixel sampling on any previously active Focus Mode tab and resets probe phase while
/// preserving the cached per-`(tab_id, url_hash)` tones across `Split ↔ Full` toggles.
pub(super) fn on_exit(s: &App, tx: Option<&mut Tx>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) else {
            return;
        };
        let (old_tab, had_wake) = {
            let mut probe = st.tone_probe.borrow_mut();
            let old = std::mem::take(&mut probe.phase).tab_id();
            let _ = probe.stabilizer.step(StabilizeEvent::Reset);
            let wake = probe.armed_wake.take().is_some();
            (old, wake)
        };
        if let Some(tab_id) = old_tab {
            set_luma_sampling(s, tab_id, false);
        }
        if had_wake && let Some(tx) = tx {
            tx.cancel_wake(TONE_WAKE_KEY);
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (s, tx);
}

/// Returns `true` when the active side panel shows a live non-blank browser page
/// (returns `false` on empty state, New Tab launcher, blank `about:blank`, Review, Files, Terminal).
pub(super) fn has_live_browser_page(s: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        live_browser_tab_info(s, &s.workspace_panes.browser.host).is_some()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn live_browser_tab_info(s: &App, host: &browser_pane::BrowserHost) -> Option<(u64, u64, bool)> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let pane = crate::panels::SessionPane::Side;
    let active_key = crate::panels::pane_shown_tab(s, pane)?;
    if let Some(sid) = s.panel_session_id()
        && crate::panels::shown_new_tab(s, sid, pane, Some(active_key.as_str())).is_some()
    {
        return None;
    }
    let id = active_key.strip_prefix("browser:")?.parse::<u64>().ok()?;
    let t = host.tab(id)?;
    let url = t.url.trim();
    if url.is_empty() || url.eq_ignore_ascii_case("about:blank") {
        return None;
    }
    let mut h = DefaultHasher::new();
    url.hash(&mut h);
    Some((id, h.finish(), t.loading))
}

#[cfg(not(target_arch = "wasm32"))]
fn write_probe(s: &App, phase: ProbePhase, stabilizer: ToneStabilizer, wake: Option<f64>, tx: &mut Tx) {
    if let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) {
        let mut probe = st.tone_probe.borrow_mut();
        probe.phase = phase;
        probe.stabilizer = stabilizer;
        sync_wake(&mut probe.armed_wake, wake, tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn commit_fx(s: &mut App, prev: PageTone, fx: StabilizeEffect, key: (u64, u64), tx: &mut Tx) -> bool {
    fx.commit.is_some_and(|next| commit_tone(s, prev, next, Some(key), tx))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    if !super::is_active_untracked(s) {
        on_exit(s, Some(tx));
        if s.kernel
            .slots
            .try_untracked(&FOCUS_MODE)
            .is_some_and(|st| st.page_tone != PageTone::Unknown)
        {
            let st = s.kernel.slots.get_mut(&FOCUS_MODE);
            st.page_tone = PageTone::Unknown;
            st.version = st.version.wrapping_add(1);
        }
        return false;
    }
    let Some((mut prev_tone, mut phase, mut stabilizer, armed_wake)) =
        s.kernel.slots.try_untracked(&FOCUS_MODE).map(|st| {
            let p = st.tone_probe.borrow();
            (st.page_tone, p.phase, p.stabilizer, p.armed_wake)
        })
    else {
        return false;
    };

    let active_tab = {
        let browser = Tracked::untracked(&s.workspace_panes.browser);
        live_browser_tab_info(s, &browser.host)
    };
    let Some((tab_id, url_hash, loading)) = active_tab else {
        if let Some(old_tab) = phase.tab_id() {
            set_luma_sampling(s, old_tab, false);
        }
        let has_stabilizer = !matches!(stabilizer, ToneStabilizer::Unseeded);
        if !matches!(phase, ProbePhase::Idle) || has_stabilizer || armed_wake.is_some() {
            write_probe(s, ProbePhase::Idle, ToneStabilizer::Unseeded, None, tx);
        }
        return commit_tone(s, prev_tone, PageTone::Unknown, None, tx);
    };

    let tab_switched = phase.tab_id() != Some(tab_id);
    let url_changed = !tab_switched && phase.url_hash().is_some_and(|uh| uh != url_hash);
    let cached = if tab_switched || url_changed {
        let _ = stabilizer.step(StabilizeEvent::Reset);
        s.kernel
            .slots
            .try_untracked(&FOCUS_MODE)
            .and_then(|st| st.tone_probe.borrow().cache_get(tab_id, url_hash))
    } else {
        None
    };

    let (pixel_sample, scroll_seq, has_ready_cdp) = {
        let browser = Tracked::untracked(&s.workspace_panes.browser);
        let Some(tab) = browser.host.tab(tab_id) else {
            return false;
        };
        let luma = tab.surface.luma();
        luma.set_scale(session_view::scroller::device_scale());
        if tab_switched {
            if let Some(old_tab) = phase.tab_id()
                && let Some(old) = browser.host.tab(old_tab)
            {
                old.surface.luma().set_enabled(false);
            }
            luma.set_enabled(true);
            phase = ProbePhase::Ready {
                tab_id,
                url_hash,
                base: cached.unwrap_or(PageTone::Unknown),
                scroll: ScrollCadence::Quiet { seen_seq: luma.scroll_seq() },
            };
        }
        (luma.read(), luma.scroll_seq(), browser.host.has_ready_cdp_responses())
    };

    // Fast path: real-pixel luminance from GPU/CPU frame delivery.
    if let Some((generation, luma)) = pixel_sample {
        let scroll = phase
            .scroll()
            .unwrap_or(ScrollCadence::Quiet { seen_seq: scroll_seq })
            .advance(scroll_seq, now);
        let scrolling = scroll.momentum(now);
        let next_phase = ProbePhase::PixelDriven { tab_id, url_hash, generation, scroll };
        if matches!(phase, ProbePhase::PixelDriven { tab_id: tid, generation: g, .. } if tid == tab_id && g == generation) {
            if url_changed {
                write_probe(s, next_phase, stabilizer, None, tx);
                return cached.is_some_and(|tone| commit_tone(s, prev_tone, tone, None, tx));
            }
            if !stabilizer.awaits_deadline() {
                if phase != next_phase {
                    write_probe(s, next_phase, stabilizer, armed_wake, tx);
                }
                return false;
            }
            let prev_stabilizer = stabilizer;
            let fx = stabilizer.step(StabilizeEvent::Tick { now, scrolling });
            if stabilizer != prev_stabilizer || armed_wake != fx.wake_at || phase != next_phase {
                write_probe(s, next_phase, stabilizer, fx.wake_at, tx);
            }
            return commit_fx(s, prev_tone, fx, (tab_id, url_hash), tx);
        }
        let seed_base = if tab_switched || url_changed {
            cached.unwrap_or(PageTone::Unknown)
        } else {
            phase.hysteresis_base(prev_tone)
        };
        let fx = stabilizer.step(StabilizeEvent::Sample { luma, seed_base, now, scrolling });
        write_probe(s, next_phase, stabilizer, fx.wake_at, tx);
        return commit_fx(s, prev_tone, fx, (tab_id, url_hash), tx);
    }

    let mut seeded = false;
    if let Some(tone) = cached
        && commit_tone(s, prev_tone, tone, None, tx)
    {
        prev_tone = tone;
        seeded = true;
    }

    // CDP fallback when no pixel sample has arrived yet (e.g. cached tab before next paint, or
    // GPU transport without CPU readback).
    let (scroll, next_base) = match phase {
        ProbePhase::Pending { tab_id: tid, url_hash: uh, loading: ld, base, req_id, sent_at, scroll } => {
            let scroll = scroll.advance(scroll_seq, now);
            if uh != url_hash || ld != loading {
                if has_ready_cdp {
                    let _ = s.workspace_panes.browser.host.take_cdp_response(req_id);
                }
                (scroll, if uh != url_hash { cached.unwrap_or(PageTone::Unknown) } else { base })
            } else if has_ready_cdp
                && let Some(res) = s.workspace_panes.browser.host.take_cdp_response(req_id)
            {
                let sampled = res
                    .ok()
                    .and_then(|v| v.get("result")?.get("value")?.as_f64())
                    .map(|v| v as f32)
                    .filter(|v| v.is_finite());
                let fx = match sampled {
                    Some(luma) => {
                        stabilizer.step(StabilizeEvent::Sample { luma, seed_base: base, now, scrolling: scroll.momentum(now) })
                    }
                    None => stabilizer.step(StabilizeEvent::Tick { now, scrolling: scroll.momentum(now) }),
                };
                write_probe(
                    s,
                    ProbePhase::Settled { tab_id: tid, url_hash: uh, loading: ld, at: now, scroll },
                    stabilizer,
                    min_opt(fx.wake_at, Some(now + scroll.interval(now))),
                    tx,
                );
                return commit_fx(s, prev_tone, fx, (tid, uh), tx) || seeded;
            } else if now - sent_at < TIMEOUT_SECS {
                let fx = stabilizer.step(StabilizeEvent::Tick { now, scrolling: scroll.momentum(now) });
                let due = match armed_wake {
                    Some(at) if at > now && at <= now + PENDING_POLL_SECS + 0.001 => at,
                    _ => now + PENDING_POLL_SECS,
                };
                write_probe(
                    s,
                    ProbePhase::Pending { tab_id: tid, url_hash: uh, loading: ld, base, req_id, sent_at, scroll },
                    stabilizer,
                    min_opt(fx.wake_at, Some(due)),
                    tx,
                );
                return commit_fx(s, prev_tone, fx, (tid, uh), tx) || seeded;
            } else {
                (scroll, base)
            }
        }
        ProbePhase::Settled { tab_id: tid, url_hash: uh, loading: ld, at, scroll } => {
            let scroll = scroll.advance(scroll_seq, now);
            let interval = scroll.interval(now);
            let due_now = tid != tab_id || uh != url_hash || ld != loading || now - at >= interval;
            if !due_now {
                let fx = stabilizer.step(StabilizeEvent::Tick { now, scrolling: scroll.momentum(now) });
                write_probe(
                    s,
                    ProbePhase::Settled { tab_id: tid, url_hash: uh, loading: ld, at, scroll },
                    stabilizer,
                    min_opt(fx.wake_at, Some(at + interval)),
                    tx,
                );
                return commit_fx(s, prev_tone, fx, (tid, uh), tx) || seeded;
            }
            let next_base = if tid != tab_id || uh != url_hash {
                cached.unwrap_or(PageTone::Unknown)
            } else {
                prev_tone
            };
            (scroll, next_base)
        }
        ProbePhase::Ready { url_hash: uh, base, scroll, .. } => {
            let next_base = if uh != url_hash { cached.unwrap_or(PageTone::Unknown) } else { base };
            (scroll.advance(scroll_seq, now), next_base)
        }
        ProbePhase::Idle | ProbePhase::PixelDriven { .. } => {
            (ScrollCadence::Quiet { seen_seq: scroll_seq }, PageTone::Unknown)
        }
    };

    let tick_fx = stabilizer.step(StabilizeEvent::Tick { now, scrolling: scroll.momentum(now) });
    let params = serde_json::json!({
        "expression": PROBE_JS,
        "returnByValue": true,
        "awaitPromise": false,
    });
    match s.workspace_panes.browser.host.send_cdp(tab_id, "Runtime.evaluate", params, None) {
        Ok(req_id) => {
            write_probe(
                s,
                ProbePhase::Pending { tab_id, url_hash, loading, base: next_base, req_id, sent_at: now, scroll },
                stabilizer,
                min_opt(tick_fx.wake_at, Some(now + PENDING_POLL_SECS)),
                tx,
            );
        }
        Err(_) => {
            write_probe(
                s,
                ProbePhase::Settled { tab_id, url_hash, loading, at: now, scroll },
                stabilizer,
                min_opt(tick_fx.wake_at, Some(now + scroll.interval(now))),
                tx,
            );
        }
    }
    commit_fx(s, prev_tone, tick_fx, (tab_id, url_hash), tx) || seeded
}

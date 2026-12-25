//! Lightweight CDP background-luminance probe so Focus Mode's floating HUD adapts to the
//! actual browser page content behind the composer rather than the app's own theme setting.

use rune::{Tx, WakeKey};

use super::FOCUS_MODE;
use crate::App;

/// Detected luminance tone of the active browser tab behind the floating composer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageTone {
    #[default]
    Unknown,
    Light,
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
const REPROBE_SECS: f64 = 1.5;
#[cfg(not(target_arch = "wasm32"))]
const TIMEOUT_SECS: f64 = 3.0;

#[cfg(not(target_arch = "wasm32"))]
const PROBE_JS: &str = "(()=>{const p=c=>{const m=c&&c.match(/rgba?\\(([\\d.]+),\\s*([\\d.]+),\\s*([\\d.]+)(?:,\\s*([\\d.]+))?\\)/);return m?[+m[1],+m[2],+m[3],m[4]==null?1:+m[4]]:null};const at=(x,y)=>{for(const e of document.elementsFromPoint(x,y)){const g=p(getComputedStyle(e).backgroundColor);if(g&&g[3]>0.25)return g}for(const e of[document.body,document.documentElement]){const g=e&&p(getComputedStyle(e).backgroundColor);if(g&&g[3]>0.25)return g}return[255,255,255,1]};const w=innerWidth||1,h=innerHeight||1,y=Math.max(0,h-72);let s=0;for(const f of[0.25,0.4,0.5,0.6,0.75]){const[r,g,b]=at(w*f,y);s+=(0.2126*r+0.7152*g+0.0722*b)/255}return s/5<0.45})()";

/// Explicit probe lifecycle stored inside [`super::FocusState`].
#[derive(Default)]
pub struct ToneProbe {
    #[cfg(not(target_arch = "wasm32"))]
    phase: ProbePhase,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum ProbePhase {
    #[default]
    Idle,
    Pending {
        tab_id: u64,
        url_hash: u64,
        loading: bool,
        req_id: u64,
        sent_at: f64,
    },
    Settled {
        tab_id: u64,
        url_hash: u64,
        loading: bool,
        at: f64,
    },
}

impl ToneProbe {
    pub fn reset(&mut self, _tx: Option<&mut Tx>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.phase = ProbePhase::Idle;
            if let Some(tx) = _tx {
                tx.cancel_wake(TONE_WAKE_KEY);
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn poll(_s: &mut App, _now: f64, _tx: &mut Tx) -> bool {
    false
}

/// Returns the active side browser tab ID only when a non-blank browser page is actually shown
/// (returns `None` on empty state, New Tab launcher, blank `about:blank`, Review, Files, Terminal).
pub(super) fn has_live_browser_page(s: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        live_browser_tab_info(s).is_some()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn live_browser_tab_info(s: &App) -> Option<(u64, u64, bool)> {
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
    let t = s.workspace_panes.browser.host.tab(id)?;
    let url = t.url.trim();
    if url.is_empty() || url.eq_ignore_ascii_case("about:blank") {
        return None;
    }
    let mut h = DefaultHasher::new();
    url.hash(&mut h);
    Some((id, h.finish(), t.loading))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let (wants_probe, prev_tone) = match s.kernel.slots.try_untracked(&FOCUS_MODE) {
        Some(st) => (st.is_active(), st.page_tone),
        None => return false,
    };
    if !wants_probe {
        return false;
    }

    // Drain any in-flight CDP response first.
    let pending = match s.kernel.slots.try_untracked(&FOCUS_MODE) {
        Some(st) => match st.tone_probe.phase {
            ProbePhase::Pending { tab_id, url_hash, loading, req_id, sent_at } => {
                Some((tab_id, url_hash, loading, req_id, sent_at))
            }
            _ => None,
        },
        None => None,
    };
    let mut changed = false;
    if let Some((tab_id, url_hash, loading, req_id, sent_at)) = pending {
        if let Some(res) = s.workspace_panes.browser.host.take_cdp_response(req_id) {
            let next_tone = res
                .ok()
                .and_then(|v| v.get("result")?.get("value")?.as_bool())
                .map_or(prev_tone, |dark| if dark { PageTone::Dark } else { PageTone::Light });
            let st = s.kernel.slots.get_mut(&FOCUS_MODE);
            st.tone_probe.phase = ProbePhase::Settled { tab_id, url_hash, loading, at: now };
            if st.page_tone != next_tone {
                st.page_tone = next_tone;
                st.version = st.version.wrapping_add(1);
                changed = true;
            }
            tx.wake_at_key(TONE_WAKE_KEY, now + REPROBE_SECS);
            return changed;
        }
        if now - sent_at < TIMEOUT_SECS {
            return false;
        }
        s.kernel.slots.get_mut(&FOCUS_MODE).tone_probe.phase = ProbePhase::Idle;
    }

    // Check active side tab; if not a live non-blank browser page (e.g. empty/new-tab/review/terminal),
    // reset to Unknown so the HUD follows the app's own theme (`p.dark`).
    let active_tab = live_browser_tab_info(s);

    let Some((tab_id, url_hash, loading)) = active_tab else {
        if prev_tone != PageTone::Unknown {
            let st = s.kernel.slots.get_mut(&FOCUS_MODE);
            st.page_tone = PageTone::Unknown;
            st.tone_probe.reset(Some(tx));
            st.version = st.version.wrapping_add(1);
            return true;
        }
        return false;
    };

    let should_send = match s.kernel.slots.try_untracked(&FOCUS_MODE) {
        Some(st) => match st.tone_probe.phase {
            ProbePhase::Idle => true,
            ProbePhase::Settled { tab_id: tid, url_hash: uh, loading: ld, at } => {
                tid != tab_id || uh != url_hash || ld != loading || now - at >= REPROBE_SECS
            }
            ProbePhase::Pending { .. } => false,
        },
        None => false,
    };
    if !should_send {
        return false;
    }

    let params = serde_json::json!({
        "expression": PROBE_JS,
        "returnByValue": true,
        "awaitPromise": false,
    });
    match s.workspace_panes.browser.host.send_cdp(tab_id, "Runtime.evaluate", params, None) {
        Ok(req_id) => {
            s.kernel.slots.get_mut(&FOCUS_MODE).tone_probe.phase = ProbePhase::Pending {
                tab_id,
                url_hash,
                loading,
                req_id,
                sent_at: now,
            };
        }
        Err(_) => {
            s.kernel.slots.get_mut(&FOCUS_MODE).tone_probe.phase = ProbePhase::Settled {
                tab_id,
                url_hash,
                loading,
                at: now,
            };
            tx.wake_at_key(TONE_WAKE_KEY, now + REPROBE_SECS);
        }
    }
    changed
}

//! Wake-timer gating, key filtering, and visible `LazyView` placeholder/failure chrome for the
//! split `wasm32` `switcher` chunk (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_i18n::t;
use rune::lazy::LazyError;
use rune::split::SplitError;
use rune::{El, Key, KeyEvent, Tx, col, row, text};
use rune_kit::ButtonVariant;
use session_view::palette::Pal;

use super::lazy::request_load;
use super::{SWITCHER_SPLIT, Target, dismiss};
use crate::palette::kit;
use crate::surfaces::split::{reload_browser_page, skeleton_bar, toast_load_failure};
use crate::{App, widgets};

#[derive(Default)]
pub(super) struct WakeGate {
    next_gen: AtomicU64,
    armed_gen: AtomicU64,
    bits: AtomicU64,
}

impl WakeGate {
    fn arm(&self, bits: u64) -> Option<u64> {
        if self.armed_gen.load(Ordering::Acquire) != 0 && self.bits.load(Ordering::Acquire) == bits {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }

    pub(super) fn disarm(&self) {
        self.armed_gen.store(0, Ordering::Release);
    }

    fn take_fired(&self, id: u64) -> bool {
        self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

pub(super) fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT) else { return };
    let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else {
        st.lazy.wake_gate.disarm();
        return;
    };
    let (Some(window), Some(schedule)) = (web_sys::window(), st.lazy.schedule_poll.clone()) else { return };
    let Some(id) = st.lazy.wake_gate.arm(due.to_bits()) else { return };
    let gate = Arc::clone(&st.lazy.wake_gate);
    let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
    let mut scheduled = false;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
            && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
            && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
        {
            scheduled = true;
            return;
        }
        drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
    });
    if !scheduled {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        drop(wasm_bindgen_futures::JsFuture::from(promise).await);
        if gate.take_fired(id) {
            schedule();
        }
    });
}

pub(super) fn consumes_pending_key(ev: &KeyEvent, tx: &Tx) -> bool {
    let on_btn = matches!(tx.focused(), Some("switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"));
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    match &ev.key {
        Key::Enter => !(ev.mods.alt || ev.mods.logo) && !(on_btn && plain && !ev.mods.shift),
        Key::Text(txt) => plain && !(on_btn && txt == " ") && txt.chars().any(|c| !c.is_control()),
        _ => false,
    }
}

pub(super) fn skeleton(p: &Pal, heading: Option<&str>) -> El {
    let mut box_el = col().key("switcher-split-skeleton").w_full().padding(20.0).gap(12.0);
    if let Some(title) = heading {
        box_el = box_el.child(text(title.to_owned()).font(widgets::BODY_MED).color(p.text).truncate().w_full());
    }
    box_el
        .child(skeleton_bar(p, 220.0, 14.0, 0.85))
        .child(skeleton_bar(p, 280.0, 12.0, 0.6))
        .child(skeleton_bar(p, 240.0, 12.0, 0.5))
        .child(skeleton_bar(p, 260.0, 12.0, 0.45))
        .child(skeleton_bar(p, 190.0, 12.0, 0.4))
}

pub(super) fn failed(p: &Pal, target: Target, noun: &'static str, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load {noun}") };
    let detail = if stale {
        format!("Reload the page to open {noun} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() {
                    toast_load_failure(s, noun, true);
                }
            })
            .build(k)
            .key("switcher-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                request_load(s, true, true, Some(tx));
            })
            .build(k)
            .key("switcher-split-retry")
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(move |s: &mut App, tx: &mut Tx| dismiss(s, tx, target))
        .build(k)
        .key("switcher-split-close");
    col().key("switcher-split-failed").w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
}

//! Wake-timer gating, key filtering, and visible `LazyView` placeholder/failure chrome for the
//! split `wasm32` `switcher` chunk (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use opencode_i18n::t;
use rune::lazy::LazyError;
use rune::split::SplitError;
use rune::{El, Key, KeyEvent, Tx, col, row, text};
use rune_kit::ButtonVariant;
use session_view::palette::Pal;

use super::lazy::request_load;
use super::{SWITCHER_SPLIT, Target, dismiss};
use crate::palette::kit;
use crate::surfaces::split::{arm_deadline, reload_browser_page, skeleton_bar, toast_load_failure};
use crate::{App, widgets};

pub(super) fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT) else { return };
    let Some(schedule) = st.lazy.schedule_poll.as_ref() else {
        st.lazy.wake_gate.disarm();
        return;
    };
    arm_deadline(&st.lazy.wake_gate, schedule, st.slot.next_wake_at(), now);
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

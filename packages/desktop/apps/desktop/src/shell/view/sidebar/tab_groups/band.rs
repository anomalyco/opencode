//! Quantized viewport-band windowing and logical focus-neighbor retention for `tab_groups::list`.

use super::*;
use crate::tabs::groups::{self as tg, Group, Kind};

pub(super) const HEAD_H: f32 = 26.0;
pub(super) const ROW_H: f32 = 28.0;
pub(super) const ROW_GAP: f32 = 2.0;
pub(super) const PITCH: f32 = ROW_H + ROW_GAP;
pub(super) const GROUP_MT: f32 = 4.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusSlot {
    Header(usize),
    Tab(usize),
}

pub(super) struct BandCtx<'a> {
    pub(super) band: Option<(f32, f32)>,
    kept_tabs: Vec<usize>,
    focused_key: Option<String>,
    previewed: Option<&'a str>,
    menus: &'a crate::session_menu::Menus,
}

impl<'a> BandCtx<'a> {
    pub(super) fn new(
        s: &'a App,
        groups: &[Group],
        st: &tg::TabGroupsState,
        current_tab: Option<&str>,
    ) -> Self {
        let total_visible_tabs: usize = groups.iter().map(|g| g.visible.len()).sum();
        let band = (!st.drag.active() && total_visible_tabs > rune_kit::shell::BAND_PAST)
            .then(visible_band);
        let layout = s.kernel.slots.untracked(&tg::LAYOUT);
        layout.banded.set(band.is_some());
        let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
        if band.is_none() {
            return Self {
                band: None,
                kept_tabs: Vec::new(),
                focused_key: None,
                previewed: None,
                menus,
            };
        }
        let _ = s.kernel.slots.get(&tg::BAND_FOCUS);
        let previewed = s.previewed_tab();
        let focused_key = layout.focused_key.borrow().clone();
        let kept_tabs = compute_kept_tabs(s, groups, st, current_tab, focused_key.as_deref(), menus);
        Self { band, kept_tabs, focused_key, previewed, menus }
    }

    pub(super) fn keep_tab(&self, tab: &crate::tabs::Tab, idx: usize, current_tab: Option<&str>) -> bool {
        let uid = tab.uid_str();
        self.kept_tabs.contains(&idx)
            || current_tab == Some(uid)
            || self.focused_key.as_deref() == Some(uid)
            || self.previewed == Some(uid)
            || self.menus.on.as_ref().is_some_and(|m| m.id == tab.id && m.server == tab.server)
            || self.menus.renaming().is_some_and(|r| r.id == tab.id && r.server == tab.server)
    }
}

/// Computes the tab indices that must remain mounted across band boundaries so keyboard
/// navigation (`Tab`, `Shift+Tab`, arrows) from any focused, active, first, last, or renaming
/// logical item never skips an intervening logical row.
fn compute_kept_tabs(
    s: &App,
    groups: &[Group],
    st: &tg::TabGroupsState,
    current_tab: Option<&str>,
    focused_key: Option<&str>,
    menus: &crate::session_menu::Menus,
) -> Vec<usize> {
    let mut order = Vec::with_capacity(groups.len() + groups.iter().map(|g| g.visible.len()).sum::<usize>());
    for (gi, g) in groups.iter().enumerate() {
        if g.kind != Kind::Ungrouped {
            order.push(FocusSlot::Header(gi));
        }
        for &idx in &g.visible {
            if s.tabs.get(idx).is_some() {
                order.push(FocusSlot::Tab(idx));
            }
        }
    }
    if order.is_empty() {
        return Vec::new();
    }
    let last = order.len() - 1;
    let mut kept = Vec::new();
    let mut keep_neighbors = |pos: usize| {
        for p in [pos.saturating_sub(1), pos, (pos + 1).min(last)] {
            if let FocusSlot::Tab(idx) = order[p]
                && !kept.contains(&idx)
            {
                kept.push(idx);
            }
        }
    };
    keep_neighbors(0);
    keep_neighbors(last);
    let focused_head = focused_key.and_then(|k| k.strip_prefix("head:"));
    for (pos, slot) in order.iter().enumerate() {
        let anchor = match *slot {
            FocusSlot::Header(gi) => {
                let g = &groups[gi];
                focused_head == Some(g.key.as_str()) || st.rename.editing(&g.key).is_some()
            }
            FocusSlot::Tab(idx) => s.tabs.get(idx).is_some_and(|tab| {
                let uid = tab.uid_str();
                focused_key == Some(uid)
                    || current_tab == Some(uid)
                    || menus.on.as_ref().is_some_and(|m| m.id == tab.id && m.server == tab.server)
                    || menus.renaming().is_some_and(|r| r.id == tab.id && r.server == tab.server)
            }),
        };
        if anchor {
            keep_neighbors(pos);
        }
    }
    kept
}

/// Quantized visible Y span `[lo, hi)` in `"tab-groups"` points (`6 * PITCH` step and overscan),
/// subscribed via `window_layout_with` so scrolling inside a step skips view rebuilds.
fn visible_band() -> (f32, f32) {
    const STEP: f32 = PITCH * 6.0;
    const OVERSCAN: f32 = PITCH * 6.0;
    const FALLBACK_VP: f32 = 1200.0;
    let vp_top = rune::memo::window_layout_with("tab-groups-scroll", |r| r[1].round() as i32);
    let band = match vp_top {
        Some(top) => {
            let top_f = top as f32;
            rune::memo::window_layout_with("tab-groups", move |r| {
                let scroll_y = (top_f - r[1]).max(0.0);
                (scroll_y / STEP).floor() as i32
            })
            .unwrap_or(0)
        }
        None => 0,
    };
    let vp_h = rune::memo::layout_with("tab-groups-scroll", |r| (r[3] / STEP).ceil() as i32)
        .map(|steps| steps.max(1) as f32 * STEP)
        .unwrap_or(FALLBACK_VP);
    let band_start = (band.max(0) as f32) * STEP;
    ((band_start - OVERSCAN).max(0.0), band_start + STEP + vp_h + OVERSCAN)
}

pub(super) fn band_spacer(key: String, h: f32) -> El {
    el().key(key)
        .w_full()
        .h(h)
        .motion(Spring::NONE)
        .transition(rune::Transition::none())
        .motion_intent(rune::MotionIntent::CUT)
        .a11y_hidden()
}

//! Shared sidebar row pieces: a section's title and the scroll top anchor.

use super::*;

/// A section's title (`text-[13px] font-medium`).
const HEADER: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);

/// A section's title (`SectionHeader`, `recent-sessions.tsx:651-660`): 24 tall, `px-2`.
pub(crate) fn section_title(p: &Pal, key: &str, label: &str) -> El {
    row().key(key.to_owned()).role("heading").label(label.to_owned()).w_full().h(24.0).px(8.0).center_y().child(text(label.to_owned()).font(HEADER).color(p.muted).shrink().truncate())
}

/// Explicit top-proximity state for a virtualized sidebar scroll viewport.
///
/// While [`TopAnchor::PinnedTop`] (`scrollY <= 0.5`), the viewport opts out of scroll anchoring
/// (`El::no_scroll_anchor`) so inserting rows above the top row keeps `scrollY == 0` instead of
/// compensating downward. Once scrolled away (`TopAnchor::Free`), Rune's native scroll anchoring
/// stays active so mutations above the viewport hold the visible row in place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TopAnchor {
    #[default]
    PinnedTop,
    Free,
}

impl TopAnchor {
    pub(crate) fn step(&mut self, near_top: bool) -> bool {
        let next = if near_top { Self::PinnedTop } else { Self::Free };
        if *self == next {
            return false;
        }
        *self = next;
        true
    }

    pub(crate) const fn is_pinned_top(self) -> bool {
        matches!(self, Self::PinnedTop)
    }
}

#[derive(Default)]
pub(crate) struct SidebarTopAnchors {
    pub nav_sessions: TopAnchor,
}

pub(crate) static SIDEBAR_TOP_ANCHORS: opencode_kernel::Slot<SidebarTopAnchors> =
    opencode_kernel::Slot::new();

/// A new draft and its first send replace rows above the viewport. Pin before layout
/// so Rune doesn't restore the old visible row or follow it when the list reorders.
pub(crate) fn start_at_top(s: &mut App, tx: &mut Tx) {
    use crate::tabs::actions::NavSurface;
    use crate::shell::navigation;
    // A keyboard reveal can still be waiting for its virtual row to mount.
    if s.nav_surface() != NavSurface::Sessions {
        return;
    }
    *navigation::state(s).deferred_focus.borrow_mut() = navigation::DeferredFocus::Idle;
    s.kernel.slots.get_mut(&SIDEBAR_TOP_ANCHORS).nav_sessions.step(true);
    tx.scroll_to_instant(navigation::list::SCROLL_KEY, 0.0, 0.0);
}

/// Binds `viewport` to its [`TopAnchor`] slot before `Scroller::hidden` / `Scroller::build`:
/// disables scroll anchoring while `PinnedTop` (`scrollY <= 0.5`) and re-enables it once `Free`,
/// touching `get_mut` only on `PinnedTop <-> Free` threshold crossings.
pub(crate) fn bind_top_anchor(
    s: &App,
    viewport: El,
    lens_get: fn(&SidebarTopAnchors) -> TopAnchor,
    lens_mut: fn(&mut SidebarTopAnchors) -> &mut TopAnchor,
) -> El {
    let state = lens_get(s.kernel.slots.get(&SIDEBAR_TOP_ANCHORS));
    let viewport = viewport.on_near_top_if(0.5, move |s: &mut App, near_top| {
        if lens_get(s.kernel.slots.untracked(&SIDEBAR_TOP_ANCHORS)).is_pinned_top() == near_top {
            return false;
        }
        lens_mut(s.kernel.slots.get_mut(&SIDEBAR_TOP_ANCHORS)).step(near_top)
    });
    if state.is_pinned_top() { viewport.no_scroll_anchor() } else { viewport }
}


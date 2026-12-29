//! Swaps between the views of a group without a loading flash: the view on screen stays until the
//! one that replaces it has loaded and laid out behind it.

use std::time::Duration;

use rune::Tx;
use rune::time::Instant;

use super::group::inline_frame_height;
use super::host::McpAppsHost;
use super::machine::{PagePhase, Placement, TabPhase, ViewPhase};
use super::state::{MAX_GROUPS, McpAppEntry, McpApps, ViewKey, bump_session_rev};

/// How long a page's height must hold still before the view counts as laid out.
const SETTLE: Duration = Duration::from_millis(100);
/// Longest the previous view stays before the next one shows its own loading state.
const MAX_HOLD: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(50);

/// Which view of a group is on screen.
#[derive(Clone, Debug)]
pub(super) enum Reveal {
    Showing(ViewKey),
    /// `shown` stays on screen while `next` loads behind it.
    Loading {
        shown: ViewKey,
        next: ViewKey,
        since: Instant,
    },
}

impl Reveal {
    fn shown(&self) -> &ViewKey {
        match self {
            Self::Showing(shown) | Self::Loading { shown, .. } => shown,
        }
    }
}

fn can_hold(entry: &McpAppEntry) -> bool {
    entry.placement == Placement::Inline
        && entry.ready().is_some_and(|ready| {
            matches!(
                ready.tab,
                TabPhase::Attached {
                    page: PagePhase::Running { .. },
                    ..
                }
            )
        })
}

fn is_presentable(entry: &McpAppEntry, now: Instant) -> bool {
    if entry.placement == Placement::SidePanel {
        return true;
    }
    match &entry.phase {
        ViewPhase::Loading { .. } => false,
        ViewPhase::Failed { .. } => true,
        ViewPhase::Ready(ready) => match &ready.tab {
            TabPhase::Spawning => false,
            TabPhase::Attached {
                page,
                last_load_error,
                ..
            } => {
                last_load_error.is_some()
                    || matches!(page, PagePhase::Running { quiet_since }
                        if now.saturating_duration_since(*quiet_since) >= SETTLE)
            }
        },
    }
}

impl McpApps {
    /// The view to draw for a group whose selected view is `target`.
    pub(super) fn displayed(&self, group: &ViewKey, target: &ViewKey) -> ViewKey {
        let reveals = self.reveals.borrow();
        let Some(reveal) = reveals.get(group) else {
            return target.clone();
        };
        let shown = reveal.shown();
        if shown == target || !self.entries.get(shown).is_some_and(can_hold) {
            return target.clone();
        }
        let waiting = matches!(reveal, Reveal::Loading { next, .. } if next == target);
        let presentable = self
            .entries
            .get(target)
            .is_some_and(|entry| is_presentable(entry, Instant::now()));
        if !waiting && presentable {
            return target.clone();
        }
        shown.clone()
    }

    /// Records what a group draws, starting or retargeting a swap when `shown` is not `target`.
    pub(super) fn track_reveal(&self, group: &ViewKey, shown: &ViewKey, target: &ViewKey) {
        let mut reveals = self.reveals.borrow_mut();
        match reveals.get(group) {
            Some(Reveal::Showing(cur)) if cur == target && shown == target => return,
            Some(Reveal::Loading { next, .. }) if next == target && shown != target => return,
            _ => {}
        }
        if reveals.len() >= MAX_GROUPS && !reveals.contains_key(group) {
            reveals.retain(|_, reveal| matches!(reveal, Reveal::Loading { .. }));
        }
        if shown == target {
            reveals.insert(group.clone(), Reveal::Showing(target.clone()));
            return;
        }
        reveals.insert(
            group.clone(),
            Reveal::Loading {
                shown: shown.clone(),
                next: target.clone(),
                since: Instant::now(),
            },
        );
        drop(reveals);
        self.wake();
    }

    /// The mounted view `key` is loading behind, if any.
    pub(super) fn held_for(&self, key: &ViewKey) -> Option<ViewKey> {
        self.reveals.borrow().values().find_map(|reveal| match reveal {
            Reveal::Loading { shown, next, .. }
                if next == key && self.mounted_inline.borrow().contains_key(shown) =>
            {
                Some(shown.clone())
            }
            _ => None,
        })
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn reveal_bytes(&self) -> usize {
        let Ok(reveals) = self.reveals.try_borrow() else {
            return 0;
        };
        let key = |k: &ViewKey| k.session.capacity() + k.tab_id.capacity();
        let held: usize = reveals
            .iter()
            .map(|(group, reveal)| {
                key(group)
                    + match reveal {
                        Reveal::Showing(shown) => key(shown),
                        Reveal::Loading { shown, next, .. } => key(shown) + key(next),
                    }
            })
            .sum();
        reveals.capacity() * (std::mem::size_of::<(ViewKey, Reveal)>() + 1) + held
    }

    pub(super) fn has_loading_reveal(&self) -> bool {
        self.reveals
            .borrow()
            .values()
            .any(|reveal| matches!(reveal, Reveal::Loading { .. }))
    }
}

/// Finishes swaps whose next view is laid out or has taken too long, and keeps ticking while any
/// are left. Returns whether a group now draws another view.
pub(super) fn poll_reveals(host: &mut dyn McpAppsHost, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let done: Vec<ViewKey> = {
        let state = host.mcp_apps_untracked();
        let mut reveals = state.reveals.borrow_mut();
        reveals
            .values_mut()
            .filter_map(|reveal| {
                let Reveal::Loading { next, since, .. } = reveal else {
                    return None;
                };
                let expired = now.saturating_duration_since(*since) >= MAX_HOLD;
                let ready = state
                    .entries
                    .get(next)
                    .is_some_and(|entry| is_presentable(entry, now));
                if !expired && !ready {
                    return None;
                }
                let next = next.clone();
                *reveal = Reveal::Showing(next.clone());
                Some(next)
            })
            .collect()
    };
    for key in &done {
        bump_session_rev(host, &key.server, &key.session);
    }
    if !done.is_empty() {
        tx.instant();
    }
    if host.mcp_apps_untracked().has_loading_reveal() {
        tx.wake_after(TICK);
    }
    !done.is_empty()
}

/// Gives a view loading behind another the size it will be drawn at, so it lays out once.
pub(super) fn size_hidden_view(host: &mut dyn McpAppsHost, key: &ViewKey) {
    let sizing = {
        let state = host.mcp_apps_untracked();
        let tab = |key: &ViewKey| state.entries.get(key)?.ready()?.tab.tab_id();
        state.held_for(key).and_then(|held| {
            let height = state.entries.get(key)?.ready()?.height;
            Some((tab(key)?, tab(&held)?, height))
        })
    };
    let Some((tab_id, held_tab, height)) = sizing else {
        return;
    };
    let zoom = host.zoom();
    host.browser_host_mut()
        .embed_resize_like(tab_id, held_tab, inline_frame_height(height, zoom) * zoom);
}
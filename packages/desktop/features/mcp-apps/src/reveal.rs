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

/// `holdable` is whether the shown view can stay on screen, `ready` whether the view it is
/// waiting for (or `target`) can be drawn.
#[derive(Debug)]
enum RevealEvent {
    /// The group's selected view is now `target`.
    Select {
        target: ViewKey,
        holdable: bool,
        ready: bool,
        now: Instant,
    },
    Tick {
        holdable: bool,
        ready: bool,
        now: Instant,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevealEffect {
    None,
    /// The next view is still loading; tick again.
    Wait,
    /// The group draws another view.
    Redraw,
}

impl Reveal {
    fn shown(&self) -> &ViewKey {
        match self {
            Self::Showing(shown) | Self::Loading { shown, .. } => shown,
        }
    }

    /// The view on screen, or the one it is waiting for.
    fn target(&self) -> &ViewKey {
        match self {
            Self::Showing(key) | Self::Loading { next: key, .. } => key,
        }
    }
}

fn step_reveal(state: &mut Reveal, event: RevealEvent) -> RevealEffect {
    match event {
        RevealEvent::Select { target, .. } if *state.target() == target => RevealEffect::None,
        // Back to the view that never left the screen.
        RevealEvent::Select { target, .. } if *state.shown() == target => {
            *state = Reveal::Showing(target);
            RevealEffect::None
        }
        RevealEvent::Select {
            target,
            holdable,
            ready,
            now,
        } => {
            if ready || !holdable {
                *state = Reveal::Showing(target);
                return RevealEffect::Redraw;
            }
            // Selecting another view restarts the wait: it gets the full `MAX_HOLD` to load.
            *state = Reveal::Loading {
                shown: state.shown().clone(),
                next: target,
                since: now,
            };
            RevealEffect::Wait
        }
        RevealEvent::Tick {
            holdable,
            ready,
            now,
        } => {
            let Reveal::Loading { next, since, .. } = state else {
                return RevealEffect::None;
            };
            let expired = now.saturating_duration_since(*since) >= MAX_HOLD;
            if holdable && !ready && !expired {
                return RevealEffect::Wait;
            }
            *state = Reveal::Showing(next.clone());
            RevealEffect::Redraw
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
        match self.reveals.borrow().get(group) {
            Some(reveal) if self.can_hold(reveal.shown()) => reveal.shown().clone(),
            _ => target.clone(),
        }
    }

    /// Queues a group's selected view for the next poll when it isn't the one already tracked.
    pub(super) fn select_view(&self, group: &ViewKey, target: &ViewKey) {
        if self
            .reveals
            .borrow()
            .get(group)
            .is_some_and(|reveal| reveal.target() == target)
        {
            return;
        }
        self.selections
            .borrow_mut()
            .insert(group.clone(), target.clone());
        self.wake();
    }

    fn can_hold(&self, key: &ViewKey) -> bool {
        self.entries.get(key).is_some_and(can_hold)
    }

    fn is_presentable(&self, key: &ViewKey, now: Instant) -> bool {
        self.entries
            .get(key)
            .is_some_and(|entry| is_presentable(entry, now))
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

    /// Whether a selection or a swap still needs polling.
    pub(super) fn has_pending_reveal(&self) -> bool {
        !self.selections.borrow().is_empty()
            || self
                .reveals
                .borrow()
                .values()
                .any(|reveal| matches!(reveal, Reveal::Loading { .. }))
    }
}

/// Steps groups with a newly selected view. Runs before tabs open, so the view starts loading in
/// the same poll. Returns whether a group now draws another view.
pub(super) fn poll_selections(host: &mut dyn McpAppsHost, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let effects: Vec<(ViewKey, RevealEffect)> = {
        let state = host.mcp_apps_untracked();
        let selections = std::mem::take(&mut *state.selections.borrow_mut());
        let mut reveals = state.reveals.borrow_mut();
        selections
            .into_iter()
            .map(|(group, target)| {
                let Some(reveal) = reveals.get_mut(&group) else {
                    if reveals.len() >= MAX_GROUPS {
                        reveals.retain(|_, reveal| matches!(reveal, Reveal::Loading { .. }));
                    }
                    reveals.insert(group.clone(), Reveal::Showing(target));
                    return (group, RevealEffect::None);
                };
                let event = RevealEvent::Select {
                    holdable: state.can_hold(reveal.shown()),
                    ready: state.is_presentable(&target, now),
                    target,
                    now,
                };
                (group, step_reveal(reveal, event))
            })
            .collect()
    };
    run_effects(host, effects, tx)
}

/// Steps groups waiting for their next view. Returns whether a group now draws another view.
pub(super) fn poll_reveals(host: &mut dyn McpAppsHost, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let effects: Vec<(ViewKey, RevealEffect)> = {
        let state = host.mcp_apps_untracked();
        let mut reveals = state.reveals.borrow_mut();
        reveals
            .iter_mut()
            .filter(|(_, reveal)| matches!(reveal, Reveal::Loading { .. }))
            .map(|(group, reveal)| {
                let event = RevealEvent::Tick {
                    holdable: state.can_hold(reveal.shown()),
                    ready: state.is_presentable(reveal.target(), now),
                    now,
                };
                (group.clone(), step_reveal(reveal, event))
            })
            .collect()
    };
    run_effects(host, effects, tx)
}

fn run_effects(
    host: &mut dyn McpAppsHost,
    effects: Vec<(ViewKey, RevealEffect)>,
    tx: &mut Tx,
) -> bool {
    let mut redraw = false;
    for (group, effect) in effects {
        match effect {
            RevealEffect::None => {}
            RevealEffect::Wait => tx.wake_after(TICK),
            RevealEffect::Redraw => {
                bump_session_rev(host, &group.server, &group.session);
                redraw = true;
            }
        }
    }
    if redraw {
        tx.instant();
    }
    redraw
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
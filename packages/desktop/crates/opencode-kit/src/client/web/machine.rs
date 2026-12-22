//! Pure explicit browser page lifecycle state machine and wall-clock lock-screen drift timer
//! (`packages/client/src/solid/connection.ts:36-38,219-240`).

use rune_core::time::Instant;

/// Official `resumeThreshold = 20_000` (`packages/client/src/solid/connection.ts:36-38,219-240`):
/// returning to the foreground after at least 20 s without stream activity forces a resync.
const RESUME_IDLE_MS: u64 = 20_000;
/// Short background gap (`3 s <= gap < 20 s`) that triggers a bounded non-disruptive `/api/info`
/// reachability probe on foreground resume to detect dead half-open mobile sockets quickly.
const PROBE_MIN_GAP_MS: u64 = 3_000;

/// Monotonic + wall-clock sample captured together so iOS/iPadOS lock-screen freezes (where
/// `performance.now()` pauses while `Date.now()` keeps advancing) measure true elapsed background
/// time while guarding against backwards NTP/clock jumps.
#[derive(Clone, Copy, Debug)]
pub(super) struct ClockSample {
    mono: Instant,
    wall_ms: f64,
}

impl ClockSample {
    pub(super) fn now() -> Self {
        Self { mono: Instant::now(), wall_ms: js_sys::Date::now() }
    }

    pub(super) fn elapsed_ms_since(self, earlier: Self) -> u64 {
        let mono_ms = self.mono.saturating_duration_since(earlier.mono).as_millis().min(u64::MAX as u128) as u64;
        let wall_delta = self.wall_ms - earlier.wall_ms;
        let wall_ms = if wall_delta.is_finite() { wall_delta.max(0.0) as u64 } else { 0 };
        mono_ms.max(wall_ms)
    }

    /// How much further wall-clock (`Date.now()`) advanced than monotonic (`performance.now()`)
    /// since `earlier`, detecting laptop sleep / iOS freeze wakes where monotonic time paused.
    pub(super) fn sleep_jump_ms(self, earlier: Self) -> u64 {
        let mono_ms = self.mono.saturating_duration_since(earlier.mono).as_millis().min(u64::MAX as u128) as u64;
        let wall_delta = self.wall_ms - earlier.wall_ms;
        let wall_ms = if wall_delta.is_finite() { wall_delta.max(0.0) as u64 } else { 0 };
        wall_ms.saturating_sub(mono_ms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Visibility {
    Visible,
    Hidden,
}

impl Visibility {
    pub(super) fn from_visible(visible: bool) -> Self {
        if visible { Self::Visible } else { Self::Hidden }
    }
}

/// Explicit browser page lifecycle state for one event stream
/// (`packages/client/src/solid/connection.ts:219-240`), extended for mobile lock-screen freezes,
/// bfcache, offline drops, network switches, and hub shutdown.
pub(super) enum PageState {
    /// Tab is visible and online; `last_activity` is the last wire activity (or stream open/resync).
    Foreground { last_activity: ClockSample },
    /// Tab is hidden (`visibilitychange`) and online; `last_activity` is the last wire activity.
    Background { last_activity: ClockSample },
    /// Browser reported `offline`; active stream is aborted and reconnects park until online.
    Offline { visibility: Visibility, wake: Option<js_sys::Function> },
    /// Page Lifecycle API `freeze`; active stream is aborted and reconnects park until resumed.
    Frozen { wake: Option<js_sys::Function> },
    /// Page entered `pagehide` (bfcache or unload); stream is suspended until `pageshow`.
    Suspended { wake: Option<js_sys::Function> },
    /// Owning hub closed; stream task exits immediately and releases DOM listeners.
    Closed,
}

impl PageState {
    pub(super) fn is_parked(&self) -> bool {
        matches!(self, Self::Offline { .. } | Self::Frozen { .. } | Self::Suspended { .. })
    }

    pub(super) fn is_offline(&self) -> bool {
        matches!(self, Self::Offline { .. })
    }

    pub(super) fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    pub(super) fn set_parked_wake(&mut self, resolve: js_sys::Function) -> Result<(), js_sys::Function> {
        match self {
            Self::Offline { wake, .. } | Self::Frozen { wake } | Self::Suspended { wake } => {
                *wake = Some(resolve);
                Ok(())
            }
            Self::Foreground { .. } | Self::Background { .. } | Self::Closed => Err(resolve),
        }
    }
}

pub(super) enum PageEvent {
    Activity { now: ClockSample },
    VisibilityChanged { visible: bool, online: bool, now: ClockSample },
    Online { now: ClockSample },
    Offline,
    Freeze,
    Resume { visible: bool, online: bool, now: ClockSample },
    NetworkChange { online: bool, now: ClockSample },
    PageHide,
    PageShow { persisted: bool, visible: bool, online: bool, now: ClockSample },
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageEffect {
    None,
    /// Wake any sleeping retry without disturbing an active stream.
    Wake,
    /// Abort any active stream (connecting or connected) and stay parked until resumed.
    Suspend,
    /// Abort an already-connected stream (and any `Connecting` stream past `CONNECT_TIMEOUT` in
    /// wall-clock time) while leaving a fresh handshake alone, matching official `resync()`.
    ResyncConnected,
    /// Abort BOTH `Connecting` and `Connected` active streams (so a `fetch` stuck on a dead
    /// interface, bfcache restore, or frozen tab aborts immediately) and wake retries.
    ResyncAll,
    /// Run a single-flight bounded 1.5 s non-disruptive `GET /api/info` probe if a stream is
    /// connected, or wake sleeping retries immediately.
    Probe,
    /// Abort any active stream/probe and wake all parked or retrying futures so the task exits.
    Close,
}

fn parked_wake(state: PageState) -> Option<js_sys::Function> {
    match state {
        PageState::Offline { wake, .. } | PageState::Frozen { wake } | PageState::Suspended { wake } => wake,
        PageState::Foreground { .. } | PageState::Background { .. } | PageState::Closed => None,
    }
}

fn foreground_or_background(visible: bool, now: ClockSample) -> PageState {
    if visible {
        PageState::Foreground { last_activity: now }
    } else {
        PageState::Background { last_activity: now }
    }
}

pub(super) fn page_step(state: &mut PageState, event: PageEvent) -> (PageEffect, Option<js_sys::Function>) {
    let prev = std::mem::replace(state, PageState::Suspended { wake: None });
    match (prev, event) {
        (PageState::Closed, _) => {
            *state = PageState::Closed;
            (PageEffect::None, None)
        }
        (prev, PageEvent::Close) => {
            *state = PageState::Closed;
            (PageEffect::Close, parked_wake(prev))
        }
        (PageState::Foreground { .. }, PageEvent::Activity { now }) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::None, None)
        }
        (PageState::Background { .. }, PageEvent::Activity { now }) => {
            *state = PageState::Background { last_activity: now };
            (PageEffect::None, None)
        }
        (prev @ (PageState::Offline { .. } | PageState::Frozen { .. } | PageState::Suspended { .. }), PageEvent::Activity { .. }) => {
            *state = prev;
            (PageEffect::None, None)
        }

        (prev, PageEvent::PageHide) => {
            *state = PageState::Suspended { wake: parked_wake(prev) };
            (PageEffect::Suspend, None)
        }
        (prev, PageEvent::Freeze) => {
            *state = PageState::Frozen { wake: parked_wake(prev) };
            (PageEffect::Suspend, None)
        }
        (prev, PageEvent::Offline) => {
            match prev {
                PageState::Suspended { .. } | PageState::Frozen { .. } => *state = prev,
                PageState::Offline { visibility, wake } => *state = PageState::Offline { visibility, wake },
                PageState::Foreground { .. } => *state = PageState::Offline { visibility: Visibility::Visible, wake: None },
                PageState::Background { .. } => *state = PageState::Offline { visibility: Visibility::Hidden, wake: None },
                PageState::Closed => unreachable!(),
            }
            (PageEffect::Suspend, None)
        }

        (prev @ (PageState::Suspended { .. } | PageState::Frozen { .. }), PageEvent::Online { .. }) => {
            *state = prev;
            (PageEffect::None, None)
        }
        (PageState::Offline { visibility, wake }, PageEvent::Online { now }) => {
            *state = foreground_or_background(visibility == Visibility::Visible, now);
            (PageEffect::ResyncAll, wake)
        }
        (PageState::Background { .. }, PageEvent::Online { now }) => {
            *state = PageState::Background { last_activity: now };
            (PageEffect::ResyncAll, None)
        }
        (PageState::Foreground { .. }, PageEvent::Online { now }) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::ResyncAll, None)
        }

        (prev @ (PageState::Suspended { .. } | PageState::Frozen { .. }), PageEvent::NetworkChange { .. }) => {
            *state = prev;
            (PageEffect::None, None)
        }
        (prev, PageEvent::NetworkChange { online: false, .. }) => match prev {
            PageState::Offline { visibility, wake } => {
                *state = PageState::Offline { visibility, wake };
                (PageEffect::None, None)
            }
            PageState::Foreground { .. } => {
                *state = PageState::Offline { visibility: Visibility::Visible, wake: None };
                (PageEffect::Suspend, None)
            }
            PageState::Background { .. } => {
                *state = PageState::Offline { visibility: Visibility::Hidden, wake: None };
                (PageEffect::Suspend, None)
            }
            PageState::Suspended { .. } | PageState::Frozen { .. } | PageState::Closed => unreachable!(),
        },
        (PageState::Offline { visibility, wake }, PageEvent::NetworkChange { online: true, now }) => {
            *state = foreground_or_background(visibility == Visibility::Visible, now);
            (PageEffect::ResyncAll, wake)
        }
        // Already online: probe non-disruptively (1.5 s single-flight `/api/info`) and only abort
        // & reconnect if the probe fails, rather than killing a healthy stream on `navigator.connection`
        // tier changes.
        (PageState::Background { last_activity }, PageEvent::NetworkChange { online: true, .. }) => {
            *state = PageState::Background { last_activity };
            (PageEffect::Probe, None)
        }
        (PageState::Foreground { last_activity }, PageEvent::NetworkChange { online: true, .. }) => {
            *state = PageState::Foreground { last_activity };
            (PageEffect::Probe, None)
        }

        (prev, PageEvent::PageShow { online: false, visible, .. }) => {
            *state = PageState::Offline { visibility: Visibility::from_visible(visible), wake: parked_wake(prev) };
            (PageEffect::Suspend, None)
        }
        (prev, PageEvent::PageShow { persisted: true, visible, online: true, now }) => {
            *state = foreground_or_background(visible, now);
            (PageEffect::ResyncAll, parked_wake(prev))
        }
        (
            prev @ (PageState::Suspended { .. } | PageState::Frozen { .. } | PageState::Offline { .. }),
            PageEvent::PageShow { persisted: false, visible, online: true, now },
        ) => {
            *state = foreground_or_background(visible, now);
            (PageEffect::ResyncAll, parked_wake(prev))
        }
        (
            PageState::Foreground { last_activity } | PageState::Background { last_activity },
            PageEvent::PageShow { persisted: false, visible, online: true, .. },
        ) => {
            *state = foreground_or_background(visible, last_activity);
            (PageEffect::Wake, None)
        }

        (prev, PageEvent::Resume { online: false, visible, .. }) => {
            *state = PageState::Offline { visibility: Visibility::from_visible(visible), wake: parked_wake(prev) };
            (PageEffect::Suspend, None)
        }
        (prev, PageEvent::Resume { visible, online: true, now }) => {
            *state = foreground_or_background(visible, now);
            (PageEffect::ResyncAll, parked_wake(prev))
        }

        (PageState::Foreground { last_activity }, PageEvent::VisibilityChanged { visible: false, .. }) => {
            *state = PageState::Background { last_activity };
            (PageEffect::None, None)
        }
        (PageState::Offline { wake, .. }, PageEvent::VisibilityChanged { visible: false, .. }) => {
            *state = PageState::Offline { visibility: Visibility::Hidden, wake };
            (PageEffect::None, None)
        }
        (prev, PageEvent::VisibilityChanged { visible: false, .. }) => {
            *state = prev;
            (PageEffect::None, None)
        }
        (prev, PageEvent::VisibilityChanged { visible: true, online: false, .. }) => {
            let was_offline = prev.is_offline();
            *state = PageState::Offline { visibility: Visibility::Visible, wake: parked_wake(prev) };
            (if was_offline { PageEffect::None } else { PageEffect::Suspend }, None)
        }
        (
            prev @ (PageState::Suspended { .. } | PageState::Frozen { .. } | PageState::Offline { .. }),
            PageEvent::VisibilityChanged { visible: true, online: true, now },
        ) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::ResyncAll, parked_wake(prev))
        }
        (PageState::Background { last_activity }, PageEvent::VisibilityChanged { visible: true, online: true, now }) => {
            let gap_ms = now.elapsed_ms_since(last_activity);
            if gap_ms >= RESUME_IDLE_MS {
                *state = PageState::Foreground { last_activity: now };
                (PageEffect::ResyncConnected, None)
            } else if gap_ms >= PROBE_MIN_GAP_MS {
                *state = PageState::Foreground { last_activity };
                (PageEffect::Probe, None)
            } else {
                *state = PageState::Foreground { last_activity };
                (PageEffect::Wake, None)
            }
        }
        (PageState::Foreground { last_activity }, PageEvent::VisibilityChanged { visible: true, online: true, now }) => {
            let gap_ms = now.elapsed_ms_since(last_activity);
            if gap_ms >= RESUME_IDLE_MS {
                *state = PageState::Foreground { last_activity: now };
                (PageEffect::ResyncConnected, None)
            } else if gap_ms >= PROBE_MIN_GAP_MS {
                *state = PageState::Foreground { last_activity };
                (PageEffect::Probe, None)
            } else {
                *state = PageState::Foreground { last_activity };
                (PageEffect::None, None)
            }
        }
    }
}

/// Snapshot of `navigator.connection` fields indicating an interface or quality-tier transition,
/// ignoring pure `rtt`/`downlink` jitter from Chromium's `NetworkQualityEstimator`.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ConnectionSnapshot {
    pub(super) online: bool,
    kind: Option<String>,
    effective_type: Option<String>,
}

impl ConnectionSnapshot {
    pub(super) fn read(target: &web_sys::EventTarget, online: bool) -> Self {
        let prop = |key: &str| {
            js_sys::Reflect::get(target, &wasm_bindgen::JsValue::from_str(key))
                .ok()
                .and_then(|v| v.as_string())
        };
        Self { online, kind: prop("type"), effective_type: prop("effectiveType") }
    }
}
//! Keyed wake and explicit quiescence state machines for per-frame `poll_terminal` passes.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use rune::time::Instant;
use rune::{Tx, WakeKey};
use rustc_hash::FxHasher;

use crate::{
    CursorBlink, HoverLink, PaintedTheme, StoryStage, TabBackend, TerminalSurfaceHost,
    TerminalWorkspace, calls, grid, idle_detach, memory, mount, ops, persist, side_ops,
};

/// Allocates unique even [`WakeKey`]s in `0x0100_...` (disjoint from static ASCII keys and
/// `cold_pack`'s odd `| 1` keys) so multi-window and Storybook instances never collide.
static NEXT_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0100_5445_524D_0000);

#[inline]
fn alloc_wake_key() -> WakeKey {
    WakeKey::new(NEXT_WAKE_KEY.fetch_add(2, Ordering::Relaxed))
}

/// Explicit keyed wake state machine for visual bell, cursor blink, hidden grid trim, and
/// idle-detach deadlines.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum TerminalWakeState {
    #[default]
    Idle,
    Armed {
        key: WakeKey,
        due_clock: f64,
    },
}

#[derive(Clone, Copy, Debug)]
enum TerminalWakeEvent {
    Sync {
        now_clock: f64,
        want_due: Option<f64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TerminalWakeEffect {
    None,
    Arm { key: WakeKey, due_clock: f64 },
    Cancel(WakeKey),
}

impl TerminalWakeState {
    fn step(&mut self, event: TerminalWakeEvent) -> TerminalWakeEffect {
        let TerminalWakeEvent::Sync {
            now_clock,
            want_due,
        } = event;
        match (*self, want_due) {
            (Self::Idle, None) => TerminalWakeEffect::None,
            (Self::Armed { key, .. }, None) => {
                *self = Self::Idle;
                TerminalWakeEffect::Cancel(key)
            }
            (
                Self::Armed {
                    due_clock: armed, ..
                },
                Some(due_clock),
            ) if now_clock < armed && (armed - due_clock).abs() <= 1e-3 => TerminalWakeEffect::None,
            (Self::Armed { key, .. }, Some(due_clock)) => {
                *self = Self::Armed { key, due_clock };
                TerminalWakeEffect::Arm { key, due_clock }
            }
            (Self::Idle, Some(due_clock)) => {
                let key = alloc_wake_key();
                *self = Self::Armed { key, due_clock };
                TerminalWakeEffect::Arm { key, due_clock }
            }
        }
    }
}

/// Explicit quiescence state machine for per-frame `poll_terminal` passes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum TerminalPollState {
    #[default]
    Active,
    Quiescent {
        stamp: u64,
        next_clock_due: Option<f64>,
        grid_trim_at: Option<Instant>,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum TerminalPollEvent {
    Probe {
        stamp: u64,
        host_now: f64,
        now_instant: Option<Instant>,
        can_skip: bool,
    },
    Settle {
        stamp: u64,
        next_clock_due: Option<f64>,
        grid_trim_at: Option<Instant>,
    },
    Invalidate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalPollEffect {
    Skip,
    RunFull,
}

impl TerminalPollState {
    fn step(&mut self, event: TerminalPollEvent) -> TerminalPollEffect {
        match event {
            TerminalPollEvent::Probe {
                stamp,
                host_now,
                now_instant,
                can_skip,
            } if matches!(
                *self,
                Self::Quiescent {
                    stamp: saved,
                    next_clock_due,
                    grid_trim_at,
                } if can_skip
                    && saved == stamp
                    && next_clock_due.is_none_or(|due| host_now < due)
                    && match (grid_trim_at, now_instant) {
                        (None, _) => true,
                        (Some(at), Some(now_i)) => now_i < at,
                        (Some(_), None) => false,
                    }
            ) =>
            {
                TerminalPollEffect::Skip
            }
            TerminalPollEvent::Settle {
                stamp,
                next_clock_due,
                grid_trim_at,
            } => {
                *self = Self::Quiescent {
                    stamp,
                    next_clock_due,
                    grid_trim_at,
                };
                TerminalPollEffect::RunFull
            }
            TerminalPollEvent::Probe { .. } | TerminalPollEvent::Invalidate => {
                *self = Self::Active;
                TerminalPollEffect::RunFull
            }
        }
    }
}

struct TerminalPollerEntry {
    dirty: Weak<AtomicBool>,
    wake: TerminalWakeState,
    poll: TerminalPollState,
}

thread_local! {
    static TERMINAL_POLLERS: RefCell<Vec<TerminalPollerEntry>> = const { RefCell::new(Vec::new()) };
}

fn with_poller<R>(
    dirty_flag: &Arc<AtomicBool>,
    create: bool,
    f: impl FnOnce(Option<&mut TerminalPollerEntry>) -> R,
) -> R {
    let ptr = Arc::as_ptr(dirty_flag);
    TERMINAL_POLLERS.with(|cell| {
        let mut entries = cell.borrow_mut();
        entries.retain(|e| e.dirty.strong_count() > 0);
        if entries.capacity() > 16 && entries.len() <= 4 {
            entries.shrink_to(8);
        }
        if let Some(entry) = entries
            .iter_mut()
            .find(|e| std::ptr::eq(e.dirty.as_ptr(), ptr))
        {
            f(Some(entry))
        } else if create {
            entries.push(TerminalPollerEntry {
                dirty: Arc::downgrade(dirty_flag),
                wake: TerminalWakeState::Idle,
                poll: TerminalPollState::Active,
            });
            f(entries.last_mut())
        } else {
            f(None)
        }
    })
}

/// Outcome of the single-lookup pre-poll quiescence probe.
pub(super) enum ProbeOutcome {
    Skip,
    /// Run the full pass; carries any already-sampled side-focus key to avoid sampling twice.
    Run(Option<Option<String>>),
}

/// Lock-free structural/focus/visibility probe evaluated against `TerminalPollState::Quiescent`.
pub(super) struct PollProbe {
    pub(super) stamp: u64,
    /// True when immediate follow-up work (pending hydration, reattach demand, active server call,
    /// or overdue cold detach blocked by an in-flight rename) must keep the poller `Active`.
    pub(super) block_settle: bool,
}

/// Single-lookup pre-poll quiescence gate. Samples `Instant::now()` at most once (only when a
/// hidden-grid trim deadline is armed) and skips `compute_poll_stamp` whenever already `Active`
/// or a wake/timer trigger is due.
pub(super) fn try_skip_quiescent_poll(
    host: &dyn TerminalSurfaceHost,
    host_now: f64,
    claim_ran: bool,
    pty_peek: bool,
    bell_ringing: bool,
) -> ProbeOutcome {
    let pane = host.terminal_untracked();
    let ptr = Arc::as_ptr(&pane.dirty_flag);
    TERMINAL_POLLERS.with_borrow_mut(|entries| {
        let Some(entry) = entries
            .iter_mut()
            .find(|e| std::ptr::eq(e.dirty.as_ptr(), ptr))
        else {
            return ProbeOutcome::Run(None);
        };
        let TerminalPollState::Quiescent {
            next_clock_due,
            grid_trim_at,
            ..
        } = entry.poll
        else {
            return ProbeOutcome::Run(None);
        };
        if claim_ran
            || pty_peek
            || bell_ringing
            || next_clock_due.is_some_and(|due| host_now >= due)
        {
            entry.poll.step(TerminalPollEvent::Invalidate);
            return ProbeOutcome::Run(None);
        }
        let now_instant = grid_trim_at.map(|_| Instant::now());
        if let (Some(at), Some(now_i)) = (grid_trim_at, now_instant)
            && now_i >= at
        {
            entry.poll.step(TerminalPollEvent::Invalidate);
            return ProbeOutcome::Run(None);
        }
        let focus = if pane.workspaces.is_empty() {
            None
        } else {
            sample_side_focus(host)
        };
        let probe = compute_poll_stamp(host, focus.as_deref(), host_now);
        let effect = entry.poll.step(TerminalPollEvent::Probe {
            stamp: probe.stamp,
            host_now,
            now_instant,
            can_skip: !probe.block_settle,
        });
        if effect == TerminalPollEffect::Skip {
            ProbeOutcome::Skip
        } else {
            ProbeOutcome::Run(Some(focus))
        }
    })
}

pub(super) fn step_poll_state(dirty_flag: &Arc<AtomicBool>, event: TerminalPollEvent) {
    let create = matches!(event, TerminalPollEvent::Settle { .. });
    with_poller(dirty_flag, create, |entry| {
        if let Some(e) = entry {
            let _ = e.poll.step(event);
        }
    });
}

pub(super) fn sync_terminal_wake(
    dirty_flag: &Arc<AtomicBool>,
    host_now: f64,
    want_host_due: Option<f64>,
    tx: &mut Tx,
) {
    let now_clock = tx.clock();
    let want_due = want_host_due.filter(|d| d.is_finite()).map(|at| {
        let clock_at = if host_now.to_bits() == now_clock.to_bits() {
            at
        } else {
            now_clock + (at - host_now)
        };
        if clock_at > now_clock {
            clock_at
        } else {
            now_clock + 0.001
        }
    });
    let effect = with_poller(dirty_flag, want_due.is_some(), |entry| {
        entry.map_or(TerminalWakeEffect::None, |e| {
            e.wake.step(TerminalWakeEvent::Sync {
                now_clock,
                want_due,
            })
        })
    });
    match effect {
        TerminalWakeEffect::None => {}
        TerminalWakeEffect::Arm { key, due_clock } => tx.wake_at_key(key, due_clock),
        TerminalWakeEffect::Cancel(key) => tx.cancel_wake(key),
    }
}

#[inline]
pub(super) fn ws_active_id(ws: &TerminalWorkspace) -> Option<&str> {
    ws.active
        .as_deref()
        .or_else(|| ws.tabs.first().map(|t| t.id.as_str()))
}

#[inline]
fn focus_tab_id(panel_key: &str) -> &str {
    panel_key
        .strip_prefix(side_ops::PLUGIN)
        .and_then(|s| s.strip_prefix(':'))
        .unwrap_or("")
}

/// Samples the focused side-pane `"terminal:{id}"` key without allocating `(ws_key, tab_id)`.
pub(super) fn sample_side_focus(host: &dyn TerminalSurfaceHost) -> Option<String> {
    if host.is_window_blurred() || !host.is_side_focused() || host.is_composer_focused() {
        return None;
    }
    host.active_session_id()?;
    let key = host.focused_pane_shown_tab()?;
    key.strip_prefix(side_ops::PLUGIN)?.strip_prefix(':')?;
    Some(key)
}

#[inline]
pub(super) fn focus_matches(
    host: &dyn TerminalSurfaceHost,
    focus: Option<&str>,
    wk: &str,
    tab_id: &str,
) -> bool {
    focus.is_some_and(|key| {
        focus_tab_id(key) == tab_id
            && host.active_session_id().is_some_and(|sid| {
                wk.split_once('\0') == Some((ops::server_id_str(host), host.panel_root(sid)))
            })
    })
}

#[inline]
pub(super) fn wk_on_server(wk: &str, srv: &str) -> bool {
    wk.split_once('\0').is_some_and(|(s, _)| s == srv)
}

pub(super) fn active_workspace_key_untracked(host: &dyn TerminalSurfaceHost) -> Option<&str> {
    let pane = host.terminal_untracked();
    if host.is_story_stage() {
        return pane
            .workspaces
            .get_key_value(host.story_workspace_key())
            .map(|(k, _)| k.as_str());
    }
    let sid = host.active_session_id()?;
    let (srv, root) = (ops::server_id_str(host), host.panel_root(sid));
    pane.workspaces
        .keys()
        .find(|k| k.split_once('\0') == Some((srv, root)))
        .map(String::as_str)
}

#[inline]
pub(super) fn min_opt_f64(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

/// Computes a lock-free, allocation-free quiescence stamp across host routing, hydration state,
/// focus, theme, timers, workspace/tab structure, and active-workspace tab visibility.
pub(super) fn compute_poll_stamp(
    host: &dyn TerminalSurfaceHost,
    side_focus: Option<&str>,
    host_now: f64,
) -> PollProbe {
    let pane = host.terminal_untracked();
    let story = host.is_story_stage();
    let live = host.live_server().is_some();
    let dark = pane
        .painted_dark
        .get()
        .unwrap_or_else(|| host.terminal_dark_default());
    let has_cached_rows = grid::has_cached_rows();
    let mut h = FxHasher::default();
    let flags = u16::from(story)
        | (u16::from(live) << 1)
        | (u16::from(host.is_window_blurred()) << 2)
        | (u16::from(host.is_composer_focused()) << 3)
        | (u16::from(host.is_side_focused()) << 4)
        | (u16::from(pane.a11y_active.get()) << 5)
        | (u16::from(dark) << 6)
        | (u16::from(has_cached_rows) << 7)
        | (u16::from(pane.workspaces.is_empty()) << 8)
        | (u16::from(matches!(pane.grid_trim, memory::GridTrim::Waiting { .. })) << 9)
        | (u16::from(host.narrow_terminal_active()) << 10)
        | (u16::from(opencode_ui::style::touch_controls()) << 11)
        | (u16::from(host.terminal_window_visible()) << 12);
    let sid = host.active_session_id();
    let painted = PaintedTheme {
        dark,
        theme: opencode_ui::themes::active(),
        generation: opencode_ui::themes::generation(),
    };
    let story_key = match pane.story {
        StoryStage::Inactive => (0u8, 0usize),
        StoryStage::Focused { variant } => (1u8, variant),
        StoryStage::Blurred { variant } => (2u8, variant),
    };
    let blink_key = match pane.blink.get() {
        CursorBlink::Lit { epoch } => (1u8, epoch.to_bits()),
        CursorBlink::Dim { epoch } => (2u8, epoch.to_bits()),
    };
    let detach_key = match &pane.idle_detach {
        idle_detach::IdleDetach::Idle => (0u8, 0u64, 0u64),
        idle_detach::IdleDetach::Waiting { due_at } => (1u8, due_at.to_bits(), 0u64),
        idle_detach::IdleDetach::Flushing {
            next_check,
            deadline,
            ..
        } => (2u8, next_check.to_bits(), deadline.to_bits()),
    };
    let active_wk = active_workspace_key_untracked(host);
    let stored =
        active_wk.is_none() && !story && sid.is_some_and(|id| host.session_has_terminal_tabs(id));
    let waits = stored && sid.is_some_and(|id| ops::waits_for_folder(host, id));
    let saved_tag: u8 = match &pane.saved {
        persist::Saved::Off => 0,
        persist::Saved::Waiting { .. } => 1,
        persist::Saved::Taken => 2,
    };
    let storage_pending = host.storage_namespace_pending(persist::NAMESPACE);
    let hydrate_key = (
        active_wk.is_some(),
        stored,
        waits,
        saved_tag,
        storage_pending,
        pane.stored.len(),
    );
    let active_srv = ops::server_id_str(host);
    (
        flags,
        active_srv,
        sid,
        sid.map(|id| host.panel_root(id)),
        story.then(|| host.story_workspace_key()),
        side_focus.map(focus_tab_id),
        pane.last_theme == Some(painted),
        painted.theme,
        painted.generation,
    )
        .hash(&mut h);
    let ctrl_tag = pane.ctrl_latch.visual_tag();
    let ctrl_bar_live = ctrl_tag != 0
        && crate::touch_keys::is_bar_active(host)
        && active_wk.is_some_and(|wk| {
            pane.workspaces
                .get(wk)
                .is_some_and(|ws| ws.failure.is_none() && !ws.tabs.is_empty())
        });
    (
        pane.connections,
        story_key,
        blink_key,
        detach_key,
        hydrate_key,
        ctrl_tag,
        ctrl_bar_live,
        pane.lru_order.len(),
        pane.lru_order.back().map(String::as_str),
        pane.workspaces.len(),
    )
        .hash(&mut h);

    let has_cold_pool = !story
        && live
        && pane.workspaces.len()
            > idle_detach::MAX_MOUNTED_BG_WORKSPACES + usize::from(active_wk.is_some());
    let mut block_settle = active_wk.is_none() && stored && !waits;
    let (mut ws_xor, mut ws_sum) = (0u64, 0u64);
    for (wk, ws) in &pane.workspaces {
        let mut wh = FxHasher::default();
        let on_active_srv = wk_on_server(wk, active_srv);
        let active_id = ws_active_id(ws);
        let is_active_ws = active_wk == Some(wk.as_str());
        let call_active = ws.call != calls::Call::Idle;
        block_settle |= call_active;
        let hidden_since = ws.activity.hidden_since();
        let overdue_cold = has_cold_pool
            && !is_active_ws
            && hidden_since.is_some_and(|since| host_now >= since + idle_detach::IDLE_DETACH_SECS);
        (
            wk.as_str(),
            ws.tabs.len(),
            active_id,
            call_active,
            hidden_since.is_some(),
            is_active_ws,
        )
            .hash(&mut wh);
        for tab in &ws.tabs {
            let wants_reattach =
                matches!(tab.mount, mount::Mount::Unmounted) && tab.session.wants_reattach();
            (
                tab.id.as_str(),
                tab.session.is_attached(),
                tab.focused.get(),
                tab.mount,
                wants_reattach,
            )
                .hash(&mut wh);
            let is_live = matches!(tab.mount, mount::Mount::Live { .. });
            if on_active_srv && wants_reattach {
                block_settle = true;
            }
            if is_active_ws || !is_live {
                idle_detach::with_panel_key(&tab.id, |k| host.side_tab_visible(k)).hash(&mut wh);
                if has_cached_rows
                    && ((is_active_ws && active_id == Some(tab.id.as_str())) || !is_live)
                {
                    grid::is_tab_narrow_shown(&tab.id).hash(&mut wh);
                }
            }
            if overdue_cold
                && is_live
                && matches!(tab.backend, TabBackend::PersistentPty)
                && tab.session.is_attached()
            {
                let renaming = pane.renaming.is_renaming_tab(wk, &tab.id);
                block_settle |= renaming;
                (
                    renaming,
                    tab.drag.get(),
                    tab.edge_scroll.get().is_some(),
                    tab.find.is_some(),
                    tab.hover.get() != HoverLink::None,
                    tab.preedit.is_some(),
                    pane.pending_paste.is_some(),
                    pane.pending_osc8.is_some(),
                    has_cached_rows && grid::is_tab_active_in_grid(&tab.id),
                )
                    .hash(&mut wh);
            }
        }
        let d = wh.finish();
        ws_xor ^= d;
        ws_sum = ws_sum.wrapping_add(d);
    }
    (ws_xor, ws_sum).hash(&mut h);
    PollProbe {
        stamp: h.finish(),
        block_settle,
    }
}

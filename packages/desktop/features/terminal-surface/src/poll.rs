//! Per-frame terminal polling: mount state machine syncing, worker event draining,
//! `?1004` focus reports, theme updates, visual bell timeout, phase-locked cursor blink,
//! and isolated `RetainedRegion` splice routing (`C5-Term`).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use opencode_kit::client::Server;
use rune::{RegionToken, Tx, WakeKey};
use terminal::{SessionStatus, TerminalConfig, TerminalSession, VtEvent};

use crate::retained::{self, ImeSyncEvent, ImeSyncState};
use crate::{
    Bell, BellEffect, BellEvent, BlinkEffect, CursorBlink, FocusClaimEffect, FocusClaimEvent,
    PaintedTheme, TabBackend, TerminalSurfaceHost, TerminalTab, grid, idle_detach, mount, ops,
    persist, side_ops,
};

/// Allocates unique even [`WakeKey`]s in the `0x0100_...` range (disjoint from static ASCII
/// `WakeKey` literals in `0x42..=0x74`, with LSB `0` disjoint from `cold_pack`'s odd `| 1` keys)
/// so multi-window and Storybook instances never collide.
static NEXT_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0100_5445_524D_0000);

#[inline]
fn alloc_wake_key() -> WakeKey {
    WakeKey::new(NEXT_WAKE_KEY.fetch_add(2, Ordering::Relaxed))
}

/// Explicit keyed wake state machine for terminal visual bell and cursor blink deadlines.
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
    Sync { now_clock: f64, want_due: Option<f64> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TerminalWakeEffect {
    None,
    Arm { key: WakeKey, due_clock: f64 },
    Cancel(WakeKey),
}

impl TerminalWakeState {
    fn step(&mut self, event: TerminalWakeEvent) -> TerminalWakeEffect {
        let TerminalWakeEvent::Sync { now_clock, want_due } = event;
        match (*self, want_due) {
            (Self::Idle, None) => TerminalWakeEffect::None,
            (Self::Armed { key, .. }, None) => {
                *self = Self::Idle;
                TerminalWakeEffect::Cancel(key)
            }
            (Self::Armed { due_clock: armed, .. }, Some(due_clock))
                if now_clock < armed && (armed - due_clock).abs() <= 1e-3 =>
            {
                TerminalWakeEffect::None
            }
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

thread_local! {
    static TERMINAL_WAKES: RefCell<Vec<(Weak<AtomicBool>, TerminalWakeState)>> =
        const { RefCell::new(Vec::new()) };
}

fn sync_terminal_wake(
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
        if clock_at > now_clock { clock_at } else { now_clock + 0.001 }
    });
    let ptr = Arc::as_ptr(dirty_flag);
    let effect = TERMINAL_WAKES.with(|cell| {
        let mut entries = cell.borrow_mut();
        entries.retain(|(weak, _)| weak.strong_count() > 0);
        if entries.capacity() > 16 && entries.len() <= 4 {
            entries.shrink_to(8);
        }
        if let Some((_, state)) = entries.iter_mut().find(|(w, _)| std::ptr::eq(w.as_ptr(), ptr)) {
            state.step(TerminalWakeEvent::Sync { now_clock, want_due })
        } else if want_due.is_some() {
            let mut state = TerminalWakeState::Idle;
            let effect = state.step(TerminalWakeEvent::Sync { now_clock, want_due });
            entries.push((Arc::downgrade(dirty_flag), state));
            effect
        } else {
            TerminalWakeEffect::None
        }
    });
    match effect {
        TerminalWakeEffect::None => {}
        TerminalWakeEffect::Arm { key, due_clock } => tx.wake_at_key(key, due_clock),
        TerminalWakeEffect::Cancel(key) => tx.cancel_wake(key),
    }
}

fn is_tab_shown(host: &dyn TerminalSurfaceHost, tab_id: &str) -> bool {
    idle_detach::with_panel_key(tab_id, |k| host.side_tab_visible(k))
        || grid::is_tab_narrow_shown(tab_id)
}

fn tab_needs_mount_sync(
    host: &dyn TerminalSurfaceHost,
    is_active_ws: bool,
    connection: u32,
    tab: &TerminalTab,
) -> bool {
    match tab.mount {
        mount::Mount::Live { .. } => matches!(tab.session.status(), SessionStatus::Failed(_)),
        mount::Mount::Failed { connection: was } => {
            connection > was || !is_active_ws || !is_tab_shown(host, &tab.id)
        }
        mount::Mount::Unmounted => {
            tab.session.wants_reattach() || (is_active_ws && is_tab_shown(host, &tab.id))
        }
    }
}

/// Steps each session terminal's [`mount::Mount`]: a failed one leaves once it doesn't show,
/// and showing an unmounted terminal again, writing to it, or the server reconnecting attaches it
/// anew. Quiet (and free of allocations) even when cold background workspaces hold unmounted tabs.
fn sync_terminal_mounts(host: &mut dyn TerminalSurfaceHost) -> bool {
    if host.is_story_stage() || host.live_server().is_none() {
        return false;
    }
    let connection = host.terminal_untracked().connections;
    let active_wk = idle_detach::active_workspace_key_ref(host);
    let needs_sync = host.terminal_untracked().workspaces.iter().any(|(wk, ws)| {
        let is_active = active_wk == Some(wk.as_str());
        ws.tabs.iter().any(|t| tab_needs_mount_sync(host, is_active, connection, t))
    });
    if !needs_sync {
        return false;
    }
    let Some((srv, observer)) = ops::live_terminals(host) else { return false };
    let routed = ops::active_terminal_workspace_key(host);
    let theme = host.terminal_theme(ops::terminal_dark(host));
    let mut attach = Vec::new();
    let mut changed = false;
    let ids: Vec<(String, String)> = host
        .terminal_untracked()
        .workspaces
        .iter()
        .flat_map(|(wk, ws)| ws.tabs.iter().map(|t| (wk.clone(), t.id.clone())))
        .collect();
    for (wk, id) in ids {
        let visible = routed.as_deref() == Some(wk.as_str()) && is_tab_shown(host, &id);
        let Some(tab) = ops::terminal_tab_mut(host, &wk, &id) else { continue };
        let shown = visible
            || (matches!(tab.mount, mount::Mount::Unmounted) && tab.session.wants_reattach());
        let event = if matches!(tab.mount, mount::Mount::Live { .. })
            && matches!(tab.session.status(), SessionStatus::Failed(_))
        {
            mount::MountEvent::Failed { shown, connection }
        } else {
            mount::MountEvent::Sync { shown, connection }
        };
        let before = tab.mount;
        let mut queued_attach = false;
        for effect in tab.mount.step(event) {
            match effect {
                mount::MountEffect::Mount => {
                    attach.push((wk.clone(), id.clone()));
                    queued_attach = true;
                }
                mount::MountEffect::Detach => {
                    if matches!(tab.backend, TabBackend::PersistentPty) {
                        if tab.session.detach(theme.clone()) {
                            tab.fit.set(mount::Fit::Unmeasured);
                            grid::evict_tab_rows_if_hidden(&tab.id);
                        } else {
                            tab.session.clear_failure();
                        }
                    }
                }
            }
        }
        if !queued_attach {
            changed |= tab.mount != before;
        }
    }
    for (wk, id) in attach {
        changed |= attach_terminal(host, srv.clone(), &wk, &id, observer, connection);
    }
    changed
}

/// A new attachment for terminal `id`, at the size its screen had. Returns `true` on success; on
/// spawn error transitions to `Mount::Failed` with the error text so the pane renders it without
/// spinning retries until the next server reconnect.
fn attach_terminal(
    host: &mut dyn TerminalSurfaceHost,
    srv: Server,
    wk: &str,
    id: &str,
    observer: bool,
    connection: u32,
) -> bool {
    let now = host.clock();
    let theme = host.terminal_theme(ops::terminal_dark(host));
    let waker = ops::terminal_waker(host);
    host.fetch_terminal_fonts_if_wasm();
    let Some(ws) = host.terminal_mut().workspaces.get_mut(wk) else { return false };
    let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == id) else { return false };
    let (cols, rows) = tab.session.grid_size();
    let config = TerminalConfig {
        cols,
        rows,
        theme,
        ..TerminalConfig::default()
    };
    match TerminalSession::spawn_persistent_pty(srv, id.to_owned(), config, observer, waker) {
        Ok(session) => {
            tab.session.reattach(session);
            grid::evict_tab_rows(id);
            tab.retained.reset_for_reattach();
            tab.fit = Cell::new(mount::Fit::Unmeasured);
            tab.drag = mount::TextDrag::Idle;
            tab.edge_scroll = None;
            ws.activity.step(idle_detach::ActivityEvent::RefreshedHidden { now });
            true
        }
        Err(err) => {
            tab.mount = mount::Mount::Failed { connection };
            tab.session.set_failure(err);
            false
        }
    }
}

#[inline]
fn ws_active_id(ws: &crate::TerminalWorkspace) -> Option<&str> {
    ws.active.as_deref().or_else(|| ws.tabs.first().map(|t| t.id.as_str()))
}

/// Unified focus predicate matching `render_terminal_pane` across wide side/split/bottom panes,
/// narrow mobile view, and Storybook stages.
fn tab_is_focused(
    host: &dyn TerminalSurfaceHost,
    wk: &str,
    ws: &crate::TerminalWorkspace,
    tab: &TerminalTab,
    side_focus: Option<&(String, String)>,
) -> bool {
    if host.is_story_stage() {
        return host.terminal_untracked().story.is_focused()
            && ws_active_id(ws) == Some(tab.id.as_str());
    }
    if host.is_window_blurred() {
        return false;
    }
    if grid::is_tab_narrow_shown(&tab.id) {
        return !host.is_composer_focused() && ws_active_id(ws) == Some(tab.id.as_str());
    }
    side_focus.is_some_and(|(fw, fid)| fw == wk && *fid == tab.id)
}

#[derive(Clone, Copy)]
enum PendingImeWake {
    None,
    At(f64),
    Cancel,
}

struct PendingTabCommit<'a> {
    tab: &'a TerminalTab,
    new_gen: Option<u64>,
    new_scrollbar: Option<terminal::ScrollbarSnapshot>,
    ime_next: Option<(ImeSyncState, PendingImeWake)>,
    screen_token: Option<RegionToken>,
    scrollbar_token: Option<RegionToken>,
}

/// Routes pure live PTY output and 2 Hz cursor blink updates atomically into each mounted tab's
/// `RetainedRegion` handles (`screen` + `scrollbar`) via `Tx::invalidate_region`.
///
/// Validates EVERY dirty tab before mutating any `Cell` or `Tx` wake, returning `true` only when
/// every visible dirty tab was spliced through its mounted `RetainedRegion` with zero outer
/// structural changes (so `poll_terminal` returns `false` and Rune skips root `App::view()`).
fn try_route_retained_updates(
    host: &dyn TerminalSurfaceHost,
    tx: &mut Tx,
    now: f64,
    blink_flipped: bool,
    side_focus: Option<&(String, String)>,
) -> bool {
    let pane = host.terminal_untracked();
    if pane.a11y_active.get() {
        return false;
    }
    let story = host.is_story_stage();
    let mut commits: Vec<PendingTabCommit<'_>> = Vec::new();

    for (wk, ws) in &pane.workspaces {
        let active_id = ws_active_id(ws);
        for tab in &ws.tabs {
            let cur_gen = tab.session.generation();
            let gen_changed = cur_gen != tab.retained.last_gen.get();
            let tab_focused = tab_is_focused(host, wk, ws, tab, side_focus);
            if !gen_changed && !(blink_flipped && tab_focused) {
                continue;
            }
            let mounted = tab.retained.both_mounted();
            let shown = mounted
                || is_tab_shown(host, &tab.id)
                || (story && active_id == Some(tab.id.as_str()));
            if !shown {
                commits.push(PendingTabCommit {
                    tab,
                    new_gen: Some(cur_gen),
                    new_scrollbar: None,
                    ime_next: None,
                    screen_token: None,
                    scrollbar_token: None,
                });
                continue;
            }
            if !mounted {
                return false;
            }
            if gen_changed {
                let snap = tab.session.peek();
                let rendered_ime = tab.retained.rendered_ime_pos();
                let outer = retained::compute_outer_stamp(tab, &snap, rendered_ime);
                if tab.retained.last_outer.get() != Some(outer) {
                    return false;
                }
                let mut next_ime = tab.retained.ime_sync.get();
                let ime_effects = if tab_focused && !snap.cursor.password_input {
                    let pos = retained::cursor_ime_cell(&snap);
                    next_ime.step(ImeSyncEvent::Observed { pos, now })
                } else {
                    next_ime.step(ImeSyncEvent::Hidden)
                };
                let mut ime_wake = PendingImeWake::None;
                for effect in ime_effects {
                    match effect {
                        retained::ImeSyncEffect::SyncFullRebuild => return false,
                        retained::ImeSyncEffect::WakeAt(due) => ime_wake = PendingImeWake::At(due),
                        retained::ImeSyncEffect::CancelWake => ime_wake = PendingImeWake::Cancel,
                    }
                }
                let sb_changed = snap.scrollbar != tab.retained.last_scrollbar.get();
                commits.push(PendingTabCommit {
                    tab,
                    new_gen: Some(cur_gen),
                    new_scrollbar: sb_changed.then_some(snap.scrollbar),
                    ime_next: Some((next_ime, ime_wake)),
                    screen_token: Some(tab.retained.screen.token()),
                    scrollbar_token: sb_changed.then(|| tab.retained.scrollbar.token()),
                });
            } else {
                commits.push(PendingTabCommit {
                    tab,
                    new_gen: None,
                    new_scrollbar: None,
                    ime_next: None,
                    screen_token: Some(tab.retained.screen.token()),
                    scrollbar_token: None,
                });
            }
        }
    }

    for commit in commits {
        if let Some((next_ime, wake)) = commit.ime_next {
            commit.tab.retained.ime_sync.set(next_ime);
            match wake {
                PendingImeWake::None => {}
                PendingImeWake::At(due) => tx.wake_at_key(retained::IME_SYNC_WAKE_KEY, due),
                PendingImeWake::Cancel => tx.cancel_wake(retained::IME_SYNC_WAKE_KEY),
            }
        }
        if let Some(sb) = commit.new_scrollbar {
            commit.tab.retained.last_scrollbar.set(sb);
        }
        if let Some(g) = commit.new_gen {
            commit.tab.retained.last_gen.set(g);
        }
        if let Some(token) = commit.screen_token {
            tx.invalidate_region(token);
        }
        if let Some(token) = commit.scrollbar_token {
            tx.invalidate_region(token);
        }
    }
    true
}

/// Drains worker updates, visual bell flashes, exited/recovered PTYs, and phase-locked cursor blink edges.
///
/// Pure PTY output ticks and 2 Hz cursor blink edges touch zero `Tracked<TerminalPane>` mutations,
/// route through mounted `RetainedRegion` handles via `Tx::invalidate_region`, and return `false`
/// so Rune splices only the terminal islands without running root `App::view()`.
pub fn poll_terminal(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    if host.terminal_untracked().focus_claim.is_pending() {
        for effect in host.terminal_mut().focus_claim.step(FocusClaimEvent::Poll) {
            match effect {
                FocusClaimEffect::FocusScreen => {
                    if tx.focused() != Some(grid::SCREEN_KEY)
                        && (host.is_story_stage()
                            || (!host.is_composer_focused() && host.is_side_focused()))
                    {
                        tx.focus_when_shown(grid::SCREEN_KEY, tx.focus_visible());
                    }
                }
            }
        }
    }
    if host.poll_story_variant() {
        return true;
    }

    // A session whose strip holds terminal tabs loads its terminals, so the tabs can show.
    let stored_tabs = !host.is_story_stage()
        && match host.active_session_id() {
            Some(id) => host.session_has_terminal_tabs(id),
            None => false,
        };
    if stored_tabs
        && let Some(wk) = ops::active_terminal_workspace_key(host)
        && !host.terminal_untracked().workspaces.contains_key(&wk)
        && !host.active_session_id().is_some_and(|id| ops::waits_for_folder(host, id))
        && (persist::ensure_terminal_workspace_hydrated(host, &wk)
            || host.terminal_untracked().workspaces.contains_key(&wk))
    {
        return true;
    }

    if !host.terminal_untracked().workspaces.is_empty() {
        let dark = ops::terminal_dark(host);
        let painted = Some(PaintedTheme {
            dark,
            theme: opencode_ui::themes::active(),
            generation: opencode_ui::themes::generation(),
        });
        if host.terminal_untracked().last_theme != painted {
            let theme = host.terminal_theme(dark);
            let pane = host.terminal_mut();
            pane.last_theme = painted;
            for ws in pane.workspaces.values_mut() {
                for tab in &mut ws.tabs {
                    tab.session.set_theme(theme.clone());
                }
            }
        }
    }

    let now = host.clock();
    let pty_dirty = host.terminal_untracked().dirty_flag.swap(false, Ordering::AcqRel);
    let mut needs_root_rebuild = false;

    if pty_dirty {
        let story = host.is_story_stage();
        let mut bell = false;
        let mut title_updates: Vec<(String, String, String)> = Vec::new();
        let mut to_remove: Vec<String> = Vec::new();

        // Drain worker events through an untracked shared reference so pure PTY output never
        // bumps `Tracked<TerminalPane>`.
        for (wk, ws) in &host.terminal_untracked().workspaces {
            for tab in &ws.tabs {
                for ev in tab.session.drain_events() {
                    match ev {
                        VtEvent::Bell => bell = true,
                        VtEvent::TitleChanged(new_title)
                            if !tab.custom_title
                                && !new_title.is_empty()
                                && tab.title != new_title =>
                        {
                            title_updates.push((wk.clone(), tab.id.clone(), new_title));
                        }
                        _ => {}
                    }
                }
                if matches!(tab.session.status(), SessionStatus::Exited { .. }) && !story {
                    to_remove.push(tab.id.clone());
                }
            }
        }

        if !title_updates.is_empty() {
            let pane = host.terminal_mut();
            for (wk, tid, new_title) in title_updates {
                if let Some(tab) = pane
                    .workspaces
                    .get_mut(&wk)
                    .and_then(|ws| ws.tabs.iter_mut().find(|t| t.id == tid))
                {
                    tab.title = new_title;
                }
            }
            persist::queue_terminal_title_save(host);
            needs_root_rebuild = true;
        }
        if !to_remove.is_empty() {
            for tid in to_remove {
                let _ = side_ops::remove_exited_pty(host, &tid);
            }
            needs_root_rebuild = true;
        }
        if bell {
            needs_root_rebuild = true;
            drop(host.terminal_mut().bell.step(BellEvent::Rang { now }));
        }
    }

    needs_root_rebuild |= sync_terminal_mounts(host);

    // Sample `side_ops::terminal_focus` once per poll pass and reuse it across `?1004` focus
    // reporting, cursor blink, and `try_route_retained_updates`.
    let has_workspaces = !host.terminal_untracked().workspaces.is_empty();
    let terminal_focus = if has_workspaces && !host.is_window_blurred() {
        side_ops::terminal_focus(host)
    } else {
        None
    };

    // Focus reports (`?1004`): the program hears its terminal gain and lose the keyboard, the
    // window's included (vim's FocusGained reloads a file the agent changed).
    let mut focus_gained = false;
    let mut focus_lost = false;
    if has_workspaces {
        for (wk, ws) in &host.terminal_untracked().workspaces {
            for tab in &ws.tabs {
                let has = terminal_focus.as_ref().is_some_and(|(fw, fid)| fw == wk && *fid == tab.id);
                if tab.focused.replace(has) != has {
                    focus_gained |= has;
                    focus_lost |= !has;
                    if tab.session.peek().focus_reporting {
                        tab.session
                            .write_bytes(if has { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
                    }
                    if !has {
                        let effects = tab.retained.step_ime(ImeSyncEvent::Hidden);
                        let _ = retained::apply_ime_effects(effects, tx);
                    }
                }
            }
        }
    }
    if focus_gained
        || (focus_lost && !matches!(host.terminal_untracked().blink_state(), CursorBlink::Lit { .. }))
    {
        host.terminal_untracked().reset_blink_untracked(now);
        needs_root_rebuild = true;
    }

    if host.terminal_untracked().bell.expired(now) {
        for effect in host.terminal_mut().bell.step(BellEvent::Tick { now }) {
            if matches!(effect, BellEffect::Expired) {
                needs_root_rebuild = true;
            }
        }
    }

    // Always step resting `terminal-ime` settle deadlines so expired `Pending` states never strand
    // behind a concurrent `needs_root_rebuild` event.
    for ws in host.terminal_untracked().workspaces.values() {
        for tab in &ws.tabs {
            if matches!(tab.retained.ime_sync.get(), ImeSyncState::Pending { .. }) {
                let effects = tab.retained.step_ime(ImeSyncEvent::Tick { now });
                if retained::apply_ime_effects(effects, tx) {
                    needs_root_rebuild = true;
                }
            }
        }
    }

    let side_focus = if host.is_story_stage() { None } else { terminal_focus.as_ref() };
    let mut blink_flipped = false;
    let mut blink_due = None;
    if has_workspaces {
        let blinks = host.terminal_untracked().workspaces.iter().any(|(wk, ws)| {
            ws.tabs.iter().any(|tab| {
                if !tab_is_focused(host, wk, ws, tab, side_focus) {
                    return false;
                }
                let c = tab.session.peek().cursor;
                c.visible && c.in_viewport && c.blinking
            })
        });

        if blinks {
            let blink = host.terminal_untracked().blink_state();
            if blink.flips_at(now) {
                for effect in host.terminal_untracked().step_blink_untracked(now) {
                    if matches!(effect, BlinkEffect::Redraw) {
                        blink_flipped = true;
                    }
                }
            }
            let blink = host.terminal_untracked().blink_state();
            if !blink.is_resting(now) {
                let dt = (now - blink.epoch()).max(0.0);
                blink_due = Some(blink.epoch() + ((dt * 2.0).floor() + 1.0) * 0.5);
            }
        }
    }

    let bell_due = match host.terminal_untracked().bell {
        Bell::Quiet => None,
        Bell::Ringing { until } => {
            let story = host.is_story_stage();
            let any_visible = host.terminal_untracked().workspaces.values().any(|ws| {
                let active_id = ws_active_id(ws);
                ws.tabs.iter().any(|tab| {
                    tab.retained.both_mounted()
                        || is_tab_shown(host, &tab.id)
                        || (story && active_id == Some(tab.id.as_str()))
                })
            });
            any_visible.then_some(until + 0.005)
        }
    };
    let want_due = match (bell_due, blink_due) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    sync_terminal_wake(&host.terminal_untracked().dirty_flag, now, want_due, tx);

    crate::memory::poll_hidden_grid_trim(host, tx);
    needs_root_rebuild |= idle_detach::poll_idle_detach(host, tx);

    if needs_root_rebuild {
        return true;
    }
    if pty_dirty || blink_flipped {
        return !try_route_retained_updates(host, tx, now, blink_flipped, side_focus);
    }
    false
}
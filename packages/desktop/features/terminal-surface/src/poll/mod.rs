//! Per-frame terminal polling: mount state machine syncing, worker event draining,
//! `?1004` focus reports, theme updates, visual bell timeout, phase-locked cursor blink,
//! explicit quiescence gating, and isolated `RetainedRegion` splice routing (`C5-Term`).

mod state;

use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::time::Duration;

use opencode_kit::client::Server;
use rune::time::Instant;
use rune::{RegionToken, Tx};
use terminal::{TerminalConfig, TerminalSession, VtEvent};

pub(crate) use self::state::SideVisCache;
use self::state::{
    ProbeOutcome, StatusCache, StatusKind, TerminalPollEvent, active_workspace_key_untracked,
    compute_poll_stamp, focus_matches, min_opt_f64, sample_side_focus, step_poll_state,
    sync_terminal_wake, try_skip_quiescent_poll, ws_active_id, ws_mount_flags,
};
use crate::retained::{self, ImeSyncEvent, ImeSyncState};
use crate::{
    Bell, BellEffect, BellEvent, BlinkEffect, CursorBlink, FocusClaimEffect, FocusClaimEvent,
    PaintedTheme, TabBackend, TerminalSurfaceHost, TerminalTab, grid, idle_detach, memory, mount,
    ops, persist, side_ops,
};

fn is_tab_shown(host: &dyn TerminalSurfaceHost, vis: &mut SideVisCache, tab_id: &str) -> bool {
    vis.is_visible(host, tab_id) || grid::is_tab_narrow_shown(tab_id)
}

/// Checks live visibility without `grid::is_tab_narrow_shown`'s 10 s eviction hold so hidden
/// narrow tabs detach immediately instead of retrying or remounting during that window.
#[allow(clippy::too_many_arguments)]
fn mount_event(
    host: &dyn TerminalSurfaceHost,
    vis: &mut SideVisCache,
    on_active_srv: bool,
    is_active_ws: bool,
    narrow_tab: bool,
    has_live: bool,
    window_visible: bool,
    connection: u32,
    now: Option<Duration>,
    tab: &TerminalTab,
    cached_status: Option<StatusKind>,
) -> Option<mount::MountEvent> {
    let mut shown = || is_active_ws && (narrow_tab || vis.is_visible(host, &tab.id));
    match tab.mount {
        mount::Mount::Live { connection: was }
        | mount::Mount::Retrying { connection: was, .. }
        | mount::Mount::Settling { connection: was, .. } => {
            let status = cached_status.unwrap_or_else(|| StatusKind::from(tab.session.status()));
            if status == StatusKind::Failed {
                let retryable = cfg!(target_arch = "wasm32")
                    && matches!(tab.backend, TabBackend::PersistentPty)
                    && tab.session.is_retryable_failure();
                // Keep `was` while offline so `Mount::step` never emits `Mount` without a server.
                let fail_conn = if has_live { connection } else { was };
                return Some(mount::MountEvent::Failed {
                    shown: shown(),
                    connection: fail_conn,
                    retryable,
                    now,
                });
            }
            match tab.mount {
                mount::Mount::Retrying { .. } | mount::Mount::Settling { .. }
                    if status == StatusKind::Exited => Some(mount::MountEvent::Exited),
                mount::Mount::Retrying { .. } if !shown() => Some(mount::MountEvent::Sync { shown: false, connection }),
                mount::Mount::Retrying { .. } if status == StatusKind::Connected => Some(mount::MountEvent::Connected { now }),
                mount::Mount::Settling { due, .. } if now.is_some_and(|n| n >= due) => Some(mount::MountEvent::Stable),
                _ => None,
            }
        }
        mount::Mount::Failed { connection: was }
        | mount::Mount::Backoff { connection: was, .. } => {
            if !shown() {
                Some(mount::MountEvent::Sync { shown: false, connection })
            } else if has_live && on_active_srv && connection > was {
                Some(mount::MountEvent::Sync { shown: true, connection })
            } else if has_live
                && on_active_srv
                && window_visible
                && matches!(tab.mount, mount::Mount::Backoff { due, .. } if now.is_some_and(|n| n >= due))
            {
                Some(mount::MountEvent::RetryDue)
            } else {
                None
            }
        }
        mount::Mount::Unmounted => {
            (has_live && ((on_active_srv && tab.session.wants_reattach()) || shown()))
                .then_some(mount::MountEvent::Sync { shown: true, connection })
        }
    }
}

/// Steps each session terminal's [`mount::Mount`]: a failed one leaves once it doesn't show,
/// visible web PTYs advance bounded retries and settling windows, and showing an unmounted
/// terminal again, writing to it, or the server reconnecting attaches it anew. Non-`Mount`
/// transitions still run while offline so hidden tabs detach and `Settling` never stalls.
fn sync_terminal_mounts(
    host: &mut dyn TerminalSurfaceHost,
    now_secs: f64,
    vis: &mut SideVisCache,
    statuses: &StatusCache,
) -> bool {
    if host.is_story_stage() {
        return false;
    }
    let now = Duration::try_from_secs_f64(now_secs).ok();
    let has_live = host.live_server().is_some();
    let active_srv = has_live.then(|| ops::server_id_str(host));
    let window_visible = host.terminal_window_visible();
    let narrow_active = host.narrow_terminal_active();
    let connection = host.terminal_untracked().connections;
    let active_root = host.active_session_id().map(|id| host.panel_root(id));
    let active_wk = active_workspace_key_untracked(host);
    let mut tab_idx = 0usize;
    let needs_sync = host.terminal_untracked().workspaces.iter().any(|(wk, ws)| {
        let (on_srv, is_active) = ws_mount_flags(wk, active_srv, active_root, active_wk);
        let active_tab = (is_active && narrow_active).then(|| ws_active_id(ws)).flatten();
        ws.tabs.iter().any(|t| {
            let cached_status = statuses.get(tab_idx);
            tab_idx += 1;
            let narrow_tab = active_tab == Some(t.id.as_str());
            mount_event(host, vis, on_srv, is_active, narrow_tab, has_live, window_visible, connection, now, t, cached_status).is_some()
        })
    });
    if !needs_sync {
        return false;
    }
    let active_root = active_root.map(str::to_owned);
    let live = ops::live_terminals(host);
    let has_live = live.is_some();
    let routed = has_live.then(|| ops::active_terminal_workspace_key(host)).flatten();
    let mut theme = None;
    let mut attach = Vec::new();
    let mut changed = false;
    let ids: Vec<(String, String)> = host
        .terminal_untracked()
        .workspaces
        .iter()
        .flat_map(|(wk, ws)| ws.tabs.iter().map(|t| (wk.clone(), t.id.clone())))
        .collect();
    for (wk, id) in ids {
        let (on_srv, is_active) = ws_mount_flags(
            &wk,
            live.as_ref().map(|(s, _)| s.base.as_str()),
            active_root.as_deref(),
            routed.as_deref(),
        );
        let event = host.terminal_untracked().workspaces.get(&wk).and_then(|ws| {
            let tab = ws.tabs.iter().find(|t| t.id == id)?;
            let narrow_tab = is_active && narrow_active && ws_active_id(ws) == Some(tab.id.as_str());
            mount_event(host, vis, on_srv, is_active, narrow_tab, has_live, window_visible, connection, now, tab, None)
        });
        let Some(event) = event else {
            continue;
        };
        let mut detach_tab = false;
        let Some(tab) = ops::terminal_tab_mut(host, &wk, &id) else {
            continue;
        };
        let before = tab.mount;
        let mut queued_attach = false;
        for effect in tab.mount.step(event) {
            match effect {
                mount::MountEffect::Mount => {
                    attach.push((wk.clone(), id.clone()));
                    queued_attach = true;
                }
                mount::MountEffect::Detach => detach_tab = true,
            }
        }
        if !queued_attach {
            changed |= tab.mount != before;
        }
        if detach_tab {
            let t = theme.get_or_insert_with(|| host.terminal_theme(ops::terminal_dark(host)));
            if let Some(tab) = ops::terminal_tab_mut(host, &wk, &id)
                && matches!(tab.backend, TabBackend::PersistentPty)
            {
                if tab.session.detach(t.clone()) {
                    tab.fit.set(mount::Fit::Unmeasured);
                    grid::evict_tab_rows_if_hidden(&tab.id);
                } else {
                    tab.session.clear_failure();
                }
            }
        }
    }
    if let Some((srv, observer)) = live {
        for (wk, id) in attach {
            changed |= attach_terminal(host, srv.clone(), &wk, &id, observer, connection);
        }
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
    let Some(ws) = host.terminal_mut().workspaces.get_mut(wk) else {
        return false;
    };
    let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == id) else {
        return false;
    };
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
            tab.drag.set(mount::TextDrag::Idle);
            tab.edge_scroll.set(None);
            ws.activity
                .step(idle_detach::ActivityEvent::RefreshedHidden { now });
            true
        }
        Err(err) => {
            tab.mount = mount::Mount::Failed { connection };
            tab.session.set_failure(err);
            false
        }
    }
}

/// Unified focus predicate matching `render_terminal_pane` across wide side/split/bottom panes,
/// narrow mobile view, and Storybook stages.
fn tab_is_focused(
    host: &dyn TerminalSurfaceHost,
    wk: &str,
    ws: &crate::TerminalWorkspace,
    tab: &TerminalTab,
    side_focus: Option<&str>,
    has_cached_rows: bool,
) -> bool {
    if host.is_story_stage() {
        return host.terminal_untracked().story.is_focused()
            && ws_active_id(ws) == Some(tab.id.as_str());
    }
    if host.is_window_blurred() {
        return false;
    }
    if (host.narrow_terminal_active() && active_workspace_key_untracked(host) == Some(wk))
        || (has_cached_rows && grid::is_tab_narrow_shown(&tab.id))
    {
        return !host.is_composer_focused() && ws_active_id(ws) == Some(tab.id.as_str());
    }
    focus_matches(host, side_focus, wk, &tab.id)
}

#[derive(Clone, Copy)]
enum PendingImeWake {
    None,
    At(f64),
    Cancel,
}

enum TabCommit<'a> {
    Hidden {
        tab: &'a TerminalTab,
        snap_gen: u64,
    },
    Blink(RegionToken),
    Content {
        tab: &'a TerminalTab,
        snap_gen: u64,
        scrollbar: Option<terminal::ScrollbarSnapshot>,
        ime: (ImeSyncState, PendingImeWake),
        screen: RegionToken,
        scrollbar_token: Option<RegionToken>,
        marks_token: Option<RegionToken>,
    },
}

/// Routes pure live PTY output and 2 Hz cursor blink updates atomically into each mounted tab's
/// `RetainedRegion` handles (`screen` + `scrollbar` + `marks`) via `Tx::invalidate_region`.
///
/// Validates EVERY dirty tab before mutating any `Cell` or `Tx` wake, returning `true` only when
/// every visible dirty tab was spliced through its mounted `RetainedRegion` with zero outer
/// structural changes (so `poll_terminal` returns `false` and Rune skips root `App::view()`).
fn try_route_retained_updates(
    host: &dyn TerminalSurfaceHost,
    tx: &mut Tx,
    now: f64,
    blink_flipped: bool,
    vis: &mut SideVisCache,
    has_cached_rows: bool,
) -> bool {
    let pane = host.terminal_untracked();
    if pane.a11y_active.get() {
        return false;
    }
    let story = host.is_story_stage();
    let mut commits: Vec<TabCommit<'_>> = Vec::new();
    for (wk, ws) in &pane.workspaces {
        let active_id = ws_active_id(ws);
        for tab in &ws.tabs {
            let cur_gen = tab.session.generation();
            let gen_changed = cur_gen != tab.retained.last_gen.get();
            if !gen_changed && !blink_flipped {
                continue;
            }
            let side_focus = if story { None } else { vis.focus_key() };
            let tab_focused = tab_is_focused(host, wk, ws, tab, side_focus, has_cached_rows);
            if !gen_changed && !tab_focused {
                continue;
            }
            let mounted = tab.retained.all_mounted();
            let shown = mounted
                || is_tab_shown(host, vis, &tab.id)
                || (story && active_id == Some(tab.id.as_str()));
            if !shown {
                commits.push(TabCommit::Hidden {
                    tab,
                    snap_gen: cur_gen,
                });
                continue;
            }
            if !mounted {
                return false;
            }
            if gen_changed {
                let snap = tab.session.peek();
                let outer = retained::compute_outer_stamp(
                    tab,
                    &snap,
                    tab.retained.rendered_ime_pos(),
                    false,
                );
                if tab.retained.last_outer.get() != Some(outer) {
                    return false;
                }
                let mut next_ime = tab.retained.ime_sync.get();
                let ime_effects = if tab_focused && !snap.cursor.password_input {
                    next_ime.step(ImeSyncEvent::Observed {
                        pos: retained::cursor_ime_cell(&snap, tab.retained.vis_rows.get()),
                        now,
                    })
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
                let marks_changed = retained::hash_marks(&snap, retained::tab_row_offset(tab, &snap)) != tab.retained.last_marks_hash.get();
                commits.push(TabCommit::Content {
                    tab,
                    snap_gen: cur_gen,
                    scrollbar: sb_changed.then_some(snap.scrollbar),
                    ime: (next_ime, ime_wake),
                    screen: tab.retained.screen.token(),
                    scrollbar_token: sb_changed.then(|| tab.retained.scrollbar.token()),
                    marks_token: marks_changed.then(|| tab.retained.marks.token()),
                });
            } else {
                commits.push(TabCommit::Blink(tab.retained.screen.token()));
            }
        }
    }

    for commit in commits {
        match commit {
            TabCommit::Hidden { tab, snap_gen } => tab.retained.last_gen.set(snap_gen),
            TabCommit::Blink(screen) => tx.invalidate_region(screen),
            TabCommit::Content {
                tab,
                snap_gen,
                scrollbar,
                ime: (next_ime, wake),
                screen,
                scrollbar_token,
                marks_token,
            } => {
                tab.retained.ime_sync.set(next_ime);
                match wake {
                    PendingImeWake::None => {}
                    PendingImeWake::At(due) => tx.wake_at_key(retained::IME_SYNC_WAKE_KEY, due),
                    PendingImeWake::Cancel => tx.cancel_wake(retained::IME_SYNC_WAKE_KEY),
                }
                if let Some(sb) = scrollbar {
                    tab.retained.last_scrollbar.set(sb);
                }
                tab.retained.last_gen.set(snap_gen);
                tx.invalidate_region(screen);
                if let Some(token) = scrollbar_token {
                    tx.invalidate_region(token);
                }
                if let Some(token) = marks_token {
                    tx.invalidate_region(token);
                }
            }
        }
    }
    true
}

/// Drains worker updates, visual bell flashes, exited/recovered PTYs, and phase-locked cursor blink edges.
///
/// Quiet idle frames short-circuit in `TerminalPollState::Quiescent` after a lock-free
/// structural/focus/visibility stamp check, skipping full mount, focus, IME, blink, hidden-grid
/// trim, and idle-detach passes, `session.peek()`/`status()` mutex locks, and `(ws_key, tab_id)`
/// allocations. Pure PTY output ticks and 2 Hz cursor blink edges touch zero `Tracked<TerminalPane>`
/// mutations, route through mounted `RetainedRegion` handles via `Tx::invalidate_region`, and return
/// `false` so Rune splices only the terminal islands without running root `App::view()`.
pub fn poll_terminal(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    let screen_focused = tx.focused() == Some(grid::SCREEN_KEY);
    let screen_focus_lost =
        host.terminal_untracked().sync_screen_focus(screen_focused) && !screen_focused;
    let stale_dismissed =
        crate::osc8::dismiss_stale(host, tx) | crate::paste::dismiss_stale(host, tx);
    let mut claim_ran = false;
    if host.terminal_untracked().focus_claim.is_pending() {
        claim_ran = true;
        for effect in host.terminal_mut().focus_claim.step(FocusClaimEvent::Poll) {
            if matches!(effect, FocusClaimEffect::FocusScreen)
                && tx.focused() != Some(grid::SCREEN_KEY)
                && (host.is_story_stage()
                    || (!host.is_composer_focused() && host.is_side_focused()))
            {
                tx.focus_when_shown(grid::SCREEN_KEY, tx.focus_visible());
            }
        }
    }
    if host.poll_story_variant() {
        step_poll_state(
            &host.terminal_untracked().dirty_flag,
            TerminalPollEvent::Invalidate,
        );
        return true;
    }

    let now = host.clock();
    let pty_peek = host.terminal_untracked().dirty_flag.load(Ordering::Acquire);
    let bell_ringing = !matches!(host.terminal_untracked().bell, Bell::Quiet);
    let mut vis = SideVisCache::default();
    let mut probe = try_skip_quiescent_poll(
        host,
        &mut vis,
        now,
        claim_ran
            || stale_dismissed
            || (screen_focus_lost && host.terminal_untracked().ctrl_latch.is_active()),
        pty_peek,
        bell_ringing,
    );
    if probe == ProbeOutcome::Skip {
        return false;
    }

    // A session whose strip holds terminal tabs loads its terminals, so the tabs can show.
    if active_workspace_key_untracked(host).is_none()
        && !host.is_story_stage()
        && let Some(id) = host.active_session_id()
        && host.session_has_terminal_tabs(id)
        && !ops::waits_for_folder(host, id)
        && let Some(wk) = ops::active_terminal_workspace_key(host)
        && (persist::ensure_terminal_workspace_hydrated(host, &wk)
            || host.terminal_untracked().workspaces.contains_key(&wk))
    {
        step_poll_state(
            &host.terminal_untracked().dirty_flag,
            TerminalPollEvent::Invalidate,
        );
        return true;
    }

    if !host.terminal_untracked().workspaces.is_empty() {
        let dark = host
            .terminal_untracked()
            .painted_dark
            .get()
            .unwrap_or_else(|| host.terminal_dark_default());
        let painted = Some(PaintedTheme {
            dark,
            theme: opencode_ui::themes::active(),
            generation: opencode_ui::themes::generation(),
        });
        if host.terminal_untracked().last_theme != painted {
            let theme = host.terminal_theme(dark);
            let pane = host.terminal_mut();
            pane.last_theme = painted;
            for tab in pane.workspaces.values_mut().flat_map(|ws| &mut ws.tabs) {
                tab.session.set_theme(theme.clone());
            }
        }
    }

    let pty_dirty = (pty_peek || host.terminal_untracked().dirty_flag.load(Ordering::Acquire))
        && host
            .terminal_untracked()
            .dirty_flag
            .swap(false, Ordering::AcqRel);
    let mut needs_root_rebuild = stale_dismissed;

    let mut statuses = StatusCache::default();
    if pty_dirty {
        let story = host.is_story_stage();
        let (mut bell, mut title_updates, mut to_remove) = (false, Vec::new(), Vec::new());
        // Drain worker events through an untracked shared reference so pure PTY output never
        // bumps `Tracked<TerminalPane>`.
        for (wk, ws) in &host.terminal_untracked().workspaces {
            for tab in &ws.tabs {
                for ev in tab.session.drain_events() {
                    match ev {
                        VtEvent::Bell => bell = true,
                        VtEvent::TitleChanged(t)
                            if !tab.custom_title && !t.is_empty() && tab.title != t =>
                        {
                            title_updates.push((wk.clone(), tab.id.clone(), t));
                        }
                        _ => {}
                    }
                }
                if !story {
                    if tab.session.is_attached() {
                        let kind = StatusKind::from(tab.session.status());
                        statuses.push(Some(kind));
                        if kind == StatusKind::Exited {
                            to_remove.push((wk.clone(), tab.id.clone()));
                        }
                    } else {
                        statuses.push(None);
                    }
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
            statuses.clear();
            for (wk, tid) in to_remove {
                let _ = side_ops::remove_exited_pty_in(host, Some(wk.as_str()), &tid);
            }
            vis.clear();
            probe = ProbeOutcome::RunUnsampled;
            needs_root_rebuild = true;
        }
        if bell {
            needs_root_rebuild = true;
            drop(host.terminal_mut().bell.step(BellEvent::Rang { now }));
        }
    }

    // Sample focused side-pane terminal once per poll pass so mount sync, `?1004` focus,
    // blink, hidden-grid trim, and settle stamp share one visibility cache.
    let has_workspaces = !host.terminal_untracked().workspaces.is_empty();
    if has_workspaces && probe == ProbeOutcome::RunUnsampled {
        vis.set_focus(sample_side_focus(host));
    } else if !has_workspaces {
        vis.clear();
    }

    needs_root_rebuild |= sync_terminal_mounts(host, now, &mut vis, &statuses);

    // Focus reports (`?1004`): the program hears its terminal gain and lose the keyboard, the
    // window's included (vim's FocusGained reloads a file the agent changed).
    let (mut focus_gained, mut focus_lost) = (false, false);
    if has_workspaces {
        let terminal_focus = vis.focus_key();
        for (wk, ws) in &host.terminal_untracked().workspaces {
            for tab in &ws.tabs {
                let has = focus_matches(host, terminal_focus, wk, &tab.id);
                if tab.focused.replace(has) != has {
                    focus_gained |= has;
                    focus_lost |= !has;
                    if tab.session.peek().focus_reporting {
                        tab.session.write_bytes(if has {
                            b"\x1b[I".to_vec()
                        } else {
                            b"\x1b[O".to_vec()
                        });
                    }
                    if !has {
                        let _ = retained::apply_ime_effects(
                            tab.retained.step_ime(ImeSyncEvent::Hidden),
                            tx,
                        );
                    }
                }
            }
        }
    }
    if focus_gained
        || (focus_lost
            && !matches!(
                host.terminal_untracked().blink_state(),
                CursorBlink::Lit { .. }
            ))
    {
        host.terminal_untracked().reset_blink_untracked(now);
        needs_root_rebuild = true;
    }

    if host.terminal_untracked().ctrl_latch.is_active() {
        let active_bar_mounted = crate::touch_keys::is_bar_active(host)
            && active_workspace_key_untracked(host).is_some_and(|wk| {
                host.terminal_untracked()
                    .workspaces
                    .get(wk)
                    .is_some_and(|ws| ws.failure.is_none() && !ws.tabs.is_empty())
            });
        if !active_bar_mounted
            || host.is_window_blurred()
            || host.is_composer_focused()
            || focus_lost
            || screen_focus_lost
        {
            needs_root_rebuild |= crate::touch_keys::reset_ctrl_latch(host);
        }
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
    let window_visible = host.terminal_window_visible();
    let has_live = window_visible && !host.is_story_stage() && host.live_server().is_some();
    let mut retry_due = None;
    let mut ime_due = None;
    for tab in host
        .terminal_untracked()
        .workspaces
        .values()
        .flat_map(|ws| &ws.tabs)
    {
        if window_visible {
            let due = match tab.mount {
                mount::Mount::Backoff { due, .. } if has_live => Some(due.as_secs_f64()),
                mount::Mount::Settling { due, .. } => Some(due.as_secs_f64()),
                _ => None,
            };
            retry_due = min_opt_f64(retry_due, due);
        }
        if matches!(tab.retained.ime_sync.get(), ImeSyncState::Pending { .. }) {
            if retained::apply_ime_effects(tab.retained.step_ime(ImeSyncEvent::Tick { now }), tx) {
                needs_root_rebuild = true;
            }
            if let ImeSyncState::Pending { settle_at, .. } = tab.retained.ime_sync.get() {
                ime_due = min_opt_f64(ime_due, Some(settle_at));
            }
        }
    }

    let story = host.is_story_stage();
    let has_cached_rows = grid::has_cached_rows();
    let (mut blink_flipped, mut blink_due) = (false, None);
    if has_workspaces {
        let side_focus = if story { None } else { vis.focus_key() };
        let blinks = host.terminal_untracked().workspaces.iter().any(|(wk, ws)| {
            ws.tabs.iter().any(|tab| {
                tab_is_focused(host, wk, ws, tab, side_focus, has_cached_rows) && {
                    let c = tab.session.peek().cursor;
                    c.visible && c.in_viewport && c.blinking
                }
            })
        });
        if blinks {
            if host.terminal_untracked().blink_state().flips_at(now) {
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

    memory::poll_hidden_grid_trim(host, tx, &mut vis);
    needs_root_rebuild |= idle_detach::poll_idle_detach(host, tx);

    let bell_due = match host.terminal_untracked().bell {
        Bell::Quiet => None,
        Bell::Ringing { until } => {
            let any_visible = host.terminal_untracked().workspaces.values().any(|ws| {
                let active_id = ws_active_id(ws);
                ws.tabs.iter().any(|tab| {
                    tab.retained.all_mounted()
                        || is_tab_shown(host, &mut vis, &tab.id)
                        || (story && active_id == Some(tab.id.as_str()))
                })
            });
            any_visible.then_some(until + 0.005)
        }
    };
    let idle_detach_due = match &host.terminal_untracked().idle_detach {
        idle_detach::IdleDetach::Idle => None,
        idle_detach::IdleDetach::Waiting { due_at } => Some(*due_at),
        idle_detach::IdleDetach::Flushing {
            next_check,
            deadline,
            ..
        } => Some((*next_check).min(*deadline)),
    };
    let grid_trim_at = match host.terminal_untracked().grid_trim {
        memory::GridTrim::Clean => None,
        memory::GridTrim::Waiting { trim_at } => Some(trim_at),
    };
    // Map `grid_trim_at` onto `host.clock()` with a +5 ms margin so keyed wakes survive
    // `Instant` vs `tx.clock()` skew and intervening frames without stranding hidden `GRID_ROWS`.
    let grid_trim_due = grid_trim_at
        .map(|at| now + at.saturating_duration_since(Instant::now()).as_secs_f64() + 0.005);
    let maintenance_due = min_opt_f64(retry_due, min_opt_f64(idle_detach_due, grid_trim_due));
    let want_due = min_opt_f64(min_opt_f64(bell_due, blink_due), maintenance_due);
    sync_terminal_wake(&host.terminal_untracked().dirty_flag, now, want_due, tx);

    let rebuild = if needs_root_rebuild {
        true
    } else if pty_dirty || blink_flipped {
        !try_route_retained_updates(
            host,
            tx,
            now,
            blink_flipped,
            &mut vis,
            grid::has_cached_rows(),
        )
    } else {
        false
    };

    let event = if !rebuild && !pty_dirty && matches!(host.terminal_untracked().bell, Bell::Quiet) {
        let probe = compute_poll_stamp(host, &mut vis, now);
        if probe.block_settle {
            TerminalPollEvent::Invalidate
        } else {
            let next_clock_due = min_opt_f64(min_opt_f64(blink_due, ime_due), maintenance_due);
            TerminalPollEvent::Settle {
                stamp: probe.stamp,
                next_clock_due,
                grid_trim_at,
            }
        }
    } else {
        TerminalPollEvent::Invalidate
    };
    step_poll_state(&host.terminal_untracked().dirty_flag, event);
    rebuild
}

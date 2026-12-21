//! Tearing a tab out into a window of its own. Desktop's strip keeps a drag inside it, so this
//! is the browser's gesture, carried out in Kit's motion: pull a tab off the strip and a window
//! opens with it under the pointer, the tab where the pointer holds it, and follows the pointer
//! while the button stays down. Bring it back to the strip and the window goes; let go over
//! another window's strip and the tab moves into that strip, into the gap it opened; let go over
//! another window anywhere else and the tab joins the end of its strip; let go on the desktop
//! and the new window stays, in front. The window opens inactive, so the strip that holds the
//! press keeps it to the end.
//!
//! A window's only tab tears out too while another window is open, so a torn-out tab can go
//! back: the window it leaves empty closes, and let go on the desktop, the window moves there
//! instead.

/// Browsers run single-window, so tab tear-out is disabled on `wasm32`.
#[cfg(target_arch = "wasm32")]
impl crate::App {
    #[inline]
    pub(crate) fn can_tear(&self) -> bool {
        false
    }

    #[inline]
    pub(crate) fn tear_move(&mut self, _m: rune_kit::shell::TabTearMove, _tx: &mut rune::Tx) {}

    #[inline]
    pub(crate) fn tear_release(&mut self, _t: rune_kit::shell::TabTearOut, _tx: &mut rune::Tx) {}

    #[inline]
    pub(crate) fn tear_back(&mut self) {}
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use rune::{AppHandle, Tx, WindowHandle};
    use rune_kit::shell::{TabTearMove, TabTearOut};
    use session_view::composer::mode::{Event as ModeEvent, Mode as ComposerMode};

    use opencode_feature_windows::placement::Placement;

    use super::super::open::{Seed, open};
    use super::super::store::{self, Frame};
    use super::super::Window;
    use crate::App;
    use crate::tabs::Tab;

    /// A tab on its way out of this window.
    #[derive(Default)]
    pub enum Tear {
        #[default]
        Idle,
        Out(Out),
    }

    impl Tear {
        /// Whether `(server, id)` (`draft = true` for a draft tab) is currently torn out in flight.
        pub fn dragging(&self, server: &opencode_kit::servers::ServerKey, id: &str, draft: bool) -> bool {
            matches!(self, Self::Out(out) if out.tab.is_draft() == draft && out.tab.is(server, id))
        }
    }

    pub struct Out {
        tab: Tab,
        /// The new window's id and handle.
        id: String,
        handle: WindowHandle,
        /// The pointer from the new window's top-left, in desktop pixels.
        offset: (i32, i32),
        /// The window whose strip is under the pointer, where letting go would put the tab: its
        /// strip opens a gap there, and the tab's own window hides meanwhile.
        over: Option<Over>,
        /// The window's only tab: letting go on the desktop moves the window rather than splitting it.
        lone: bool,
        /// The preview is a macOS full-screen auxiliary over a full-screen source; when the tab
        /// stays, the preview is replaced by a normal window rather than promoted as auxiliary.
        auxiliary: bool,
        /// Other windows visible on screen when the tear started: only these are drop targets
        /// (windows on another Space stay out even if their frames overlap the pointer). The
        /// snapshot is not rechecked during the drag: the preview covering a target makes macOS
        /// report it occluded, which must not drop it as a target (minimized still excludes).
        visible: Vec<String>,
    }

    impl Out {
        /// Conceals the preview while it is over a drop target so the gap shows through, keeping
        /// the window ordered in and its drag alive. Called on the transitions of `over` (the
        /// only record of concealment). Falls back to hide/show where concealment is
        /// unavailable or the native window isn't visible yet.
        fn set_hidden(&mut self, hidden: bool) {
            if !self.handle.set_concealed(hidden) {
                if hidden {
                    self.handle.hide();
                } else {
                    self.handle.show();
                }
            }
        }

        fn reveal(&mut self) {
            self.set_hidden(false);
        }
    }

    /// Another window's strip with a gap open for the torn tab, and where the pointer last was on it.
    struct Over {
        id: String,
        app: AppHandle<App>,
        at: [f32; 2],
    }

    /// Another window under a desktop point: its id, handle and app, and the point in its window
    /// points when it's over the strip (`None` over the rest of the window).
    struct Target {
        id: String,
        handle: WindowHandle,
        app: AppHandle<App>,
        at: Option<[f32; 2]>,
    }

    impl App {
        /// The strip's tear-out gesture, on each move while the button is down.
        pub(crate) fn tear_move(&mut self, m: TabTearMove, tx: &mut Tx) {
            let Some(point) = m.screen_point else { return };
            match (matches!(self.window.tear, Tear::Out(_)), m.torn) {
                (false, true) => self.tear_open(&m, point),
                (true, true) => self.tear_follow(point),
                (true, false) => self.tear_back(),
                (false, false) => {}
            }
            tx.live_only();
        }

        /// The torn tab's window under the pointer; hidden while the pointer is over another
        /// window's strip, where letting go would put the tab and that strip opens a gap for it.
        fn tear_follow(&mut self, point: (i32, i32)) {
            let me = self.window.id.clone();
            let Tear::Out(out) = &mut self.window.tear else { return };
            out.handle.set_position((point.0 - out.offset.0, point.1 - out.offset.1));
            // Over another window's body the tab's window stays in sight: no gap shows where it goes.
            let over_id = out.over.as_ref().map(|o| o.id.as_str());
            let target = target(point, &[&me, &out.id], &out.visible, over_id).and_then(|t| Some((t.at?, t)));
            if target.is_some() != out.over.is_some() {
                out.set_hidden(target.is_some());
            }
            if out.over.as_ref().is_some_and(|o| target.as_ref().is_none_or(|(_, t)| t.id != o.id)) {
                close_gap(out.over.take());
            }
            let Some((at, t)) = target else { return };
            // The gap follows the pointer along the strip; a move within a point changes nothing.
            if out.over.as_ref().is_some_and(|o| (o.at[0] - at[0]).abs() < 1.0 && (o.at[1] - at[1]).abs() < 1.0) {
                return;
            }
            let tab = out.tab.clone();
            t.app.update_if(move |a, tx| a.tab_incoming(Some((&tab, at)), tx));
            out.over = Some(Over { id: t.id, app: t.app, at });
        }

        /// The button came up with the tab off the strip.
        pub(crate) fn tear_release(&mut self, t: TabTearOut, tx: &mut Tx) {
            // Where it let go is unknown: the tab stays here, and a window following it goes.
            let Some(point) = t.screen_point else { return self.tear_back() };
            let mut out = match std::mem::take(&mut self.window.tear) {
                Tear::Out(out) => out,
                // No window followed the pointer: open one where it let go.
                Tear::Idle => {
                    let Some(tab) = self.tab(&t.id).cloned() else { return };
                    let visible = visible_target_ids(&self.window.id);
                    if let Some(target) = target(point, &[&self.window.id], &visible, None) {
                        return self.move_tab_to(tab, target, tx);
                    }
                    // The only tab, let go on the desktop: its window is already its own.
                    if self.tabs.len() < 2 {
                        return;
                    }
                    let Some((frame, _)) = self.torn_frame(point, [0.0, 0.0]) else { return };
                    self.open_moved_tab(tab, frame, tx);
                    return;
                }
            };
            let over_id = out.over.as_ref().map(|o| o.id.as_str());
            match target(point, &[&self.window.id, &out.id], &out.visible, over_id) {
                Some(target) => {
                    let _ = out.handle.set_concealed(true);
                    out.handle.close();
                    if out.over.as_ref().is_some_and(|o| o.id != target.id) {
                        close_gap(out.over.take());
                    }
                    // A release that lands on the strip without a prior move still gets the
                    // sidebar's exact landing slot and gap state.
                    if let Some(at) = target.at {
                        let tab = out.tab.clone();
                        target.app.update_if(move |a, tx| a.tab_incoming(Some((&tab, at)), tx));
                    }
                    self.move_tab_to(out.tab, target, tx);
                }
                // The only tab: its window goes where the tab's is, as a browser's moves with it.
                None if out.lone => {
                    close_gap(out.over.take());
                    if let (Some(p), Some(me)) = (out.handle.placement(), super::super::handle(&self.window.id)) {
                        me.set_position(p.position);
                        me.focus();
                    }
                    let _ = out.handle.set_concealed(true);
                    out.handle.close();
                }
                None => {
                    let was_over = out.over.is_some();
                    close_gap(out.over.take());
                    if out.auxiliary {
                        self.replace_auxiliary(&out, tx);
                    } else {
                        // The tab stays in a window of its own.
                        if was_over {
                            out.reveal();
                        }
                        // Promote only while the preview window is still alive; if it failed or
                        // closed before release, keep the source tab intact.
                        if super::super::keep_torn(&out.id, &out.handle) {
                            out.handle.focus();
                            self.tab_moved_out(&out.tab.uid(), tx);
                        }
                    }
                }
            }
        }

        /// A preview over a full-screen source is an auxiliary window, not a standalone one.
        /// Close it and open a normal window where it was dropped.
        fn replace_auxiliary(&mut self, out: &Out, tx: &mut Tx) {
            let frame = self.replacement_frame(out);
            let _ = out.handle.set_concealed(true);
            out.handle.close();
            let Some(frame) = frame else { return };
            self.open_moved_tab(out.tab.clone(), frame, tx);
        }

        /// Moves `tab` into a new normal window at `frame`, leaving it here if the window does not
        /// open.
        fn open_moved_tab(&mut self, tab: Tab, frame: Frame, tx: &mut Tx) {
            self.leave_session_queue_edit(&tab.id);
            let seed = Seed::from(self, vec![tab.clone()], tab.route());
            if open(self, seeded(seed), Some(frame), false).is_some() {
                self.tab_moved_out(&tab.uid(), tx);
            }
        }

        /// `poll`: a gesture that ended without a release (Escape, the window losing focus) takes
        /// its window back. Sidebar rows keep their tear state in `sections::Live::tearing`,
        /// not `gestures.tab_drag`, so check both before closing the preview.
        pub(crate) fn poll_tear(&mut self) {
            if matches!(self.window.tear, Tear::Out(_))
                && !self.gestures.tab_drag.torn_out()
                && !crate::tabs::sections::torn_out(self)
            {
                self.tear_back();
            }
        }

        /// The tab is back on the strip: its window goes, and a gap it opened in another closes.
        pub(crate) fn tear_back(&mut self) {
            if let Tear::Out(out) = std::mem::take(&mut self.window.tear) {
                let _ = out.handle.set_concealed(true);
                out.handle.close();
                close_gap(out.over);
            }
        }

        /// Pulled off the strip: a window opens with the tab, under the pointer, inactive, as wide
        /// and tall as this one.
        fn tear_open(&mut self, m: &TabTearMove, point: (i32, i32)) {
            if !self.can_tear() {
                return;
            }
            let lone = self.tabs.len() == 1;
            let Some(tab) = self.tab(&m.id).cloned() else { return };
            let Some((frame, offset)) = self.torn_frame(point, m.grab) else { return };
            self.leave_session_queue_edit(&tab.id);
            let seed = Seed::from(self, vec![tab.clone()], tab.route());
            let mut w = seeded(seed);
            w.life = super::super::life::Life::Torn;
            // While the source (or another visible window on its display) is fullscreen, macOS
            // gives an ordinary new window its own Space. The preview joins the full-screen Space
            // as an auxiliary window instead.
            let me = super::super::handle(&self.window.id).and_then(|h| h.placement());
            let others = super::super::saved_window_targets(&[&self.window.id]);
            let visible: Vec<String> = others.iter().filter(|w| w.visible).map(|w| w.id.clone()).collect();
            let auxiliary = cfg!(target_os = "macos")
                && me.as_ref().is_some_and(|m| {
                    m.full_screen
                        || others.iter().any(|w| {
                            w.visible && w.handle.placement().is_some_and(|p| {
                                p.full_screen
                                    && match (p.display, m.display) {
                                        (Some(a), Some(b)) => a == b,
                                        (None, None) => true,
                                        _ => false,
                                    }
                            })
                        })
                });
            w.torn_auxiliary = auxiliary;
            let id = w.id.clone();
            let Some(handle) = open(self, w, Some(frame), true) else { return };
            self.gestures.tab_drag.hand_off();
            self.window.tear = Tear::Out(Out { tab, id, handle, offset, over: None, lone, auxiliary, visible });
        }

        /// Where a kept torn tab's normal replacement window opens on a full-screen Space: the
        /// source's pre-full-screen size (not the full-screen preview size), clamped on screen so
        /// its sidebar stays reachable for tearing back in.
        fn replacement_frame(&self, out: &Out) -> Option<Frame> {
            let p = out.handle.placement()?;
            let src = super::super::handle(&self.window.id).and_then(|h| h.placement());
            let mut frame = Frame {
                x: Some(p.position.0),
                y: Some(p.position.1),
                width: p.content_size.0,
                height: p.content_size.1,
                ..Frame::default()
            };
            if src.as_ref().is_some_and(|s| s.full_screen)
                && let Placement::Placed { normal, .. } = self.window.placement.get()
                && normal.size.0 > 0
                && normal.size.1 > 0
            {
                frame.width = normal.size.0;
                frame.height = normal.size.1;
            }
            if let Some(((dx, dy), (dw, dh))) = p.display {
                frame.width = frame.width.min(dw.max(1));
                frame.height = frame.height.min(dh.max(1));
                let xmax = dx + dw as i32 - frame.width as i32;
                let ymax = dy + dh as i32 - frame.height as i32;
                frame.x = Some(p.position.0.clamp(dx, xmax.max(dx)));
                frame.y = Some(p.position.1.clamp(dy, ymax.max(dy)));
            }
            Some(frame)
        }

        /// Where a window showing the torn tab goes so the pointer at `point` holds it at `grab`
        /// (points in the tab) as it held it here: the tab leads the new window's strip. And the
        /// pointer's offset from the window's top-left.
        fn torn_frame(&self, point: (i32, i32), grab: [f32; 2]) -> Option<(Frame, (i32, i32))> {
            let p = super::super::handle(&self.window.id)?.placement()?;
            let strip = self.window.strip.unwrap_or([0.0; 4]);
            let scale = p.scale as f32;
            let inset = (p.content_position.0 - p.position.0, p.content_position.1 - p.position.1);
            let zoom = self.effective_zoom();
            let x = ((strip[0] + grab[0] * zoom) * scale).round() as i32 + inset.0;
            let y = ((strip[1] + grab[1] * zoom) * scale).round() as i32 + inset.1;
            let frame = Frame { x: Some(point.0 - x), y: Some(point.1 - y), width: p.content_size.0, height: p.content_size.1, ..Frame::default() };
            Some((frame, (x, y)))
        }

        /// Whether a tab can leave the strip for a window of its own or another window's strip:
        /// one of several, or the only one while another window is open to take it.
        pub(crate) fn can_tear(&self) -> bool {
            self.persists() && (self.tabs.len() > 1 || (self.tabs.len() == 1 && self.other_windows()))
        }

        /// Sends `tab` to the window under the pointer, where it joins the strip, and drops it here.
        fn move_tab_to(&mut self, tab: Tab, target: Target, tx: &mut Tx) {
            self.leave_session_queue_edit(&tab.id);
            let draft = (self.draft_text(&tab.id), self.draft_parked(&tab.id), self.draft_mode(&tab.id));
            let id = tab.uid();
            let at = target.at;
            target.app.update(move |a, tx| a.receive_tab_with_mode(tab, draft, at, tx));
            target.handle.focus();
            self.tab_left(&id, tx);
        }

        /// Tab `id` went to another window; a window it leaves with no tabs closes.
        pub(crate) fn tab_left(&mut self, id: &str, tx: &mut Tx) {
            self.tab_moved_out(id, tx);
            if self.tabs.is_empty() {
                // Skip the closing window's fade so the tab appears to move without a ghost.
                if let Some(handle) = super::super::handle(&self.window.id) {
                    let _ = handle.set_concealed(true);
                }
                tx.close_window();
            }
        }

        /// A tab dragged from another window is over this window's strip at `at` (window points), or
        /// left it (`incoming = None`): the strip opens a gap where it would land.
        pub(crate) fn tab_incoming(&mut self, incoming: Option<(&Tab, [f32; 2])>, tx: &mut Tx) -> bool {
            if crate::tabs::sections::on(self) {
                return match incoming {
                    Some((tab, at)) => crate::tabs::sections::incoming_set(self, tab, at, tx),
                    None => crate::tabs::sections::incoming_leave(self, tx),
                };
            }
            let at = incoming.map(|(_, at)| at);
            let open = self.gestures.tab_drag.incoming_slot().is_some();
            // The strip lays out in the view's points, the window's over its zoom.
            let zoom = self.effective_zoom();
            self.gestures.tab_drag.set_incoming(at.map(|a| a.map(|v| v / zoom)));
            if !open && at.is_none() {
                tx.live_only();
                return false;
            }
            true
        }

        /// A tab dropped onto this window from another: on the strip at `at` (window points), into
        /// the gap the strip opened for it, found from its own tabs, or where `at` falls when the strip
        /// never opened one (a drop with no window following the pointer); anywhere else, at the end.
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        pub(crate) fn receive_tab(&mut self, tab: Tab, draft: (Option<String>, Option<crate::restore::Parked>), at: Option<[f32; 2]>, tx: &mut Tx) {
            self.receive_tab_with_mode(tab, (draft.0, draft.1, ComposerMode::Normal), at, tx);
        }

        fn receive_tab_with_mode(
            &mut self,
            tab: Tab,
            draft: (Option<String>, Option<crate::restore::Parked>, ComposerMode),
            at: Option<[f32; 2]>,
            tx: &mut Tx,
        ) {
            let (text, parked, mode) = draft;
            let already_shown = self.kernel.slots.get(&crate::restore::RESTORE).shown.as_deref() == Some(tab.id.as_str());
            if already_shown {
                // Drop the currently shown composer draft (`shown = None`, clearing stale text,
                // attachments, and quotes) so `select_tab` -> `show_draft()` hydrates the incoming
                // draft and mode cleanly even when the target window already displays this tab.
                self.leave_session_queue_edit(&tab.id);
                self.drop_shown_draft();
            }
            {
                let r = self.kernel.slots.get_mut(&crate::restore::RESTORE);
                r.clear_draft_memory(&tab.id);
                if let Some(text) = text {
                    r.set_draft_text(tab.id.clone(), text);
                    if !tab.is_draft() { r.set_draft_owner(tab.id.clone(), tab.server.clone()); }
                }
                if let Some(parked) = parked {
                    r.parked.insert(tab.id.clone(), parked);
                }
            }
            // Restore composer mode (`Mode::Normal` or `Mode::Shell`) before `select_tab` swaps
            // the draft in, matching `App::plant` (`open.rs`), so dropping a shell-mode tab onto
            // another window never turns a shell command into an AI prompt (and vice versa).
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(tab.id.clone(), mode);
            let drop = crate::tabs::sections::take_incoming_drop(self, tx);
            let slot = self.gestures.tab_drag.incoming_slot();
            self.gestures.tab_drag.set_incoming(None);
            let uid = tab.uid_str();
            if !self.tabs.iter().any(|t| t.uid_eq(uid)) {
                if let Some(drop) = drop {
                    self.tabs.push(tab.clone());
                    crate::tabs::sections::land(self, &[uid.to_owned()], &drop);
                } else {
                    let index = slot.or_else(|| at.map(|at| self.drop_index(at))).unwrap_or(self.tabs.len()).min(self.tabs.len());
                    self.tabs.insert(index, tab.clone());
                }
            }
            self.select_tab(uid, tx);
            if already_shown {
                let _ = self.show_draft();
                if self.kernel.slots.get(&crate::add_menu::ADD_MENU).mode != mode {
                    self.composer_mode(ModeEvent::Synced(mode));
                }
            }
            self.save_tabs();
        }

        /// The strip place a point lands on, every tab taken as long as the strip's longest: the
        /// slot whose middle it passed.
        fn drop_index(&self, at: [f32; 2]) -> usize {
            let n = self.tabs.len();
            let Some(r) = self.window.strip.filter(|_| n > 0) else { return n };
            let vertical = self.tab_layout().has_sidebar();
            let (from, span, most) = if vertical { (r[1], r[3], 31.0) } else { (r[0], r[2], 230.0) };
            let pitch = (span / n as f32).min(most * self.effective_zoom()).max(1.0);
            let along = if vertical { at[1] } else { at[0] };
            (((along - from) / pitch).round().max(0.0) as usize).min(n)
        }

        /// Tab `key` (`App::tab_at`) went to another window: it leaves this strip without a closed-tab entry, and its
        /// words go with it.
        fn tab_moved_out(&mut self, key: &str, tx: &mut Tx) {
            let Some(i) = self.tab_at(key) else { return };
            let shown = self.current_tab().as_deref() == Some(self.tabs[i].uid_str());
            // Collect and close browser tabs owned by the moved-out session (and its non-tabbed
            // subagents) BEFORE `self.tabs.remove(i)` so `panel_root` resolves subagent strips cleanly
            // and without polluting `ClosedSideTab` (`⇧⌘T`) history.
            let server = self.tabs[i].server.clone();
            let id = self.tabs[i].id.clone();
            let moved_sids: Vec<String> = self
                .workspace_panes
                .browser
                .session_tabs
                .keys()
                .filter(|(srv, sid)| {
                    *srv == server
                        && (sid.as_str() == id.as_str()
                            || (crate::session_state::tab_root_of(self, &server, sid).as_ref() == id.as_str()
                                && !self.tabs.iter().any(|t| !t.is_draft() && t.server == server && t.id == sid.as_str())))
                })
                .map(|(_, sid)| sid.clone())
                .collect();
            for sid in moved_sids {
                self.close_browser_tabs_for_session(&server, &sid);
            }
            let id = self.tabs.remove(i).into_id();
            self.leave_session_queue_edit(&id);
            self.kernel.slots.get_mut(&crate::restore::RESTORE).clear_draft_memory(&id);
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(id, session_view::composer::mode::Mode::Normal);
            if shown {
                self.drop_shown_draft();
                match self.tabs.get(i).or_else(|| self.tabs.get(i.wrapping_sub(1))).map(Tab::uid) {
                    Some(next) => self.select_tab(&next, tx),
                    None => self.go_home(tx),
                }
            }
            // The tab lives on in its new window: sync `seen` so the next sections poll does not
            // read it as closed here and pull it (a draft) from the shared sections doc.
            crate::tabs::sections::sync_seen(self);
            self.save_tabs();
        }
    }

    /// The strip `over` opened a gap in closes it: the tab went elsewhere.
    fn close_gap(over: Option<Over>) {
        if let Some(o) = over {
            o.app.update_if(|a, tx| a.tab_incoming(None, tx));
        }
    }

    /// Other windows visible on screen right now, for a release that finds no preview in flight.
    fn visible_target_ids(exclude_id: &str) -> Vec<String> {
        super::super::saved_window_targets(&[exclude_id])
            .into_iter()
            .filter(|w| w.visible)
            .map(|w| w.id)
            .collect()
    }

    /// A new window holding what `seed` moves.
    fn seeded(seed: Seed) -> Window {
        let mut w = Window::new(store::new_id(), false);
        w.seed = Some(seed);
        w
    }

    /// The front-most window in `visible` (other than `skip`) under desktop point `point`
    /// (`at` set when the point is on its strip). `visible` is the caller's snapshot: the windows
    /// visible when a tear started for a drag in flight (not rechecked live, so the preview
    /// occluding a target does not drop it), or the windows visible right now for a release with
    /// no preview. Minimized windows are excluded either way. `over` is the strip currently
    /// targeted, which keeps a 12 pt leaving slack against pointer jitter while new strips
    /// enter at 0 pt. `placement()` here is during the drag gesture, not a stationary poll.
    fn target(point: (i32, i32), skip: &[&str], visible: &[String], over: Option<&str>) -> Option<Target> {
        let mut open = super::super::saved_window_targets(skip);
        open.retain(|w| visible.iter().any(|id| id == &w.id));
        open.sort_by_key(|w| std::cmp::Reverse(w.focused));
        open.into_iter().find_map(|w| {
            let p = w.handle.placement().filter(|p| !p.minimized)?;
            let s = p.scale as f32;
            let at = [(point.0 - p.content_position.0) as f32 / s, (point.1 - p.content_position.1) as f32 / s];
            let size = [p.content_size.0 as f32 / s, p.content_size.1 as f32 / s];
            let slack = if over == Some(w.id.as_str()) { 12.0 } else { 0.0 };
            let (on_strip, inside) = hit(at, w.strip, size, slack);
            inside.then(|| Target { id: w.id, handle: w.handle, app: w.app, at: on_strip.then_some(at) })
        })
    }

    /// A point in a window's points: whether it's on the strip `strip` (with `slack`), and
    /// whether it's in the window at all (`size`).
    fn hit(at: [f32; 2], strip: Option<[f32; 4]>, size: [f32; 2], slack: f32) -> (bool, bool) {
        let on_strip = strip.is_some_and(|r| at[0] >= r[0] - slack && at[0] <= r[0] + r[2] + slack && at[1] >= r[1] - slack && at[1] <= r[1] + r[3] + slack);
        let inside = on_strip || (at[0] >= 0.0 && at[1] >= 0.0 && at[0] <= size[0] && at[1] <= size[1]);
        (on_strip, inside)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::Tear;

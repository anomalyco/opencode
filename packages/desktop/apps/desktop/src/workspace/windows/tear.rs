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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[cfg(target_os = "macos")]
    use rune::{MacTabbingMode, MacWindowOptions};
    use rune::{AppHandle, Tx, WindowHandle, WindowPlacement, WindowSpec};
    use rune_kit::shell::{TabTearMove, TabTearOut};
    use session_view::composer::mode::{Event as ModeEvent, Mode as ComposerMode};

    use super::super::Window;
    use super::super::open::{Seed, open};
    use super::super::placement::Placement;
    use super::super::store::{self, Frame};
    use crate::App;
    use crate::tabs::Tab;
    use crate::tabs::sections::{
        self, Drop as SectionDrop,
        drag::{self as section_drag, DragState as SectionDragState},
    };

    /// AppKit `NSWindowCollectionBehavior` mask for a floating torn-tab preview so it stays on the
    /// active Space (including over a full-screen Space) without tiling or spawning a new Space:
    /// `MoveToActiveSpace` (`1 << 1`) | `FullScreenAuxiliary` (`1 << 8`)
    /// | `FullScreenDisallowsTiling` (`1 << 12`).
    #[cfg(target_os = "macos")]
    const TORN_COLLECTION_BEHAVIOR: usize = (1 << 1) | (1 << 8) | (1 << 12);

    /// Configures a `Life::Torn` preview window as a click-through, floating ordinary window so
    /// the source strip keeps the drag, macOS stays on the active Space before drop, and
    /// `keep_torn` can promote the window in place.
    pub(in super::super) fn configure_preview(mut spec: WindowSpec<App>) -> WindowSpec<App> {
        spec.options.click_through = true;
        spec.options.always_on_top = true;
        #[cfg(target_os = "macos")]
        {
            spec = spec.macos_window(
                MacWindowOptions::default()
                    .tabbing_mode(MacTabbingMode::Disallowed)
                    .collection_behavior(TORN_COLLECTION_BEHAVIOR),
            );
        }
        spec
    }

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

        /// The `Tab::uid_str` currently torn out in flight, if any.
        pub fn dragging_uid(&self) -> Option<&str> {
            match self {
                Self::Out(out) => Some(out.tab.uid_str()),
                Self::Idle => None,
            }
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
        /// Group-by-Project `(id, name)` sampled from the source window for target drop previews.
        group: (String, String),
        /// Sequence gate keeping stale async hover updates from hiding a moved/promoted preview.
        preview: Arc<PreviewGate>,
    }

    #[derive(Default)]
    struct PreviewGate {
        seq: AtomicU64,
        hidden: AtomicBool,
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
            let was_out = matches!(self.window.tear, Tear::Out(_));
            match (was_out, m.torn) {
                (false, true) => self.tear_open(&m, point),
                (true, true) => self.tear_follow(point),
                (true, false) => self.tear_back(),
                (false, false) => {}
            }
            if matches!(self.window.tear, Tear::Out(_)) == was_out {
                tx.live_only();
            }
        }

        /// The torn tab's window under the pointer; hidden while the pointer is over another
        /// window's strip, where letting go would put the tab and that strip opens a gap for it.
        fn tear_follow(&mut self, point: (i32, i32)) {
            let me = self.window.id.clone();
            let Tear::Out(out) = &mut self.window.tear else { return };
            out.handle.set_position((point.0 - out.offset.0, point.1 - out.offset.1));
            // Over another window's body the tab's window stays in sight: no gap shows where it goes.
            let target = target(point, &[&me, &out.id]).and_then(|t| Some((t.at?, t)));
            if out.over.as_ref().is_some_and(|o| target.as_ref().is_none_or(|(_, t)| t.id != o.id)) {
                out.preview.seq.fetch_add(1, Ordering::AcqRel);
                close_gap(out.over.take());
            }
            let Some((at, t)) = target else {
                if out.preview.hidden.swap(false, Ordering::AcqRel) {
                    out.handle.show();
                }
                return;
            };
            // The gap follows the pointer along the strip; a move within a point changes nothing.
            if out.over.as_ref().is_some_and(|o| (o.at[0] - at[0]).abs() < 1.0 && (o.at[1] - at[1]).abs() < 1.0) {
                return;
            }
            let seq = out.preview.seq.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            let group = out.group.clone();
            let preview = out.handle.clone();
            let gate = Arc::clone(&out.preview);
            t.app.update_if(move |a, tx| {
                let (changed, visible_gap) = a.tab_incoming_for(Some(at), Some(&group), tx);
                if gate.seq.load(Ordering::Acquire) == seq && gate.hidden.swap(visible_gap, Ordering::AcqRel) != visible_gap {
                    if visible_gap { preview.hide() } else { preview.show() }
                }
                changed
            });
            out.over = Some(Over { id: t.id, app: t.app, at });
        }

        /// The button came up with the tab off the strip.
        pub(crate) fn tear_release(&mut self, t: TabTearOut, tx: &mut Tx) {
            // Where it let go is unknown: the tab stays here, and a window following it goes.
            let Some(point) = t.screen_point else { return self.tear_back() };
            let out = match std::mem::take(&mut self.window.tear) {
                Tear::Out(out) => out,
                // No window followed the pointer: open one where it let go.
                Tear::Idle => {
                    let Some(tab) = self.tab(&t.id).cloned() else { return };
                    if let Some(target) = target(point, &[&self.window.id]) {
                        return self.move_tab_to(tab, target, tx);
                    }
                    // The only tab, let go on the desktop: its window is already its own.
                    if self.tabs.len() < 2 {
                        return;
                    }
                    let Some((frame, _)) = self.torn_frame(point, [0.0, 0.0]) else { return };
                    self.leave_session_queue_edit(&tab.id);
                    let seed = Seed::from(self, vec![tab.clone()], tab.route());
                    if open(self, seeded(seed), Some(frame), false).is_some() {
                        self.tab_moved_out(&tab.uid(), tx);
                    }
                    return;
                }
            };
            out.preview.seq.fetch_add(1, Ordering::AcqRel);
            match target(point, &[&self.window.id, &out.id]) {
                Some(target) => {
                    out.handle.close();
                    if out.over.as_ref().is_some_and(|o| o.id != target.id) {
                        close_gap(out.over);
                    }
                    self.move_tab_to(out.tab, target, tx);
                }
                // The only tab: its window goes where the tab's is, as a browser's moves with it.
                None if out.lone => {
                    close_gap(out.over);
                    if let (Some(p), Some(me)) = (out.handle.placement(), super::super::handle(&self.window.id)) {
                        me.set_position(p.position);
                        me.focus();
                    }
                    out.handle.close();
                }
                None => {
                    close_gap(out.over);
                    // Promote only while the preview window is still alive; if it failed or closed
                    // before release, keep the source tab intact.
                    if super::super::keep_torn(&out.id, &out.handle) {
                        out.handle.set_click_through(false).ok();
                        out.handle.set_always_on_top(false);
                        out.handle.set_collection_behavior(None);
                        out.handle.show();
                        out.handle.focus();
                        self.tab_moved_out(&out.tab.uid(), tx);
                    }
                }
            }
        }

        /// `poll`: a gesture that ended without a release (Escape, the window losing focus) takes
        /// its window back.
        pub(crate) fn poll_tear(&mut self) {
            if matches!(self.window.tear, Tear::Out(_))
                && !self.gestures.tab_drag.torn_out()
                && !sections::torn_out(self)
            {
                self.tear_back();
            }
        }

        /// The tab is back on the strip: its window goes, and a gap it opened in another closes.
        pub(crate) fn tear_back(&mut self) {
            if let Tear::Out(out) = std::mem::take(&mut self.window.tear) {
                out.preview.seq.fetch_add(1, Ordering::AcqRel);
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
            let id = w.id.clone();
            let Some(handle) = open(self, w, Some(frame), true) else { return };
            self.gestures.tab_drag.hand_off();
            let group = sections::project_group(self, &tab);
            self.window.tear = Tear::Out(Out { tab, id, handle, offset, over: None, lone, group, preview: Arc::new(PreviewGate::default()) });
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
            let (mut cx, mut cy) = (((strip[0] + grab[0] * zoom) * scale).round() as i32, ((strip[1] + grab[1] * zoom) * scale).round() as i32);
            let (width, height) = self.torn_size(&p);
            if p.full_screen {
                let pad = (24.0 * if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }).round() as i32;
                cx = fit_torn_offset(cx, p.content_size.0, width, pad);
                cy = fit_torn_offset(cy, p.content_size.1, height, pad);
            }
            let (x, y) = (cx + inset.0, cy + inset.1);
            let frame = Frame { x: Some(point.0 - x), y: Some(point.1 - y), width, height, ..Frame::default() };
            Some((frame, (x, y)))
        }

        /// Preview content size in physical pixels: prefers the restored size while full screen
        /// so dragging out of a full-screen window does not open a full-monitor preview.
        fn torn_size(&self, p: &WindowPlacement) -> (u32, u32) {
            if !p.full_screen {
                return p.content_size;
            }
            let smaller = |&(w, h): &(u32, u32)| {
                w > 0 && h > 0 && (p.content_size.0 == 0 || w < p.content_size.0 || h < p.content_size.1)
            };
            let saved = match self.window.placement.get() {
                Placement::Placed { normal, .. } | Placement::Opening { normal: Some(normal), .. } => Some(normal.size),
                _ => None,
            };
            p.restore
                .map(|(_, size)| size)
                .filter(|&(w, h)| w > 0 && h > 0)
                .or_else(|| saved.filter(smaller))
                .unwrap_or_else(|| {
                    let s = if p.scale.is_finite() && p.scale > 0.0 { p.scale } else { 1.0 };
                    let w = (1280.0 * s).round().max(1.0) as u32;
                    let h = (800.0 * s).round().max(1.0) as u32;
                    if p.content_size.0 > 0 && p.content_size.1 > 0 {
                        (w.min(p.content_size.0), h.min(p.content_size.1))
                    } else {
                        (w, h)
                    }
                })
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
                tx.close_window();
            }
        }

        /// A tab dragged from another window is over this window's strip at `at` (window points), or
        /// left it: the strip opens a gap where it would land (`TabDragState::set_incoming`).
        pub(crate) fn tab_incoming(&mut self, at: Option<[f32; 2]>, tx: &mut Tx) -> bool {
            self.tab_incoming_for(at, None, tx).0
        }

        fn tab_incoming_for(&mut self, at: Option<[f32; 2]>, group: Option<&(String, String)>, tx: &mut Tx) -> (bool, bool) {
            if self.uses_section_strip() {
                let mut changed = false;
                if self.gestures.tab_drag.incoming_slot().is_some() {
                    self.gestures.tab_drag.set_incoming(None);
                    changed = true;
                }
                let items_y = at.and_then(|_| sections::items_window_box(self).map(|r| r[1]));
                changed |= match at.zip(items_y) {
                    Some((p, base_y)) => {
                        let y = p[1] / self.effective_zoom() - base_y;
                        let items = sections::shown_items(self);
                        let style = crate::view::sidebar::sections::look::section_style(self);
                        let grouping = self.incoming_grouping(group);
                        if let Some(next) = section_drag::incoming_state(
                            &self.kernel.slots.untracked(&sections::SECTIONS).drag,
                            &items,
                            style,
                            &grouping,
                            y,
                        ) {
                            sections::state_mut(self).drag = next;
                            true
                        } else {
                            false
                        }
                    }
                    None => self.clear_section_incoming(),
                };
                if changed {
                    tx.animated();
                } else {
                    tx.live_only();
                }
                let visible_gap = match (
                    self.kernel.slots.untracked(&sections::SECTIONS).drag.incoming_y(),
                    items_y,
                    self.window.strip,
                ) {
                    (Some(iy), Some(base_y), Some([_, sy, _, sh])) if sh > 0.0 => {
                        let zoom = self.effective_zoom();
                        let reach = sections::model::REACH;
                        (sy / zoom - reach..=(sy + sh) / zoom + reach).contains(&(base_y + iy))
                    }
                    _ => false,
                };
                return (changed, visible_gap);
            }
            let cleared_sec = self.clear_section_incoming();
            let open = self.gestures.tab_drag.incoming_slot().is_some();
            // The strip lays out in the view's points, the window's over its zoom.
            let zoom = self.effective_zoom();
            self.gestures.tab_drag.set_incoming(at.map(|a| a.map(|v| v / zoom)));
            if !cleared_sec && !open && at.is_none() {
                tx.live_only();
                return (false, false);
            }
            (true, at.is_some())
        }

        fn uses_section_strip(&self) -> bool {
            sections::on(self)
                && self.shows_sidebar()
                && !self.window.is_settings()
                && (*self.sidebar_open || self.peek_state_untracked().open() || self.fixture_run.stage.is_some())
        }

        fn section_content_y(&self, at: [f32; 2]) -> Option<f32> {
            let [_, items_y, _, _] = sections::items_window_box(self)?;
            Some(at[1] / self.effective_zoom() - items_y)
        }

        fn clear_section_incoming(&mut self) -> bool {
            if matches!(self.kernel.slots.untracked(&sections::SECTIONS).drag, SectionDragState::Incoming { .. }) {
                sections::state_mut(self).drag = SectionDragState::Idle;
                true
            } else {
                false
            }
        }

        fn incoming_grouping(&self, group: Option<&(String, String)>) -> sections::model::Grouping {
            let mut g = sections::grouping(self);
            if g.groups.is_empty() {
                return g;
            }
            let Some((id, name)) = group else { return g };
            if !g.groups.iter().any(|(known, _)| known == id) {
                g.groups.push((id.clone(), name.clone()));
                let order = &self.kernel.slots.untracked(&sections::SECTIONS).group_order;
                let rank = |gid: &str| order.iter().position(|o| o == gid).unwrap_or(usize::MAX);
                g.groups.sort_by(|a, b| {
                    rank(&a.0)
                        .cmp(&rank(&b.0))
                        .then_with(|| (a.0 == sections::model::GROUP).cmp(&(b.0 == sections::model::GROUP)))
                        .then_with(|| rune::text::compare_names(&a.1, &b.1))
                        .then_with(|| a.0.cmp(&b.0))
                });
            }
            g.of.insert(section_drag::INCOMING_UID.to_owned(), id.clone());
            g
        }

        fn take_section_incoming(&mut self, at: Option<[f32; 2]>, tab: &Tab) -> Option<SectionDrop> {
            let (was_incoming, taken) = if matches!(self.kernel.slots.untracked(&sections::SECTIONS).drag, SectionDragState::Incoming { .. }) {
                (true, sections::state_mut(self).drag.take_incoming())
            } else {
                (false, None)
            };
            let at = at.filter(|&pt| self.uses_section_strip() && on_strip(pt, self.window.strip))?;
            if was_incoming {
                return taken;
            }
            let y = self.section_content_y(at)?;
            let items = sections::shown_items(self);
            let style = crate::view::sidebar::sections::look::section_style(self);
            let group = sections::project_group(self, tab);
            let grouping = self.incoming_grouping(Some(&group));
            section_drag::incoming_state(&SectionDragState::Idle, &items, style, &grouping, y)
                .and_then(|mut st| st.take_incoming())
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
            let section_drop = self.take_section_incoming(at, &tab);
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
            let slot = self.gestures.tab_drag.incoming_slot();
            self.gestures.tab_drag.set_incoming(None);
            let in_sections = self.uses_section_strip();
            let is_pinned = crate::tabs::pins::holds(self, &tab);
            let uid = tab.uid_str();
            if !self.tabs.iter().any(|t| t.uid_eq(uid)) {
                let index = if is_pinned {
                    let (mut pin_count, mut seen_unpinned, mut partitioned) = (0usize, false, true);
                    for t in self.tabs.iter() {
                        if crate::tabs::pins::holds(self, t) {
                            pin_count += 1;
                            partitioned &= !seen_unpinned;
                        } else {
                            seen_unpinned = true;
                        }
                    }
                    if partitioned {
                        Some(pin_count)
                    } else {
                        let flags: Vec<bool> = self.tabs.iter().map(|t| crate::tabs::pins::holds(self, t)).collect();
                        let mut pinned = Vec::with_capacity(pin_count + 1);
                        let mut unpinned = Vec::with_capacity(flags.len() - pin_count);
                        for (t, p) in self.tabs.drain(..).zip(flags) {
                            if p { pinned.push(t); } else { unpinned.push(t); }
                        }
                        pinned.push(tab.clone());
                        pinned.extend(unpinned);
                        *self.tabs = pinned;
                        None
                    }
                } else if in_sections {
                    Some(self.tabs.len())
                } else {
                    Some(slot.or_else(|| at.map(|at| self.drop_index(at))).unwrap_or(self.tabs.len()).min(self.tabs.len()))
                };
                if let Some(index) = index {
                    self.tabs.insert(index, tab.clone());
                }
            }
            if let Some(drop) = section_drop
                && !is_pinned
                && self.tabs.iter().any(|t| t.uid_eq(uid))
            {
                sections::land(self, &[uid.to_owned()], &drop);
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
            self.save_tabs();
        }
    }

    /// The strip `over` opened a gap in closes it: the tab went elsewhere.
    fn close_gap(over: Option<Over>) {
        if let Some(o) = over {
            o.app.update_if(|a, tx| a.tab_incoming(None, tx));
        }
    }

    /// A new window holding what `seed` moves.
    fn seeded(seed: Seed) -> Window {
        let mut w = Window::new(store::new_id(), false);
        w.seed = Some(seed);
        w
    }

    type OpenWindow = (String, WindowHandle, AppHandle<App>, Option<[f32; 4]>, u64);

    /// The front-most window, other than `skip`, under desktop point `point` (`at` set when the
    /// point is on its strip).
    fn target(point: (i32, i32), skip: &[&str]) -> Option<Target> {
        let mut open: Vec<OpenWindow> = super::super::saved_window_targets(skip);
        open.sort_by_key(|w| std::cmp::Reverse(w.4));
        open.into_iter().find_map(|(id, handle, app, strip, _)| {
            let p = handle.placement().filter(|p| !p.minimized)?;
            let s = p.scale as f32;
            let at = [(point.0 - p.content_position.0) as f32 / s, (point.1 - p.content_position.1) as f32 / s];
            let size = [p.content_size.0 as f32 / s, p.content_size.1 as f32 / s];
            let (on_strip, inside) = hit(at, strip, size);
            inside.then(|| Target { id, handle, app, at: on_strip.then_some(at) })
        })
    }

    /// Keeps a full-screen preview's grab offset inside the shrunk restored span `new_span`
    /// (scaling proportionally when past `new_span - margin`) so LTR and RTL previews stay under the pointer.
    fn fit_torn_offset(raw: i32, old_span: u32, new_span: u32, pad: i32) -> i32 {
        if new_span == 0 {
            return raw.max(0);
        }
        let new_i = i32::try_from(new_span).unwrap_or(i32::MAX);
        let margin = pad.clamp(0, new_i / 2);
        let hi = (new_i - margin).max(margin);
        if old_span > new_span && raw > hi {
            ((f64::from(raw) * (f64::from(new_span) / f64::from(old_span))).round() as i32).clamp(margin, hi)
        } else {
            raw.clamp(0, hi)
        }
    }

    /// Whether window-point `at` falls on `strip` (with the same slack as [`hit`]).
    fn on_strip(at: [f32; 2], strip: Option<[f32; 4]>) -> bool {
        let slack = 12.0;
        strip.is_some_and(|r| at[0] >= r[0] - slack && at[0] <= r[0] + r[2] + slack && at[1] >= r[1] - slack && at[1] <= r[1] + r[3] + slack)
    }

    /// A point in a window's points: whether it's on the strip `strip` (with a little slack, as the
    /// strip's own reattach distance gives), and whether it's in the window at all (`size`).
    fn hit(at: [f32; 2], strip: Option<[f32; 4]>, size: [f32; 2]) -> (bool, bool) {
        let over = on_strip(at, strip);
        let inside = over || (at[0] >= 0.0 && at[1] >= 0.0 && at[0] <= size[0] && at[1] <= size[1]);
        (over, inside)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::Tear;
#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::configure_preview;

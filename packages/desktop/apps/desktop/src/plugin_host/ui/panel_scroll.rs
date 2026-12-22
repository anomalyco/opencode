//! Vertical scroll-offset memory for the built-in Media panel's `"media-list"` viewport.
//!
//! Inactive side-panel tabs unmount on switch, so Rune prunes `ScrollState` immediately while
//! `plugins/media/init.js` keeps its single-session `state.scroll` and virtualized top spacer.
//! Without restoring the viewport offset on Frame 0, the fresh `0.0` scroller flashes the top
//! spacer and fires `onScroll({ y: 0 })`, snapping the rendered window back to the top.
//!
//! Mirrors [`crate::view::EDITOR_SCROLL`] (`shell/view/composer/scroll.rs`): departure sampling
//! runs once on transition via [`Tx::read_scroll_offset`], keeping idle scrolling free of extra
//! listeners and preserving `PoseOnly` scrolling. Restoration uses [`Tx::scroll_to_instant`] from
//! [`sync_media_scroll`] and from `panel-body`'s [`El::on_mount`] hook (which runs in
//! `deliver_mounts` before `finish_scroll_requests` and `tell_scroll_offsets`), so the viewport
//! lands at the saved offset on Frame 0 when `"media-list"` mounts immediately. If the panel
//! initially renders a loading or empty placeholder without `"media-list"`, [`Restore`] probes
//! once per frame/commit via `read_scroll_offset` (without scheduling wakes or dirty commits) and
//! emits `scroll_to_instant` while absent, clearing itself to `Restore::Idle` as soon as the
//! scroller is observed mounted.
//!
//! Only one `(ServerKey, session_id)` offset is retained, matching `plugins/media/init.js`'s
//! single-session `state`.

use std::cell::RefCell;

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::tracked::Paused;
use rune::{El, Tracked, Tx};

use crate::panels::tabs::session_tab_pane;
use crate::panels::{PanelsHost, SessionPane, shown_new_tab, side_mounted};
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

pub(crate) const PLUGIN_ID: &str = "media";
pub(crate) const PANEL_ID: &str = "main";
pub(crate) const LIST_KEY: &str = "media-list";
const TAB_KEY: &str = "media:main";

/// Per-window scroll-offset memory for the built-in Media panel (`media:main`).
pub(crate) static MEDIA_SCROLL: Slot<RefCell<MediaScroll>> = Slot::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Placement {
    Side,
    Split,
    Bottom,
    Narrow,
}

impl Placement {
    fn is_mobile(self) -> bool {
        self == Self::Narrow
    }

    fn from_pane(pane: SessionPane) -> Self {
        match pane {
            SessionPane::Side => Self::Side,
            SessionPane::Split => Self::Split,
            SessionPane::Bottom => Self::Bottom,
        }
    }
}

#[derive(Clone)]
struct SessionKey {
    server: ServerKey,
    id: String,
}

impl SessionKey {
    fn matches(&self, server: &ServerKey, id: &str) -> bool {
        self.id.as_str() == id && same_peer_key(&self.server, server)
    }

    fn same(&self, other: &Self) -> bool {
        self.matches(&other.server, &other.id)
    }
}

#[derive(Clone)]
struct Mounted {
    session: SessionKey,
    placement: Placement,
}

#[derive(Clone, Copy)]
struct MountedRef<'a> {
    server: &'a ServerKey,
    id: &'a str,
    placement: Placement,
}

impl Mounted {
    fn matches(&self, other: MountedRef<'_>) -> bool {
        self.placement == other.placement && self.session.matches(other.server, other.id)
    }

    fn from_ref(r: MountedRef<'_>) -> Self {
        Self {
            session: SessionKey { server: r.server.clone(), id: r.id.to_owned() },
            placement: r.placement,
        }
    }
}

#[derive(Default)]
enum Mount {
    #[default]
    Unmounted,
    /// Mounted and eligible to save its sampled offset on departure.
    Live(Mounted),
    /// Mounted, but invalidated by an explicit reset or close; discard its next departure sample.
    Discarded(Mounted),
}

impl Mount {
    fn mounted(&self) -> Option<&Mounted> {
        match self {
            Self::Unmounted => None,
            Self::Live(m) | Self::Discarded(m) => Some(m),
        }
    }

    fn is_discarded_for(&self, session: &SessionKey) -> bool {
        matches!(self, Self::Discarded(m) if m.session.same(session))
    }

    fn into_parts(self) -> Option<(Mounted, bool)> {
        match self {
            Self::Unmounted => None,
            Self::Live(m) => Some((m, false)),
            Self::Discarded(m) => Some((m, true)),
        }
    }

    fn mark_live(&mut self) {
        if matches!(self, Self::Discarded(_))
            && let Self::Discarded(m) = std::mem::take(self)
        {
            *self = Self::Live(m);
        }
    }

    fn mark_discarded(&mut self) {
        if matches!(self, Self::Live(_))
            && let Self::Live(m) = std::mem::take(self)
        {
            *self = Self::Discarded(m);
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Capture {
    #[default]
    Ready,
    /// A pre-commit departure `read_scroll_offset` was already queued before the next `view::app()`.
    Queued,
}

#[derive(Default)]
enum Restore {
    #[default]
    Idle,
    /// Waiting for `"media-list"` to appear; eligible to probe on the next poll.
    Pending { session: SessionKey, y: f32 },
    /// Already armed or probed during `frame`; re-probe on a later frame or after `view::app()`.
    Probed { session: SessionKey, y: f32, frame: u64 },
}

impl Restore {
    fn arm(&mut self, session: SessionKey, y: f32, frame: u64) {
        *self = if y > 0.0 { Self::Probed { session, y, frame } } else { Self::Idle };
    }

    fn target_for(&self, session: &SessionKey) -> Option<f32> {
        match self {
            Self::Pending { session: s, y } | Self::Probed { session: s, y, .. }
                if s.same(session) =>
            {
                Some(*y)
            }
            _ => None,
        }
    }

    fn targets(&self, session: &SessionKey) -> bool {
        self.target_for(session).is_some()
    }

    fn matches_session(&self, server: &ServerKey, id: &str) -> bool {
        match self {
            Self::Pending { session, .. } | Self::Probed { session, .. } => {
                session.matches(server, id)
            }
            Self::Idle => false,
        }
    }

    fn mark_pending(&mut self) {
        if matches!(self, Self::Probed { .. })
            && let Self::Probed { session, y, .. } = std::mem::take(self)
        {
            *self = Self::Pending { session, y };
        }
    }

    fn begin_probe(&mut self, session: &SessionKey, frame: u64) -> bool {
        match self {
            Self::Pending { session: s, .. } if s.same(session) => {}
            Self::Probed { session: s, frame: f, .. } if s.same(session) => {
                if *f == frame {
                    return false;
                }
            }
            Self::Idle => return false,
            Self::Pending { .. } | Self::Probed { .. } => {
                *self = Self::Idle;
                return false;
            }
        }
        match std::mem::take(self) {
            Self::Pending { session: saved, y } | Self::Probed { session: saved, y, .. } => {
                *self = Self::Probed { session: saved, y, frame };
                true
            }
            Self::Idle => false,
        }
    }
}

#[derive(Default)]
pub(crate) struct MediaScroll {
    mount: Mount,
    capture: Capture,
    restore: Restore,
    saved: Option<(SessionKey, f32)>,
}

fn sanitize(y: f32) -> f32 {
    if y.is_finite() && y > 0.0 { y } else { 0.0 }
}

/// Scoped Rune key selector for the built-in Media panel's `"media-list"` viewport.
///
/// `surfaces::render_opt_lazy_impl` wraps the panel root in `memo_with_hash` using
/// `js:media:panel:main:{session_id}:{suffix}`, which replaces the JS root's `"media-panel"` key.
/// Scoping to that exact keyed ancestor chain avoids colliding with third-party plugins'
/// `"media-list"` keys and keeps the narrow (`:mobile`) viewport distinct from the wide
/// side/bottom viewport that stays mounted at zero extent while narrow.
fn scroll_key(session_id: &str, mobile: bool) -> String {
    let suffix = if mobile { ":mobile" } else { "" };
    format!("plugin-{PLUGIN_ID}-{PANEL_ID}/panel-body/js:{PLUGIN_ID}:panel:{PANEL_ID}:{session_id}:{suffix}/{LIST_KEY}")
}

impl MediaScroll {
    fn saved_for(&self, server: &ServerKey, id: &str) -> Option<f32> {
        self.saved.as_ref().filter(|(k, _)| k.matches(server, id)).map(|(_, y)| *y)
    }

    fn set_saved(&mut self, session: SessionKey, y: f32) {
        let y = sanitize(y);
        self.saved = (y > 0.0).then_some((session, y));
    }

    fn take_saved_for(&mut self, session: &SessionKey) -> f32 {
        match self.saved.as_ref() {
            Some((k, y)) if k.same(session) => *y,
            _ => {
                self.saved = None;
                0.0
            }
        }
    }
}

fn current_mounted(s: &App) -> Option<MountedRef<'_>> {
    let _paused = Paused::new();
    if s.fixture_run.stage.is_some()
        || s.window.is_settings()
        || crate::servers::connect_screen::should_show(s)
        || s.settings_open()
    {
        return None;
    }
    let Route::Session { server, id } = Tracked::untracked(&s.route) else {
        return None;
    };
    if !Tracked::untracked(&s.plugins).is_builtin_plugin(PLUGIN_ID) {
        return None;
    }
    if s.narrow() {
        return (s.narrow_view() == TAB_KEY)
            .then_some(MountedRef { server, id: id.as_str(), placement: Placement::Narrow });
    }
    let root = s.panel_root(id);
    let side = PanelsHost::side_untracked(s);
    let stored = &side.sessions.get(root)?.tab_state.tabs;
    if !stored.all.iter().any(|k| k.as_str() == TAB_KEY) {
        return None;
    }
    let pane = session_tab_pane(stored, TAB_KEY);
    if pane != SessionPane::Bottom && !side_mounted(s) {
        return None;
    }
    let reg = s.resolve_side_region()?;
    if reg.session_id != root || reg.view_session != id.as_str() {
        return None;
    }
    let active = reg.pane_active(pane, stored)?;
    if active != TAB_KEY || shown_new_tab(s, &reg.session_id, pane, Some(&active)).is_some() {
        return None;
    }
    reg.entry(&active)?;
    Some(MountedRef { server, id: id.as_str(), placement: Placement::from_pane(pane) })
}

fn queue_restore_probe(mounted: &Mounted, tx: &mut Tx) {
    let key = scroll_key(&mounted.session.id, mounted.placement.is_mobile());
    let expected_session = mounted.session.clone();
    let expected_placement = mounted.placement;
    tx.read_scroll_offset(key, move |s: &mut App, pos, tx| {
        tx.live_only();
        let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL) else {
            return;
        };
        let Ok(mut st) = slot.try_borrow_mut() else {
            return;
        };
        let still_live = matches!(
            &st.mount,
            Mount::Live(cur)
                if cur.placement == expected_placement && cur.session.same(&expected_session)
        );
        if !still_live {
            return;
        }
        let Some(y) = st.restore.target_for(&expected_session) else {
            return;
        };
        if pos.is_some() {
            st.restore = Restore::Idle;
            return;
        }
        drop(st);
        tx.scroll_to_instant(
            scroll_key(&expected_session.id, expected_placement.is_mobile()),
            0.0,
            y,
        );
    });
}

/// Captures the outgoing Media list scroll offset and restores (or resets) the incoming one.
pub(crate) fn sync_media_scroll(s: &App, tx: &mut Tx) {
    let next_ref = current_mounted(s);
    let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL) else {
        return;
    };
    let Ok(mut st) = slot.try_borrow_mut() else {
        return;
    };
    let frame = tx.frame_id();
    let same = match (st.mount.mounted(), next_ref) {
        (Some(cur), Some(nxt)) => cur.matches(nxt),
        (None, None) => true,
        _ => false,
    };
    if same {
        st.mount.mark_live();
        let probe = {
            let MediaScroll { mount, restore, .. } = &mut *st;
            match mount.mounted() {
                Some(cur) if restore.begin_probe(&cur.session, frame) => Some(cur.clone()),
                _ => None,
            }
        };
        drop(st);
        if let Some(cur) = probe {
            queue_restore_probe(&cur, tx);
        }
        return;
    }
    let next = next_ref.map(Mounted::from_ref);
    let prev = std::mem::replace(&mut st.mount, next.clone().map_or(Mount::Unmounted, Mount::Live));
    let was_unmounted = matches!(prev, Mount::Unmounted);
    let already_captured = st.capture == Capture::Queued;
    if !already_captured && let Some((prev_m, discard)) = prev.into_parts() {
        st.restore = Restore::Idle;
        st.capture = Capture::Queued;
        drop(st);
        let read_key = scroll_key(&prev_m.session.id, prev_m.placement.is_mobile());
        tx.read_scroll_offset(read_key, move |s: &mut App, pos, tx| {
            tx.live_only();
            let sampled = pos.map(|p| sanitize(p.offset[1]));
            let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL) else {
                return;
            };
            let Ok(mut st) = slot.try_borrow_mut() else {
                return;
            };
            if let Some(prev_y) =
                sampled.filter(|_| !discard && !st.mount.is_discarded_for(&prev_m.session))
            {
                st.set_saved(prev_m.session, prev_y);
            }
            let Some(cur_m) = st.mount.mounted().cloned() else {
                return;
            };
            let target_y = st.take_saved_for(&cur_m.session);
            if matches!(st.mount, Mount::Live(_)) {
                st.restore.arm(cur_m.session.clone(), target_y, tx.frame_id());
            } else {
                st.restore = Restore::Idle;
            }
            drop(st);
            let prev_y = sampled.unwrap_or(0.0);
            if target_y > 0.0 || (prev_y > 0.0 && prev_m.placement == cur_m.placement) {
                tx.scroll_to_instant(
                    scroll_key(&cur_m.session.id, cur_m.placement.is_mobile()),
                    0.0,
                    target_y,
                );
            }
        });
        return;
    }
    if let Some(next_m) = next {
        if was_unmounted && st.restore.targets(&next_m.session) {
            let should_probe = st.restore.begin_probe(&next_m.session, frame);
            drop(st);
            if should_probe {
                queue_restore_probe(&next_m, tx);
            }
            return;
        }
        let target_y = st.take_saved_for(&next_m.session);
        st.restore.arm(next_m.session.clone(), target_y, frame);
        drop(st);
        if target_y > 0.0 || already_captured {
            tx.scroll_to_instant(
                scroll_key(&next_m.session.id, next_m.placement.is_mobile()),
                0.0,
                target_y,
            );
        }
    } else {
        st.restore = Restore::Idle;
    }
}

/// Attaches a Frame-0 restore hook to `panel-body` for the built-in Media panel.
pub(crate) fn on_panel_body_mount(el: El, mobile: bool) -> El {
    el.on_mount(move |s: &mut App, tx: &mut Tx| {
        tx.live_only();
        let Route::Session { server, id } = Tracked::untracked(&s.route) else {
            return;
        };
        let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL) else {
            return;
        };
        let Ok(mut st) = slot.try_borrow_mut() else {
            return;
        };
        let Some(y) = st.saved_for(server, id).filter(|&y| y > 0.0) else {
            return;
        };
        st.restore.arm(SessionKey { server: server.clone(), id: id.clone() }, y, tx.frame_id());
        drop(st);
        tx.scroll_to_instant(scroll_key(id, mobile), 0.0, y);
    })
}

/// Clears the once-per-commit capture latch and re-enables any pending restore probe when
/// `view::app()` begins building a frame.
pub(crate) fn note_media_scroll_commit(s: &App) {
    if let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL)
        && let Ok(mut st) = slot.try_borrow_mut()
    {
        st.capture = Capture::Ready;
        st.restore.mark_pending();
    }
}

/// Drops the tracked mount across a narrow-breakpoint flip so the next poll does not sample a
/// freshly mounted `0.0` viewport and overwrite a previously saved offset.
pub(crate) fn note_media_scroll_narrow_flip(s: &App) {
    if let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL)
        && let Ok(mut st) = slot.try_borrow_mut()
    {
        if st.mount.mounted().is_some() {
            st.mount = Mount::Unmounted;
        }
        st.restore = Restore::Idle;
    }
}

/// Clears saved Media scroll state and snaps both wide and narrow viewports for the active session
/// to `0.0` on explicit JS resets (`Layout.ScrollSet("media-list", 0)`).
pub(crate) fn reset_media_scroll(s: &App, tx: &mut Tx) {
    let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL) else {
        return;
    };
    let Ok(mut st) = slot.try_borrow_mut() else {
        return;
    };
    let mounted_id = st.mount.mounted().map(|m| m.session.id.clone());
    let saved_id = st.saved.take().map(|(k, _)| k.id);
    st.restore = Restore::Idle;
    st.mount.mark_discarded();
    drop(st);
    let active_id = match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    if let Some(id) = mounted_id.as_deref().or(active_id).or(saved_id.as_deref()) {
        tx.scroll_to_instant(scroll_key(id, false), 0.0, 0.0);
        tx.scroll_to_instant(scroll_key(id, true), 0.0, 0.0);
    }
}

/// Drops saved Media scroll state without snapping a closing viewport (tab close, stop, or reload).
pub(crate) fn forget_media_scroll(s: &App) {
    if let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL)
        && let Ok(mut st) = slot.try_borrow_mut()
    {
        st.saved = None;
        st.restore = Restore::Idle;
        st.mount.mark_discarded();
    }
}

/// Drops saved Media scroll state when it belongs to a closed session tab `(server, id)`.
pub(crate) fn forget_media_scroll_for(s: &App, server: &ServerKey, id: &str) {
    let Some(slot) = s.kernel.slots.try_untracked(&MEDIA_SCROLL) else {
        return;
    };
    let Ok(mut st) = slot.try_borrow_mut() else {
        return;
    };
    if st.saved.as_ref().is_some_and(|(k, _)| k.matches(server, id)) {
        st.saved = None;
    }
    if st.restore.matches_session(server, id) {
        st.restore = Restore::Idle;
    }
    if st.mount.mounted().is_some_and(|m| m.session.matches(server, id)) {
        st.mount.mark_discarded();
    }
}

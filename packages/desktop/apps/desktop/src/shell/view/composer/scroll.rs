//! Per-tab vertical scroll offset memory for the shared `"editor-scroll"` composer viewport.
//!
//! `"editor-scroll"` keeps one tab-invariant key so `"prompt"` stays at a fixed node path (and
//! `composer_input`'s suggestion scroll reset keeps matching it). Without tracking offsets here,
//! switching to another session or draft clamps the shared `ScrollState` to the target's height,
//! and switching across routes or layouts (Draft/Session, Settings, Home, narrow panels,
//! wide/narrow, request docks, or the debug bar) prunes `ScrollState` immediately on commit.
//!
//! Sampling happens once on transition via [`Tx::read_scroll_offset`] so idle, typing, and
//! scrolling stay zero-cost and preserve `PoseOnly` scrolling. Restoration uses
//! [`Tx::scroll_to_instant`], which runs after caret-scroll on Frame 0 at the target's full height.

use std::cell::RefCell;

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::tracked::Paused;
use rune::{Tracked, Tx};

use crate::{App, Route};

const EDITOR_SCROLL_KEY: &str = "editor-scroll";
const MAX_SAVED: usize = 64;

type ScrollKey = (ServerKey, String);

/// Per-window scroll-offset cache for `"editor-scroll"`.
pub(crate) static EDITOR_SCROLL: Slot<RefCell<EditorScroll>> = Slot::new();

#[derive(Clone)]
struct Mounted {
    key: ScrollKey,
    /// Encodes the ancestor path around `"editor-scroll"`:
    /// `0` wide session, `1` narrow session, `2` wide draft, `3` narrow draft, `| 4` debug bar.
    kind: u8,
}

#[derive(Clone, Copy)]
struct MountedRef<'a> {
    server: &'a ServerKey,
    id: &'a str,
    kind: u8,
}

impl MountedRef<'_> {
    fn matches_key(self, key: &ScrollKey) -> bool {
        key.0 == *self.server && key.1.as_str() == self.id
    }
}

impl Mounted {
    fn matches(&self, other: MountedRef<'_>) -> bool {
        self.kind == other.kind && other.matches_key(&self.key)
    }

    fn from_ref(r: MountedRef<'_>) -> Self {
        Self { key: (r.server.clone(), r.id.to_owned()), kind: r.kind }
    }
}

#[derive(Default)]
pub(crate) struct EditorScroll {
    mounted: Option<Mounted>,
    captured_this_commit: bool,
    discard_mounted: bool,
    saved: Vec<(ScrollKey, f32)>,
}

fn sanitize(y: f32) -> f32 {
    if y.is_finite() && y > 0.0 { y } else { 0.0 }
}

impl EditorScroll {
    fn get(&self, key: &ScrollKey) -> Option<f32> {
        self.saved.iter().find(|(k, _)| k == key).map(|(_, y)| *y)
    }

    fn set(&mut self, key: ScrollKey, y: f32) {
        let y = sanitize(y);
        self.remove_key(&key);
        if y > 0.0 {
            if self.saved.len() >= MAX_SAVED {
                self.saved.remove(0);
            }
            self.saved.push((key, y));
        }
    }

    fn remove_key(&mut self, key: &ScrollKey) {
        self.saved.retain(|(k, _)| k != key);
    }

    fn remove_for(&mut self, server: &ServerKey, id: &str) {
        self.saved.retain(|(k, _)| k.0 != *server || k.1.as_str() != id);
    }

    fn remove_id(&mut self, id: &str) {
        self.saved.retain(|(k, _)| k.1.as_str() != id);
    }
}

fn current_mounted(s: &App) -> Option<MountedRef<'_>> {
    let _paused = Paused::new();
    if s.fixture_run.stage.is_some()
        || s.window.is_settings()
        || crate::servers::connect_screen::should_show(s)
        || s.settings_open()
        || !s.composer_mounted()
    {
        return None;
    }
    let narrow = s.narrow();
    let (server, id, base) = match Tracked::untracked(&s.route) {
        Route::Session { server, id } => {
            if (narrow && s.narrow_view() != crate::narrow::CONVERSATION)
                || (s.on_active_peer() && s.dock_request().is_some())
            {
                return None;
            }
            (server, id.as_str(), u8::from(narrow))
        }
        Route::Draft(id) => {
            let server = Tracked::untracked(&s.tabs)
                .iter()
                .find(|t| t.is_draft() && t.id.as_str() == id.as_str())
                .map_or_else(|| s.checkout.active_untracked(), |t| &t.server);
            (server, id.as_str(), 2 | u8::from(narrow))
        }
        Route::Home | Route::Automations => return None,
    };
    let debug = if *Tracked::untracked(&s.diag.debug) { 4 } else { 0 };
    Some(MountedRef { server, id, kind: base | debug })
}

/// Captures the outgoing composer's scroll offset and restores the incoming one on transition.
pub(crate) fn sync_editor_scroll(s: &App, tx: &mut Tx) {
    let next_ref = current_mounted(s);
    let Some(slot) = s.kernel.slots.try_untracked(&EDITOR_SCROLL) else {
        return;
    };
    let Ok(mut st) = slot.try_borrow_mut() else {
        return;
    };
    let same = match (&st.mounted, next_ref) {
        (Some(cur), Some(nxt)) => cur.matches(nxt),
        (None, None) => true,
        _ => false,
    };
    if same {
        st.discard_mounted = false;
        return;
    }
    let next = next_ref.map(Mounted::from_ref);
    let prev = std::mem::replace(&mut st.mounted, next.clone());
    let already_captured = st.captured_this_commit;
    let discard = std::mem::take(&mut st.discard_mounted);
    if !already_captured && let Some(prev_m) = prev {
        st.captured_this_commit = true;
        drop(st);
        tx.read_scroll_offset(EDITOR_SCROLL_KEY, move |s: &mut App, pos, tx| {
            tx.live_only();
            tx.local_only();
            let sampled = pos.map(|p| sanitize(p.offset[1]));
            let live = current_mounted(s);
            let text_empty = Tracked::untracked(&s.composer).text.is_empty();
            let Some(slot) = s.kernel.slots.try_untracked(&EDITOR_SCROLL) else {
                return;
            };
            let Ok(mut st) = slot.try_borrow_mut() else {
                return;
            };
            if let Some(prev_y) = sampled.filter(|_| !discard) {
                st.set(prev_m.key, prev_y);
            }
            let Some(cur_m) = st.mounted.clone() else {
                return;
            };
            if text_empty && live.is_some_and(|m| m.matches_key(&cur_m.key)) {
                st.remove_key(&cur_m.key);
            }
            let target_y = st.get(&cur_m.key).unwrap_or(0.0);
            let same_path = prev_m.kind == cur_m.kind;
            drop(st);
            let prev_y = sampled.unwrap_or(0.0);
            if target_y > 0.0 || (prev_y > 0.0 && same_path) {
                tx.scroll_to_instant(EDITOR_SCROLL_KEY, 0.0, target_y);
            }
        });
        return;
    }
    if let Some(next_m) = next {
        if Tracked::untracked(&s.composer).text.is_empty() {
            st.remove_key(&next_m.key);
        }
        let target_y = st.get(&next_m.key).unwrap_or(0.0);
        drop(st);
        if target_y > 0.0 || already_captured {
            tx.scroll_to_instant(EDITOR_SCROLL_KEY, 0.0, target_y);
        }
    }
}

/// Clears the once-per-commit capture latch once the view commit pass observes the route.
pub(crate) fn note_editor_scroll_commit(s: &App) {
    let Some(slot) = s.kernel.slots.try_untracked(&EDITOR_SCROLL) else {
        return;
    };
    if let Ok(mut st) = slot.try_borrow_mut() {
        st.captured_this_commit = false;
    }
}

/// Drops any saved scroll offset for `id` (for example, a disposed or promoted draft).
pub(crate) fn forget_editor_scroll(s: &App, id: &str) {
    let Some(slot) = s.kernel.slots.try_untracked(&EDITOR_SCROLL) else {
        return;
    };
    let Ok(mut st) = slot.try_borrow_mut() else {
        return;
    };
    st.remove_id(id);
    if st.mounted.as_ref().is_some_and(|m| m.key.1.as_str() == id) {
        st.discard_mounted = true;
    }
}

/// Drops the saved scroll offset for `(server, id)` (for example, a closed session tab).
pub(crate) fn forget_editor_scroll_for(s: &App, server: &ServerKey, id: &str) {
    let Some(slot) = s.kernel.slots.try_untracked(&EDITOR_SCROLL) else {
        return;
    };
    let Ok(mut st) = slot.try_borrow_mut() else {
        return;
    };
    st.remove_for(server, id);
    if st.mounted.as_ref().is_some_and(|m| m.key.0 == *server && m.key.1.as_str() == id) {
        st.discard_mounted = true;
    }
}

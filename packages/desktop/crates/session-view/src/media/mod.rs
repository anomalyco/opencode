//! Experimental media galleries for files named in assistant inline code
//! (`packages/session-ui/src/media/*`, `opencode#68464`): images and video in an aspect-aware
//! bento layout and audio as compact players, under each line or at the end of a reply, plus a
//! turn-level summary gallery above the footer and tool-result deduplication.

pub mod audio;
pub mod bento;
pub mod gallery;
pub mod knobs;
pub mod parse;
pub mod tools;
pub mod turn;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use rune::{Direction, El, Icon, Player, PlayerState, Tx, el, icon, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::style::{INSTANT, UI, UI_SMALL};

pub use knobs::{Config, Dedupe, Placement, Strip};

pub(crate) const PLAY_ICON: Icon = Icon {
    name: "media-play",
    view: 24.0,
    body: r#"<path d="M6 4.7c0-.95 1.03-1.54 1.85-1.05l12.07 7.3a1.22 1.22 0 0 1 0 2.1l-12.07 7.3C7.03 20.84 6 20.25 6 19.3z" fill="currentColor"/>"#,
};

pub(crate) const PAUSE_ICON: Icon = Icon {
    name: "media-pause",
    view: 24.0,
    body: r#"<rect x="5.4" y="3.7" width="4.7" height="16.6" rx="1.2" fill="currentColor"/><rect x="13.9" y="3.7" width="4.7" height="16.6" rx="1.2" fill="currentColor"/>"#,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipFace {
    Paused,
    Playing,
    Failed,
}

impl ClipFace {
    pub(crate) fn of(player: &Player) -> Self {
        if matches!(player.state(), PlayerState::Failed(_)) {
            Self::Failed
        } else if player.is_playing() {
            Self::Playing
        } else {
            Self::Paused
        }
    }
}

pub(crate) fn toggle_player(player: &Player) {
    if player.is_playing() { player.pause(); } else { player.play(); }
}

pub(crate) fn format_clock(s: u64) -> String {
    if s < 3600 { format!("{}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) }
}

pub(crate) type ClipKey = (String, String, usize);

/// What a clip is, which decides its player: a video's decodes pictures for the element that
/// shows it, and loads once one does; an audio clip's has no element and no video track, so it
/// plays on its own (`rune::Player::audio`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClipKind {
    Video,
    Audio,
}

enum ClipSlot<C> {
    Starting { href: String, source: String },
    Active { href: String, clip: Weak<C> },
}

pub(crate) struct ClipSlots<C> {
    slots: RefCell<HashMap<ClipKey, ClipSlot<C>>>,
    version: Cell<u64>,
}

impl<C> Default for ClipSlots<C> {
    fn default() -> Self {
        Self { slots: RefCell::default(), version: Cell::new(0) }
    }
}

impl<C> ClipSlots<C> {
    pub(crate) fn version(&self) -> u64 {
        self.version.get()
    }

    pub(crate) fn invalidate(&self) {
        self.version.set(self.version.get().wrapping_add(1));
    }

    pub(crate) fn activate(&self, key: ClipKey, href: String, source: String) {
        self.slots.borrow_mut().insert(key, ClipSlot::Starting { href, source });
        self.invalidate();
    }

    pub(crate) fn get_active(&self, key: &ClipKey) -> Option<Rc<C>> {
        match self.slots.borrow().get(key)? {
            ClipSlot::Active { clip, .. } => clip.upgrade(),
            ClipSlot::Starting { .. } => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_player<S: TimelineHost>(
        &self,
        s: &S,
        session: &str,
        gallery_key: &str,
        index: usize,
        path: &str,
        kind: ClipKind,
        build: impl FnOnce(Player) -> C,
    ) -> (ClipKey, Option<Rc<C>>) {
        let sid = if session.is_empty() { s.active_session_id().unwrap_or("") } else { session };
        let key = (sid.to_owned(), gallery_key.to_owned(), index);
        let mut slots = self.slots.borrow_mut();
        let resolved = match slots.get(&key) {
            Some(ClipSlot::Starting { href, source }) if href == path => {
                let c = Rc::new(build(start_player(s, source, kind)));
                slots.insert(key.clone(), ClipSlot::Active { href: path.to_owned(), clip: Rc::downgrade(&c) });
                Some(c)
            }
            Some(ClipSlot::Starting { .. }) => {
                slots.remove(&key);
                None
            }
            Some(ClipSlot::Active { href, clip }) if href == path => clip.upgrade(),
            _ => None,
        };
        (key, resolved)
    }

    pub(crate) fn pause_prefix(&self, session: Option<&str>, key_prefix: &str, player: impl Fn(&C) -> &Player) {
        let mut paused_any = false;
        for ((sid, gkey, _), slot) in self.slots.borrow().iter() {
            if session.is_some_and(|s| s == sid)
                && gkey.starts_with(key_prefix)
                && let ClipSlot::Active { clip, .. } = slot
                && let Some(c) = clip.upgrade()
                && player(&c).is_playing()
            {
                player(&c).pause();
                paused_any = true;
            }
        }
        if paused_any {
            self.invalidate();
        }
    }

    /// True when any clip slot is starting or matches `pred` (O(1) when empty).
    pub(crate) fn any_active(&self, mut pred: impl FnMut(&C) -> bool) -> bool {
        let slots = self.slots.borrow();
        if slots.is_empty() {
            return false;
        }
        slots.values().any(|slot| match slot {
            ClipSlot::Starting { .. } => true,
            ClipSlot::Active { clip, .. } => clip.upgrade().is_some_and(|c| pred(&c)),
        })
    }

    pub(crate) fn poll_slots(
        &self,
        active: Option<&str>,
        player: impl Fn(&C) -> &Player,
        mut on_active: impl FnMut(bool, &Rc<C>) -> bool,
    ) -> bool {
        let mut changed = false;
        self.slots.borrow_mut().retain(|(sid, _, _), slot| match slot {
            ClipSlot::Starting { .. } => active == Some(sid),
            ClipSlot::Active { clip, .. } => {
                let Some(c) = clip.upgrade() else { return false };
                let is_active = active == Some(sid);
                if !is_active && player(&c).is_playing() {
                    player(&c).pause();
                }
                changed |= on_active(is_active, &c);
                true
            }
        });
        if changed {
            self.invalidate();
        }
        changed
    }
}

fn start_player<S: TimelineHost>(s: &S, source: &str, kind: ClipKind) -> Player {
    let source = rune::MediaSource::from(source);
    let player = match kind {
        ClipKind::Video => Player::new(source),
        ClipKind::Audio => Player::audio(source),
    };
    player.set_muted(false);
    if let Some(wake) = &s.media_store().waker {
        player.set_waker(wake.clone());
    }
    player.play();
    player
}

pub(crate) fn failed_clip_button<S: TimelineHost>(
    p: &Pal,
    key: String,
    target: String,
    name: &str,
    focus_ring: bool,
    is_failed: impl Fn() -> bool + 'static,
) -> El {
    let label = opencode_i18n::t!("common.open");
    let btn = el()
        .key(key)
        .role("button")
        .focusable(true)
        .label(format!("{label}: {name}"))
        .child(text(label).font(UI).color(p.muted))
        .on_press(move |s: &mut S, tx: &mut Tx| {
            // Retain the failed player with the fallback so a redraw doesn't retry it.
            if is_failed() {
                s.open_link(&target, tx);
            }
        });
    if focus_ring { btn.focus_default(p) } else { btn }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn inline_play_pill(
    p: &Pal,
    key: String,
    max_w: Option<f32>,
    focus_ring: bool,
    label: String,
    help: String,
    glyph: &'static Icon,
    title: String,
    shown_path: String,
) -> El {
    let mut pill = row()
        .key(key)
        .self_start()
        .shrink()
        .min_w(0.0)
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(p.layer2)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .border(1.0, p.border_muted)
        .center_y()
        .role("button")
        .focusable(true)
        .label(label)
        .help(help)
        .child(icon(glyph, 14.0).color(p.text))
        .child(text(title).font(UI).color(p.text))
        .child(
            text(format!("\u{b7} {shown_path}"))
                .font(UI_SMALL)
                .color(p.muted)
                .dir(Direction::Ltr)
                .shrink()
                .min_w(0.0)
                .truncate_fade(),
        );
    if let Some(w) = max_w {
        pill = pill.max_w(w);
    }
    if focus_ring { pill.focus_default(p) } else { pill }
}

/// Window-lifetime UI state for folded galleries and expanded `+N` overflow galleries.
#[derive(Default)]
pub struct UiState {
    folded: RefCell<HashSet<String>>,
    expanded: RefCell<HashSet<String>>,
    version: Cell<u64>,
}

impl UiState {
    pub fn version(&self) -> u64 {
        self.version.get()
    }

    pub fn is_folded(&self, key: &str) -> bool {
        self.folded.borrow().contains(key)
    }

    /// Toggles folded state for `key`; returns `true` if the gallery is now folded.
    pub fn toggle_fold(&self, key: &str) -> bool {
        let mut set = self.folded.borrow_mut();
        let now_folded = if set.remove(key) {
            false
        } else {
            set.insert(key.to_owned());
            true
        };
        drop(set);
        self.version.set(self.version.get().wrapping_add(1));
        now_folded
    }

    pub fn is_expanded(&self, key: &str) -> bool {
        self.expanded.borrow().contains(key)
    }

    pub fn expand(&self, key: &str) {
        // A repeat click on an expanded gallery allocates no key copy just to find it there.
        let mut set = self.expanded.borrow_mut();
        if set.contains(key) {
            return;
        }
        set.insert(key.to_owned());
        drop(set);
        self.version.set(self.version.get().wrapping_add(1));
    }
}

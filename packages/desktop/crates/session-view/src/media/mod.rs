//! Experimental media galleries for files named in assistant inline code
//! (`packages/session-ui/src/media/*`, `opencode#68464`): images and video in an aspect-aware
//! bento layout and audio as compact players, under each line or at the end of a reply, plus a
//! turn-level summary gallery above the footer and tool-result deduplication.

pub mod audio;
pub mod bento;
pub mod gallery;
pub mod index;
pub mod knobs;
pub mod parse;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge;
pub mod tools;
pub mod turn;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

use rune::{Direction, El, Icon, Player, PlayerState, Tx, Waker, el, icon, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::style::{UI, UI_SMALL};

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

pub type ClipKey = (String, String, usize);

/// What a clip is, which decides its player: a video's decodes pictures for the element that
/// shows it, and loads once one does; an audio clip's has no element and no video track, so it
/// plays on its own (`rune::Player::audio`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    Video,
    Audio,
}

/// Outcome of clicking Play on a transcript video or audio control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyMediaLoad {
    /// Verified local path or unauthenticated stream URL ready to play immediately.
    Ready(String),
    /// Authenticated remote media download started off the UI thread; the host will complete the
    /// slot via [`crate::images::MediaStore::finish_reply_media_load`] with its generation token.
    Pending,
    /// Refused, missing, or unsupported.
    Failed,
}

impl crate::images::MediaStore {
    /// Completes an asynchronous transcript media load for `(kind, key, token, href)`; discards
    /// stale completions if the slot was closed, switched away from, or superseded.
    pub fn finish_reply_media_load(
        &mut self,
        kind: ClipKind,
        key: &ClipKey,
        token: u64,
        href: String,
        source: Option<String>,
    ) -> bool {
        match kind {
            ClipKind::Video => self.videos.finish_loading(key, token, href, source),
            ClipKind::Audio => self.audio.finish_loading(key, token, href, source),
        }
    }
}

enum ClipSlot {
    Loading { href: String, token: u64 },
    Starting { href: String, source: String },
    Active { href: String, clip: Weak<dyn Any> },
}

struct ResolveTarget<'a> {
    sid: &'a str,
    gallery_key: &'a str,
    index: usize,
    path: &'a str,
    kind: ClipKind,
}

#[derive(Default)]
struct ClipSlotsInner {
    slots: RefCell<HashMap<ClipKey, ClipSlot>>,
    version: Cell<u64>,
    next_token: Cell<u64>,
}

impl ClipSlotsInner {
    #[inline]
    fn version(&self) -> u64 {
        self.version.get()
    }

    #[inline]
    fn invalidate(&self) {
        self.version.set(self.version.get().wrapping_add(1));
    }

    #[inline(never)]
    fn estimated_bytes(&self) -> usize {
        let Ok(slots) = self.slots.try_borrow() else { return 0 };
        let mut total = slots
            .capacity()
            .saturating_mul(size_of::<ClipKey>() + size_of::<ClipSlot>() + 1);
        for ((a, b, _), slot) in slots.iter() {
            total = total.saturating_add(a.capacity()).saturating_add(b.capacity());
            match slot {
                ClipSlot::Loading { href, .. } | ClipSlot::Active { href, .. } => {
                    total = total.saturating_add(href.capacity());
                }
                ClipSlot::Starting { href, source } => {
                    total = total.saturating_add(href.capacity()).saturating_add(source.capacity());
                }
            }
        }
        total
    }

    #[inline(never)]
    fn begin_loading(&self, key: ClipKey, href: String) -> Option<u64> {
        let mut slots = self.slots.borrow_mut();
        if matches!(slots.get(&key), Some(ClipSlot::Loading { href: existing, .. }) if *existing == href) {
            return None;
        }
        let token = self.next_token.get().wrapping_add(1).max(1);
        self.next_token.set(token);
        slots.insert(key, ClipSlot::Loading { href, token });
        drop(slots);
        self.invalidate();
        Some(token)
    }

    #[inline(never)]
    fn finish_loading(&self, key: &ClipKey, token: u64, href: String, source: Option<String>) -> bool {
        let mut slots = self.slots.borrow_mut();
        let matches_loading = matches!(
            slots.get(key),
            Some(ClipSlot::Loading { href: existing, token: cur }) if *cur == token && *existing == href
        );
        if !matches_loading {
            return false;
        }
        match source {
            Some(source) => {
                slots.insert(key.clone(), ClipSlot::Starting { href, source });
            }
            None => {
                slots.remove(key);
            }
        }
        drop(slots);
        self.invalidate();
        true
    }

    #[inline(never)]
    fn is_loading(&self, key: &ClipKey, href: &str) -> bool {
        matches!(self.slots.borrow().get(key), Some(ClipSlot::Loading { href: h, .. }) if h == href)
    }

    #[inline(never)]
    fn get_active(&self, key: &ClipKey) -> Option<Rc<dyn Any>> {
        match self.slots.borrow().get(key)? {
            ClipSlot::Active { clip, .. } => clip.upgrade(),
            ClipSlot::Loading { .. } | ClipSlot::Starting { .. } => None,
        }
    }

    #[inline(never)]
    fn resolve_player(
        &self,
        target: ResolveTarget<'_>,
        waker: Option<&Waker>,
        build: &mut dyn FnMut(Player) -> Option<Weak<dyn Any>>,
    ) -> (ClipKey, Option<Rc<dyn Any>>) {
        let key = (target.sid.to_owned(), target.gallery_key.to_owned(), target.index);
        let mut slots = self.slots.borrow_mut();
        let resolved = match slots.get(&key) {
            Some(ClipSlot::Loading { href, .. }) if href == target.path => None,
            Some(ClipSlot::Loading { .. }) => {
                slots.remove(&key);
                None
            }
            Some(ClipSlot::Starting { href, source }) if href == target.path => {
                let player = start_player(source, waker, target.kind);
                if let Some(clip) = build(player) {
                    slots.insert(key.clone(), ClipSlot::Active { href: target.path.to_owned(), clip });
                }
                None
            }
            Some(ClipSlot::Starting { .. }) => {
                slots.remove(&key);
                None
            }
            Some(ClipSlot::Active { href, clip }) if href == target.path => clip.upgrade(),
            _ => None,
        };
        (key, resolved)
    }

    #[inline(never)]
    fn pause_prefix(
        &self,
        session: Option<&str>,
        key_prefix: &str,
        player: &dyn Fn(&dyn Any) -> Option<&Player>,
    ) {
        let mut paused_any = false;
        for ((sid, gkey, _), slot) in self.slots.borrow().iter() {
            if session.is_some_and(|s| s == sid)
                && gkey.starts_with(key_prefix)
                && let ClipSlot::Active { clip, .. } = slot
                && let Some(c) = clip.upgrade()
                && let Some(p) = player(c.as_ref())
                && p.is_playing()
            {
                p.pause();
                paused_any = true;
            }
        }
        if paused_any {
            self.invalidate();
        }
    }

    #[inline(never)]
    fn any_active(&self, pred: &mut dyn FnMut(&dyn Any) -> bool) -> bool {
        let slots = self.slots.borrow();
        if slots.is_empty() {
            return false;
        }
        slots.values().any(|slot| match slot {
            ClipSlot::Loading { .. } | ClipSlot::Starting { .. } => true,
            ClipSlot::Active { clip, .. } => clip.upgrade().is_some_and(|c| pred(c.as_ref())),
        })
    }

    #[inline(never)]
    fn poll_slots(
        &self,
        active: Option<&str>,
        player: &dyn Fn(&dyn Any) -> Option<&Player>,
        on_active: &mut dyn FnMut(bool, Rc<dyn Any>) -> bool,
    ) -> bool {
        let mut changed = false;
        self.slots.borrow_mut().retain(|(sid, _, _), slot| match slot {
            ClipSlot::Loading { .. } | ClipSlot::Starting { .. } => active == Some(sid),
            ClipSlot::Active { clip, .. } => {
                let Some(c) = clip.upgrade() else { return false };
                let is_active = active == Some(sid);
                if !is_active
                    && let Some(p) = player(c.as_ref())
                    && p.is_playing()
                {
                    p.pause();
                }
                changed |= on_active(is_active, c);
                true
            }
        });
        if changed {
            self.invalidate();
        }
        changed
    }
}

pub(crate) struct ClipSlots<C> {
    inner: ClipSlotsInner,
    marker: PhantomData<fn() -> C>,
}

impl<C> Default for ClipSlots<C> {
    fn default() -> Self {
        Self { inner: ClipSlotsInner::default(), marker: PhantomData }
    }
}

impl<C> ClipSlots<C> {
    #[inline]
    pub(crate) fn version(&self) -> u64 { self.inner.version() }
    #[inline]
    pub(crate) fn invalidate(&self) { self.inner.invalidate(); }
    #[inline]
    pub(crate) fn estimated_bytes(&self) -> usize { self.inner.estimated_bytes() }
    /// Marks `key` as loading and returns its monotonic generation token, or `None` if the same
    /// `href` is already loading in `key`.
    #[inline]
    pub(crate) fn begin_loading(&self, key: ClipKey, href: String) -> Option<u64> {
        self.inner.begin_loading(key, href)
    }
    /// Completes a `Loading` slot iff `(key, token, href)` still matches; returns `true` when
    /// applied and `false` when stale (session switched, closed, or superseded).
    #[inline]
    pub(crate) fn finish_loading(&self, key: &ClipKey, token: u64, href: String, source: Option<String>) -> bool {
        self.inner.finish_loading(key, token, href, source)
    }
    #[inline]
    pub(crate) fn is_loading(&self, key: &ClipKey, href: &str) -> bool {
        self.inner.is_loading(key, href)
    }
}

impl<C: 'static> ClipSlots<C> {
    #[inline]
    pub(crate) fn get_active(&self, key: &ClipKey) -> Option<Rc<C>> {
        self.inner.get_active(key).and_then(|c| c.downcast::<C>().ok())
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_player<S: TimelineHost>(
        &self, s: &S, session: &str, gallery_key: &str, index: usize, path: &str,
        kind: ClipKind, build: impl FnOnce(Player) -> C,
    ) -> (ClipKey, Option<Rc<C>>) {
        let sid = if session.is_empty() { s.active_session_id().unwrap_or("") } else { session };
        let mut build = Some(build);
        let mut built: Option<Rc<C>> = None;
        let (key, resolved) = self.inner.resolve_player(
            ResolveTarget { sid, gallery_key, index, path, kind },
            s.media_store().waker.as_ref(),
            &mut |player| {
                let make = build.take()?;
                let rc = Rc::new(make(player));
                let weak: Weak<dyn Any> = Rc::<C>::downgrade(&rc);
                built = Some(rc);
                Some(weak)
            },
        );
        (key, built.or_else(|| resolved.and_then(|c| c.downcast::<C>().ok())))
    }

    #[inline]
    pub(crate) fn pause_prefix(&self, session: Option<&str>, key_prefix: &str, player: impl Fn(&C) -> &Player) {
        self.inner.pause_prefix(session, key_prefix, &|c: &dyn Any| c.downcast_ref::<C>().map(&player));
    }

    /// True when any clip slot is loading, starting, or matches `pred` (O(1) when empty).
    #[inline]
    pub(crate) fn any_active(&self, mut pred: impl FnMut(&C) -> bool) -> bool {
        self.inner.any_active(&mut |c: &dyn Any| c.downcast_ref::<C>().is_some_and(&mut pred))
    }

    #[inline]
    pub(crate) fn poll_slots(
        &self, active: Option<&str>, player: impl Fn(&C) -> &Player, mut on_active: impl FnMut(bool, &Rc<C>) -> bool,
    ) -> bool {
        self.inner.poll_slots(
            active,
            &|c: &dyn Any| c.downcast_ref::<C>().map(&player),
            &mut |is_active: bool, c: Rc<dyn Any>| c.downcast::<C>().is_ok_and(|typed| on_active(is_active, &typed)),
        )
    }
}

#[inline(never)]
fn start_player(source: &str, waker: Option<&Waker>, kind: ClipKind) -> Player {
    let source = rune::MediaSource::from(source);
    let player = match kind {
        ClipKind::Video => Player::new(source),
        ClipKind::Audio => Player::audio(source),
    };
    player.set_muted(false);
    if let Some(wake) = waker {
        player.set_waker(wake.clone());
    }
    player.play();
    player
}

#[inline(never)]
fn failed_clip_button_inner(p: &Pal, key: String, name: &str, focus_ring: bool) -> El {
    let label = opencode_i18n::t!("common.open");
    let btn = el()
        .key(key)
        .role("button")
        .focusable(true)
        .label(format!("{label}: {name}"))
        .child(text(label).font(UI).color(p.muted));
    if focus_ring { btn.focus_default(p) } else { btn }
}

#[inline]
pub(crate) fn failed_clip_button<S: TimelineHost>(
    p: &Pal, key: String, target: String, name: &str, focus_ring: bool,
    is_failed: impl Fn() -> bool + 'static,
) -> El {
    failed_clip_button_inner(p, key, name, focus_ring).on_press(move |s: &mut S, tx: &mut Tx| {
        // Retain the failed player with the fallback so a redraw doesn't retry it.
        if is_failed() {
            s.open_link(&target, tx);
        }
    })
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
    loading: bool,
) -> El {
    let lead = if loading {
        opencode_ui::widgets::loader().size(14.0).color(p.text).build(&crate::palette::kit(p))
    } else {
        icon(glyph, 14.0).color(p.text)
    };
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
        .border(1.0, p.border_muted)
        .center_y()
        .role("button")
        .focusable(true)
        .label(label)
        .help(help)
        .child(lead)
        .child(text(title).font(UI).color(p.text))
        .child(
            rune::el::text_fmt(format_args!("\u{b7} {shown_path}"))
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

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    #[inline]
    fn invalidate(&self) {
        self.version.set(self.version.get().wrapping_add(1));
    }

    #[inline]
    pub(crate) fn estimated_bytes(&self) -> usize {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.estimated_bytes_impl() }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { split_bridge::ui_state_estimated_bytes(self) }
    }

    fn estimated_bytes_impl(&self) -> usize {
        let mut total = 0usize;
        if let Ok(folded) = self.folded.try_borrow() {
            total = total.saturating_add(folded.capacity().saturating_mul(size_of::<String>() + 1));
            for k in folded.iter() {
                total = total.saturating_add(k.capacity());
            }
        }
        if let Ok(expanded) = self.expanded.try_borrow() {
            total = total.saturating_add(expanded.capacity().saturating_mul(size_of::<String>() + 1));
            for k in expanded.iter() {
                total = total.saturating_add(k.capacity());
            }
        }
        total
    }
}

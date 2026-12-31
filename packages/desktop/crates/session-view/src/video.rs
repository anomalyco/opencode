//! Standalone movie links in assistant Markdown. The original link remains the caption and
//! fallback. No video in a reply loads without a user click: local video files (inside the
//! workspace, or outside on local sessions) render a play control disclosing the real path and
//! verify + load only on click; `http(s)` video links remain ordinary links that open in the
//! embedded browser pane.
mod seek;
mod transport;

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_ui::video_overlay::{self, sound, speed, Effect, Event as OverlayEvent, Overlay};
use opencode_ui::virtual_key::{format_index_key, format_u64};
use rune_markdown::{Event, Tag};
use rune::{Direction, El, Player, PlayerState, Tx, WakeKey, col, el, icon, text};

use crate::media::{
    ClipFace, ClipKey, ClipSlots, PLAY_ICON, ReplyMediaLoad, failed_clip_button, inline_play_pill,
    parse::{format_reference_defs, has_visible_markdown, markdown_parser, middle_truncate},
};
use crate::{TimelineHost, palette::Pal};

/// Per-`Clip` even `WakeKey` allocator (`0x0700_0600_...`, step `+2`) for overlay auto-hide timers.
static NEXT_VIDEO_OVERLAY_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0700_0600_0000_0000);
/// Per-`Clips` even `WakeKey` allocator (`0x0700_0680_...`, step `+2`) for 60 Hz visible playback polls.
static NEXT_VIDEO_POLL_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0700_0680_0000_0000);

pub(crate) struct Clips {
    slots: ClipSlots<Clip>,
    poll_wake_key: WakeKey,
    poll_wake_armed: Cell<bool>,
}

impl Default for Clips {
    fn default() -> Self {
        Self {
            slots: ClipSlots::default(),
            poll_wake_key: WakeKey::new(NEXT_VIDEO_POLL_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
            poll_wake_armed: Cell::new(false),
        }
    }
}

impl Clips {
    pub(crate) fn slots_bytes(&self) -> usize {
        self.slots.estimated_bytes()
    }
}

struct Embed {
    end: usize,
    display_path: String,
    href: String,
    name: String,
}

/// Only discrete changes invalidate a memoized message. Progress and pointer samples
/// paint through Live bindings. Expose a fresh slider value to assistive clients each second.
#[derive(Clone, Copy, PartialEq)]
struct Presentation {
    face: ClipFace,
    size: Option<(u32, u32)>,
    length: Option<f64>,
    shown: bool,
    inspecting: bool,
    layout: seek::Layout,
    muted: bool,
    volume: f32,
    sound: Option<bool>,
    speed: speed::State,
    rate: f32,
    accessible_second: Option<u64>,
}

pub(crate) struct Clip {
    pub(crate) player: Player,
    overlay: Cell<Overlay>,
    overlay_wake_key: WakeKey,
    speed: Cell<speed::State>,
    volume: Cell<sound::State>,
    reported: Cell<Option<Presentation>>,
    track: seek::Track,
}

impl AsRef<Player> for Clip {
    fn as_ref(&self) -> &Player { &self.player }
}

impl Clip {
    pub(crate) fn new(player: Player) -> Self {
        Self {
            player,
            overlay: Cell::default(),
            overlay_wake_key: WakeKey::new(NEXT_VIDEO_OVERLAY_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
            speed: Cell::default(),
            volume: Cell::default(),
            reported: Cell::default(),
            track: Default::default(),
        }
    }

    fn observe(&self, event: OverlayEvent, tx: &mut Tx) -> bool {
        let mut state = self.overlay.get();
        let was = state.shown();
        let was_active = matches!(state, Overlay::Active { .. });
        let effect = video_overlay::step(&mut state, event);
        self.overlay.set(state);
        match effect {
            Some(Effect::WakeAt(due)) if due.is_finite() => tx.wake_at_key(self.overlay_wake_key, due),
            Some(Effect::WakeAt(_)) => tx.cancel_wake(self.overlay_wake_key),
            None if was_active && !matches!(state, Overlay::Active { .. }) => tx.cancel_wake(self.overlay_wake_key),
            None => {}
        }
        was != state.shown()
    }

    fn speed_event(&self, event: speed::Event) {
        let mut state = self.speed.get();
        if let Some(rate) = speed::step(&mut state, event) { self.player.set_rate(rate); }
        self.speed.set(state);
    }

    fn shown(&self) -> bool {
        self.player.is_audio() || self.speed.get() == speed::State::Choosing || self.overlay.get().shown() || self.track.dragging() || crate::style::hover_none()
    }

    fn presentation_changed(&self, animate_hide: bool, tx: &mut Tx) -> bool {
        let next = Presentation {
            face: ClipFace::of(&self.player), size: self.player.natural_size(), length: self.player.duration(),
            speed: self.speed.get(), rate: self.player.rate(),
            inspecting: self.track.dragging(), shown: self.shown(), layout: self.track.layout(&self.player),
            muted: self.player.muted(), volume: self.player.volume(), sound: self.player.has_sound(),
            accessible_second: tx.assistive_technology().then(|| self.track.position(&self.player) as u64),
        };
        let last = self.reported.replace(Some(next));
        if last == Some(next) { return false; }
        if last.is_some_and(|p| p.shown && !next.shown) && animate_hide { tx.animated(); } else { tx.instant(); }
        true
    }

    fn refresh<S: TimelineHost>(&self, s: &mut S, tx: &mut Tx) {
        if !self.presentation_changed(s.smooth_timeline() && !s.reduced_motion(), tx) {
            tx.live_only();
            return;
        }
        if self.player.is_audio() {
            s.media_store_mut().audio.invalidate(tx);
        } else {
            s.media_store_mut().videos.slots.invalidate();
        }
    }
}

impl Clips {
    pub(crate) fn version(&self) -> u64 { self.slots.version() }

    /// Natural width/height ratio of an active gallery clip, if already loaded.
    pub(crate) fn natural_aspect(&self, session: Option<&str>, gallery_key: &str, index: usize) -> Option<f32> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.natural_aspect_impl(session, gallery_key, index) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { split_bridge::natural_aspect(self, session, gallery_key, index) }
    }

    fn natural_aspect_impl(&self, session: Option<&str>, gallery_key: &str, index: usize) -> Option<f32> {
        let key = (session.unwrap_or("").to_owned(), gallery_key.to_owned(), index);
        let (w, h) = self.slots.get_active(&key)?.player.natural_size()?;
        (w > 0 && h > 0).then(|| w as f32 / h as f32)
    }

    /// Pauses any playing clips owned by galleries whose key starts with `key_prefix`.
    pub(crate) fn pause_prefix(&self, session: Option<&str>, key_prefix: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.pause_prefix_impl(session, key_prefix); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { split_bridge::pause_prefix(self, session, key_prefix); }
    }

    fn pause_prefix_impl(&self, session: Option<&str>, key_prefix: &str) {
        self.slots.pause_prefix(session, key_prefix, |c| &c.player);
    }

    pub(crate) fn finish_loading(&self, key: &crate::media::ClipKey, token: u64, href: String, source: Option<String>) -> bool {
        self.slots.finish_loading(key, token, href, source)
    }

    #[inline(never)]
    fn view_in_gallery_inner(&self, s: &dyn ops::VideoOps, p: &Pal, a: GalleryVideoArgs<'_>) -> El {
        let (key, resolved) = s.resolve(self, a.session, a.gallery_key, a.index, a.path);
        let name = opencode_kit::path::basename(a.path);
        if let Some(clip) = resolved {
            return s.render_clip(self, p, a.index, a.path, name, clip).size(a.size.0, a.size.1);
        }
        let loading = self.slots.is_loading(&key, a.path);
        s.wire_gallery_load(
            gallery_play_tile(p, a.index, a.display_path, name, loading, a.size),
            key,
            a.path.to_owned(),
            a.folder_hint.map(str::to_owned),
            a.lookup,
        )
    }

    /// Renders a click-to-load video tile fitted inside a media bento frame (`opencode#68464`).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn view_in_gallery<S: TimelineHost>(
        &self, s: &S, p: &Pal, session: &str, gallery_key: &str, index: usize,
        display_path: &str, path: &str, folder_hint: Option<&str>, lookup: bool, size: (f32, f32),
    ) -> El {
        let args = GalleryVideoArgs { session, gallery_key, index, display_path, path, folder_hint, lookup, size };
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.view_in_gallery_inner(s, p, args) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { split_bridge::view_in_gallery(self, s, p, args) }
    }

    pub(crate) fn has_active_work(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.has_active_work_impl() }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { split_bridge::has_active_work(self) }
    }

    fn has_active_work_impl(&self) -> bool {
        self.slots.any_active(|c| {
            c.player.is_playing()
                || c.track.dragging()
                || matches!(c.overlay.get(), Overlay::Loading | Overlay::Active { .. })
        })
    }

    pub(crate) fn poll(&self, active: Option<&str>, animate_hide: bool, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.poll_impl(active, animate_hide, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { split_bridge::poll(self, active, animate_hide, tx) }
    }

    fn poll_impl(&self, active: Option<&str>, animate_hide: bool, tx: &mut Tx) -> bool {
        let visible = tx.window_visible();
        let mut next_poll: Option<f64> = None;
        let changed = self.slots.poll_slots(active, |c| &c.player, |is_active, c| {
            if is_active {
                let now = tx.clock();
                let paused = !c.player.is_playing();
                if c.overlay.get() == Overlay::Loading {
                    if !matches!(c.player.state(), PlayerState::Loading) {
                        c.observe(OverlayEvent::Loaded { paused, now }, tx);
                    }
                } else {
                    c.observe(OverlayEvent::Playback { paused, now }, tx);
                    c.observe(OverlayEvent::Tick { now }, tx);
                }
                c.track.poll(&c.player);
                // When tucked away or occluded/hidden the movie's own frame clock (or uncover poll) suffices.
                if visible && !paused && c.shown() {
                    let due = now + 1.0 / 60.0;
                    if due.is_finite() { next_poll = Some(next_poll.map_or(due, |cur| cur.min(due))); }
                }
            }
            c.presentation_changed(animate_hide, tx)
        });
        match next_poll {
            Some(due) => {
                self.poll_wake_armed.set(true);
                tx.wake_at_key(self.poll_wake_key, due);
            }
            None if self.poll_wake_armed.get() => {
                self.poll_wake_armed.set(false);
                tx.cancel_wake(self.poll_wake_key);
            }
            None => {}
        }
        changed
    }

    fn render_clip<S: TimelineHost>(&self, p: &Pal, at: usize, href: &str, name: &str, clip: Rc<Clip>) -> El {
        if ClipFace::of(&clip.player) == ClipFace::Failed {
            let mut buf = [0u8; 20];
            return failed_clip_button::<S>(p, ["clip-", format_u64(at as u64, &mut buf)].concat(), href.to_owned(), name, false, move || {
                ClipFace::of(&clip.player) == ClipFace::Failed
            });
        }
        let mut key_buf = [0u8; 32];
        transport::stage::<S>(p, clip, name).key(format_index_key(b"clip-", at, &mut key_buf))
    }

    #[inline(never)]
    fn view(&self, s: &dyn ops::VideoOps, p: &Pal, session: &str, row_key: &str, embed: &Embed) -> El {
        let Embed { end: at, display_path, href, name } = embed;
        let (key, resolved) = s.resolve(self, session, row_key, *at, href);
        if let Some(clip) = resolved {
            return s.render_clip(self, p, *at, href, name, clip);
        }
        let loading = self.slots.is_loading(&key, href);
        let play = opencode_i18n::t!("rune.video.playInline");
        let shown_path = middle_truncate(display_path, 56);
        let mut key_buf = [0u8; 20];
        let pill = inline_play_pill(
            p,
            ["clip-play-", format_u64(*at as u64, &mut key_buf)].concat(),
            None,
            false,
            format!("{play}: {display_path}"),
            display_path.clone(),
            &PLAY_ICON,
            play.to_owned(),
            shown_path,
            loading,
        );
        s.wire_inline_load(pill, key, href.clone())
    }
}

struct GalleryVideoArgs<'a> {
    session: &'a str,
    gallery_key: &'a str,
    index: usize,
    display_path: &'a str,
    path: &'a str,
    folder_hint: Option<&'a str>,
    lookup: bool,
    size: (f32, f32),
}

mod ops {
    use std::rc::Rc;

    use rune::{El, Tx};

    use super::{Clip, Clips, on_gallery_load, on_inline_load};
    use crate::TimelineHost;
    use crate::images::MediaStore;
    use crate::media::{ClipKey, ClipKind, ReplyMediaLoad};
    use crate::palette::Pal;

    pub(super) trait VideoOps: 'static {
        fn resolve(&self, clips: &Clips, session: &str, row_key: &str, index: usize, path: &str) -> (ClipKey, Option<Rc<Clip>>);
        fn render_clip(&self, clips: &Clips, p: &Pal, at: usize, href: &str, name: &str, clip: Rc<Clip>) -> El;
        fn wire_gallery_load(&self, tile: El, key: ClipKey, path: String, folder: Option<String>, lookup: bool) -> El;
        fn wire_inline_load(&self, pill: El, key: ClipKey, href: String) -> El;
        fn media_store(&self) -> &MediaStore;
        fn reply_video_source(&self, session: &str, url: &str) -> Option<String>;
        fn begin_loading(&mut self, key: ClipKey, href: String) -> Option<u64>;
        fn finish_loading(&mut self, key: &ClipKey, token: u64, href: String, source: Option<String>);
        fn load_reply_media(&mut self, key: &ClipKey, token: u64, path: &str, folder: Option<&str>, lookup: bool, tx: &mut Tx) -> ReplyMediaLoad;
        fn load_reply_video(&mut self, key: &ClipKey, token: u64, url: &str, tx: &mut Tx) -> ReplyMediaLoad;
        fn animate_reveal(&self) -> bool;
    }

    const _: Option<&dyn VideoOps> = None;

    impl<S: TimelineHost> VideoOps for S {
        fn resolve(&self, clips: &Clips, session: &str, row_key: &str, index: usize, path: &str) -> (ClipKey, Option<Rc<Clip>>) {
            clips.slots.resolve_player(self, session, row_key, index, path, ClipKind::Video, Clip::new)
        }
        fn render_clip(&self, clips: &Clips, p: &Pal, at: usize, href: &str, name: &str, clip: Rc<Clip>) -> El {
            clips.render_clip::<S>(p, at, href, name, clip)
        }
        fn wire_gallery_load(&self, tile: El, key: ClipKey, path: String, folder: Option<String>, lookup: bool) -> El {
            tile.on_press(move |s: &mut S, tx: &mut Tx| on_gallery_load(s, &key, &path, folder.as_deref(), lookup, tx))
        }
        fn wire_inline_load(&self, pill: El, key: ClipKey, href: String) -> El {
            pill.on_press(move |s: &mut S, tx: &mut Tx| on_inline_load(s, &key, &href, tx))
        }
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        fn reply_video_source(&self, session: &str, url: &str) -> Option<String> {
            <S as TimelineHost>::reply_video_source(self, session, url)
        }
        fn begin_loading(&mut self, key: ClipKey, href: String) -> Option<u64> {
            <S as TimelineHost>::media_store_mut(self).videos.slots.begin_loading(key, href)
        }
        fn finish_loading(&mut self, key: &ClipKey, token: u64, href: String, source: Option<String>) {
            <S as TimelineHost>::media_store_mut(self).videos.slots.finish_loading(key, token, href, source);
        }
        fn load_reply_media(&mut self, key: &ClipKey, token: u64, path: &str, folder: Option<&str>, lookup: bool, tx: &mut Tx) -> ReplyMediaLoad {
            <S as TimelineHost>::load_reply_media(self, ClipKind::Video, key, token, path, folder, lookup, tx)
        }
        fn load_reply_video(&mut self, key: &ClipKey, token: u64, url: &str, tx: &mut Tx) -> ReplyMediaLoad {
            <S as TimelineHost>::load_reply_video(self, key, token, url, tx)
        }
        fn animate_reveal(&self) -> bool {
            <S as TimelineHost>::smooth_timeline(self) && !<S as TimelineHost>::reduced_motion(self)
        }
    }
}

#[inline(never)]
fn on_gallery_load(s: &mut dyn ops::VideoOps, key: &ClipKey, path: &str, folder: Option<&str>, lookup: bool, tx: &mut Tx) {
    let Some(token) = s.begin_loading(key.clone(), path.to_owned()) else {
        tx.live_only();
        return;
    };
    let source = match s.load_reply_media(key, token, path, folder, lookup, tx) {
        ReplyMediaLoad::Ready(verified) => Some(Some(verified)),
        ReplyMediaLoad::Pending => None,
        ReplyMediaLoad::Failed => Some(None),
    };
    if let Some(source) = source {
        s.finish_loading(key, token, path.to_owned(), source);
    }
    tx.instant();
}

#[inline(never)]
fn on_inline_load(s: &mut dyn ops::VideoOps, key: &ClipKey, href: &str, tx: &mut Tx) {
    let Some(token) = s.begin_loading(key.clone(), href.to_owned()) else {
        tx.live_only();
        return;
    };
    match s.load_reply_video(key, token, href, tx) {
        ReplyMediaLoad::Ready(verified) => {
            s.finish_loading(key, token, href.to_owned(), Some(verified));
            if s.animate_reveal() { tx.animated(); } else { tx.instant(); }
        }
        ReplyMediaLoad::Pending => tx.instant(),
        ReplyMediaLoad::Failed => {
            s.finish_loading(key, token, href.to_owned(), None);
            tx.instant();
        }
    }
}

#[inline(never)]
fn gallery_play_tile(p: &Pal, index: usize, display_path: &str, name: &str, loading: bool, size: (f32, f32)) -> El {
    let play = opencode_i18n::t!("rune.video.playInline");
    let shown_path = middle_truncate(display_path, 48);
    let badge = if loading {
        opencode_ui::widgets::loader().size(16.0).color(p.text).build(&crate::palette::kit(p))
    } else {
        icon(&PLAY_ICON, 16.0).color(p.text)
    };
    let mut key_buf = [0u8; 32];
    col()
        .key(format_index_key(b"gallery-clip-play-", index, &mut key_buf))
        .size(size.0, size.1)
        .center()
        .gap(6.0)
        .px(12.0)
        .fill(p.layer2)
        .hover(p.hover)
        .press(p.pressed)
        .border(1.0, p.border_muted)
        .role("button")
        .focusable(true)
        .label(format!("{play}: {display_path}"))
        .help(display_path)
        .child(el().size(36.0, 36.0).radius(18.0).fill(p.layer3).center().child(badge))
        .child(
            text(name)
                .font(crate::style::UI)
                .color(p.text)
                .max_w((size.0 - 24.0).max(40.0))
                .truncate_fade(),
        )
        .child(
            text(shown_path)
                .font(crate::style::UI_SMALL)
                .color(p.muted)
                .dir(Direction::Ltr)
                .max_w((size.0 - 24.0).max(40.0))
                .truncate_fade(),
        )
}

#[inline(never)]
fn find_embeds(
    session: &str,
    src: &str,
    reply_video_source: &dyn Fn(&str, &str) -> Option<String>,
) -> Option<(String, Vec<Embed>)> {
    if !src.contains('[') || !opencode_kit::path::mentions_video(src) {
        return None;
    }
    let parser = markdown_parser(src);
    let ref_defs = format_reference_defs(parser.reference_definitions());
    let mut depth = 0;
    let mut paragraph = false;
    let mut clips = Vec::new();
    for (event, range) in parser.into_offset_iter() {
        // Only a complete link on a line of top-level prose. Fences, tables, quotes,
        // inline code, image syntax and link text inside sentences keep their Markdown.
        let candidate = if paragraph && depth == 1 {
            match &event {
                Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.as_ref()),
                _ => None,
            }
        } else {
            None
        };
        if let Some(href) = candidate {
            let before = src[..range.start].rsplit('\n').next().unwrap_or("");
            let after = src[range.end..].split('\n').next().unwrap_or("");
            if before.trim().is_empty() && after.trim().is_empty() && !src[range.clone()].contains('\n')
                && let Some(display_path) = reply_video_source(session, href)
            {
                let raw = &src[range.clone()];
                let label = raw.strip_prefix('[').and_then(|s| s.split_once(']').map(|(label, _)| label)).unwrap_or(raw);
                clips.push(Embed { end: range.end, display_path, href: href.to_owned(), name: label.to_owned() });
            }
        }
        match event {
            Event::Start(tag) => {
                if depth == 0 { paragraph = tag == Tag::Paragraph; }
                depth += 1;
            }
            Event::End(_) => {
                depth -= 1;
                if depth == 0 { paragraph = false; }
            }
            _ => {}
        }
    }
    (!clips.is_empty()).then_some((ref_defs, clips))
}

#[inline(never)]
fn build_reply(
    src: &str,
    ref_defs: &str,
    clips: Vec<Embed>,
    render: &dyn Fn(Range<usize>, &str) -> El,
    build_clip: &mut dyn FnMut(&Embed) -> El,
) -> El {
    // Keep every clip control inline beside its link even when document-wide reference definitions
    // are present, appending reference definitions invisibly to each Markdown slice.
    let mut out = col().w_full().gap(8.0);
    let mut from = 0;
    let mut key_buf = [0u8; 32];
    for embed in clips {
        let end = embed.end;
        let key = format_index_key(b"md-", from, &mut key_buf);
        out.push_child(render(from..end, ref_defs).key(key));
        out.push_child(build_clip(&embed));
        from = end;
    }
    if has_visible_markdown(&src[from..], ref_defs) {
        let key = format_index_key(b"md-", from, &mut key_buf);
        out.push_child(render(from..src.len(), ref_defs).key(key));
    }
    out
}

#[inline(never)]
fn reply_inner(s: &dyn ops::VideoOps, p: &Pal, session: &str, row_key: &str, src: &str, render: &dyn Fn(Range<usize>, &str) -> El) -> Option<El> {
    let (ref_defs, clips) = find_embeds(session, src, &|sid, href| s.reply_video_source(sid, href))?;
    Some(build_reply(src, &ref_defs, clips, render, &mut |embed| {
        s.media_store().videos.view(s, p, session, row_key, embed)
    }))
}

#[inline]
pub(crate) fn reply<S: TimelineHost>(s: &S, p: &Pal, session: &str, row_key: &str, src: &str, streaming: bool, render: impl Fn(Range<usize>, &str) -> El) -> Option<El> {
    // During streaming the final paragraph may still acquire more prose.
    if streaming { return None; }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { reply_inner(s, p, session, row_key, src, &render) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::reply(s, p, session, row_key, src, &render) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::any::Any;
    use std::cell::Cell;
    use std::ops::Range;
    use std::rc::Rc;

    use opencode_ui::style::activity_ring_sized;
    use opencode_ui::virtual_key::format_index_key;
    use rune::{El, Tracked, Tx, col, el, row, text, text_static};

    use super::{Clips, GalleryVideoArgs, build_reply, find_embeds, reply_inner};
    use crate::TimelineHost;
    use crate::diagram::{
        DetailsSplitBridge, LightboxLoadState, lightbox_state, request_lightbox_load,
        request_lightbox_retry, subscribe_lightbox_ready,
    };
    use crate::focus::FocusExt as _;
    use crate::images::MediaStore;
    use crate::palette::Pal;
    use crate::style::{UI, UI_SMALL};

    #[derive(Clone, Copy)]
    struct VideoHooks {
        natural_aspect: fn(&Clips, Option<&str>, &str, usize) -> Option<f32>,
        pause_prefix: fn(&Clips, Option<&str>, &str),
        has_active_work: fn(&Clips) -> bool,
        poll: fn(&Clips, Option<&str>, bool, &mut Tx) -> bool,
        view_in_gallery: fn(&Clips, &dyn Any, &Pal, GalleryVideoArgs<'_>) -> El,
        #[allow(clippy::type_complexity)]
        reply: fn(&dyn Any, &Pal, &str, &str, &str, &dyn Fn(Range<usize>, &str) -> El) -> Option<El>,
    }

    thread_local! {
        static HOOKS: Cell<Option<VideoHooks>> = const { Cell::new(None) };
        static READY_GEN: Tracked<()> = Tracked::new(());
        static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        static DEFERRED: Cell<bool> = const { Cell::new(false) };
        static VIDEO_RELOAD: Cell<Option<fn(&mut dyn Any, &str)>> = const { Cell::new(None) };
    }

    fn view_in_gallery_hook<S: TimelineHost>(clips: &Clips, h: &dyn Any, p: &Pal, a: GalleryVideoArgs<'_>) -> El {
        h.downcast_ref::<S>().map_or_else(el, |s| clips.view_in_gallery_inner(s, p, a))
    }

    fn reply_hook<S: TimelineHost>(
        h: &dyn Any,
        p: &Pal,
        session: &str,
        row_key: &str,
        src: &str,
        render: &dyn Fn(Range<usize>, &str) -> El,
    ) -> Option<El> {
        h.downcast_ref::<S>().and_then(|s| reply_inner(s, p, session, row_key, src, render))
    }

    // Hook-registration and readiness bridge anchored on `DetailsSplitBridge` so `video`
    // stays private without modifying `session-view/src/lib.rs`.
    impl DetailsSplitBridge {
        #[doc(hidden)]
        pub fn install_video_for<S: TimelineHost>() {
            HOOKS.set(Some(VideoHooks {
                natural_aspect: Clips::natural_aspect_impl,
                pause_prefix: Clips::pause_prefix_impl,
                has_active_work: Clips::has_active_work_impl,
                poll: Clips::poll_impl,
                view_in_gallery: view_in_gallery_hook::<S>,
                reply: reply_hook::<S>,
            }));
        }

        #[doc(hidden)]
        pub fn register_video_reload(reload: fn(&mut dyn Any, &str)) {
            VIDEO_RELOAD.set(Some(reload));
        }

        #[doc(hidden)]
        pub fn on_video_split_state_changed(store: &MediaStore) -> bool {
            let was_deferred = if lightbox_state() == LightboxLoadState::Ready {
                DEFERRED.replace(false)
            } else {
                DEFERRED.get()
            };
            if !was_deferred {
                return false;
            }
            bump_ready(store);
            true
        }
    }

    #[inline]
    fn subscribe_ready() {
        subscribe_lightbox_ready();
        READY_GEN.with(|cell| Tracked::token(cell).record());
        MEMO_GEN.with(rune::memo::track_generation);
    }

    fn bump_ready(store: &MediaStore) {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
        store.videos.slots.invalidate();
    }

    fn mark_deferred_and_request() {
        DEFERRED.set(true);
        if lightbox_state() == LightboxLoadState::Idle {
            request_lightbox_load();
        }
    }

    #[inline]
    fn state_tag(state: LightboxLoadState) -> u8 {
        match state {
            LightboxLoadState::Idle => 0,
            LightboxLoadState::Loading => 1,
            LightboxLoadState::Ready => 2,
            LightboxLoadState::Failed { stale: false, .. } => 3,
            LightboxLoadState::Failed { stale: true, .. } => 4,
        }
    }

    pub(super) fn natural_aspect(clips: &Clips, session: Option<&str>, gallery_key: &str, index: usize) -> Option<f32> {
        HOOKS.get().and_then(|h| (h.natural_aspect)(clips, session, gallery_key, index))
    }

    pub(super) fn pause_prefix(clips: &Clips, session: Option<&str>, key_prefix: &str) {
        if let Some(h) = HOOKS.get() {
            (h.pause_prefix)(clips, session, key_prefix);
        }
    }

    #[inline]
    pub(super) fn has_active_work(clips: &Clips) -> bool {
        HOOKS.get().is_some_and(|h| (h.has_active_work)(clips))
    }

    #[inline]
    pub(super) fn poll(clips: &Clips, active: Option<&str>, animate_hide: bool, tx: &mut Tx) -> bool {
        HOOKS.get().is_some_and(|h| (h.poll)(clips, active, animate_hide, tx))
    }

    pub(super) fn view_in_gallery<S: TimelineHost>(clips: &Clips, s: &S, p: &Pal, a: GalleryVideoArgs<'_>) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.view_in_gallery)(clips, s, p, a);
        }
        mark_deferred_and_request();
        unloaded_gallery_clip::<S>(p, a.index, opencode_kit::path::basename(a.path), a.size)
    }

    pub(super) fn reply<S: TimelineHost>(
        s: &S,
        p: &Pal,
        session: &str,
        row_key: &str,
        src: &str,
        render: &dyn Fn(Range<usize>, &str) -> El,
    ) -> Option<El> {
        if let Some(h) = HOOKS.get() {
            return (h.reply)(s, p, session, row_key, src, render);
        }
        let (ref_defs, clips) = find_embeds(session, src, &|sid, href| s.reply_video_source(sid, href))?;
        mark_deferred_and_request();
        Some(build_reply(src, &ref_defs, clips, render, &mut |embed| {
            unloaded_inline_clip::<S>(p, embed.end, &embed.name)
        }))
    }

    fn recovery_button<S: TimelineHost>(p: &Pal, stale: bool) -> El {
        let action = if stale { opencode_i18n::t!("rune.plugins.reload") } else { opencode_i18n::t!("common.retry") };
        row()
            .role("button").focusable(true).label_static(action)
            .h(20.0).px(6.0).center().radius(4.0)
            .hover(p.hover).press(p.pressed).focus_default(p)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                if stale {
                    if let Some(reload) = VIDEO_RELOAD.get() { reload(s, "video player"); }
                    return;
                }
                request_lightbox_retry();
                bump_ready(s.media_store_mut());
            })
            .child(text(action).font(UI).color(p.text))
    }

    fn unloaded_inline_clip<S: TimelineHost>(p: &Pal, at: usize, name: &str) -> El {
        let state = lightbox_state();
        let inputs = (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), opencode_i18n::direction() as u8, state_tag(state), name);
        let mut key_buf = [0u8; 32];
        let key = format_index_key(b"clip-split-", at, &mut key_buf);
        let key_str: &str = key.as_ref();
        rune::region_with(key_str, inputs, || {
            subscribe_ready();
            let base = row()
                .self_start().shrink().min_w(0.0).h(32.0).px(10.0).gap(6.0)
                .radius(8.0).fill(p.layer2).border(1.0, p.border_muted).center_y();
            match state {
                LightboxLoadState::Failed { stale, .. } => base
                    .child(text(name).key("title").font(UI).color(p.muted).shrink().min_w(0.0).truncate_fade())
                    .child(recovery_button::<S>(p, stale).key("action")),
                LightboxLoadState::Idle | LightboxLoadState::Loading | LightboxLoadState::Ready => base
                    .child(activity_ring_sized(p, 14.0))
                    .child(text(name).key("title").font(UI).color(p.text).shrink().min_w(0.0).truncate_fade())
                    .child(text_static(opencode_i18n::t!("common.loading")).key("status").font(UI_SMALL).color(p.muted)),
            }
        })
    }

    fn unloaded_gallery_clip<S: TimelineHost>(p: &Pal, index: usize, name: &str, size: (f32, f32)) -> El {
        let state = lightbox_state();
        let inputs = (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), opencode_i18n::direction() as u8, state_tag(state), size.0.to_bits(), size.1.to_bits(), name);
        let mut key_buf = [0u8; 32];
        let key = format_index_key(b"gallery-clip-split-", index, &mut key_buf);
        let key_str: &str = key.as_ref();
        let max_w = (size.0 - 24.0).max(40.0);
        rune::region_with(key_str, inputs, || {
            subscribe_ready();
            let base = col().size(size.0, size.1).center().gap(6.0).px(12.0).fill(p.layer2).border(1.0, p.border_muted);
            let title_color = if matches!(state, LightboxLoadState::Failed { .. }) { p.muted } else { p.text };
            let title = text(name).key("title").font(UI).color(title_color).max_w(max_w).truncate_fade();
            match state {
                LightboxLoadState::Failed { stale, .. } => base.child(title).child(recovery_button::<S>(p, stale).key("action")),
                LightboxLoadState::Idle | LightboxLoadState::Loading | LightboxLoadState::Ready => base
                    .child(el().size(36.0, 36.0).radius(18.0).fill(p.layer3).center().child(activity_ring_sized(p, 16.0)))
                    .child(title)
                    .child(text_static(opencode_i18n::t!("common.loading")).key("status").font(UI_SMALL).color(p.muted).max_w(max_w).truncate_fade()),
            }
        })
    }
}

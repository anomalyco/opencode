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

use opencode_ui::video_overlay::{self, speed, Effect, Event as OverlayEvent, Overlay};
use opencode_ui::virtual_key::format_index_key;
use rune_markdown::{Event, Tag};
use rune::{Direction, El, Player, PlayerState, Tx, col, el, icon, text};

use crate::media::{
    ClipFace, ClipKind, ClipSlots, PLAY_ICON, ReplyMediaLoad, failed_clip_button, inline_play_pill,
    parse::{format_reference_defs, has_visible_markdown, markdown_parser, middle_truncate},
};
use crate::{TimelineHost, palette::Pal};

#[derive(Default)]
pub(crate) struct Clips {
    slots: ClipSlots<Clip>,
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
    compact: bool,
    speed: speed::State,
    rate: f32,
    accessible_second: Option<u64>,
}

struct Clip {
    player: Player,
    overlay: Cell<Overlay>,
    speed: Cell<speed::State>,
    reported: Cell<Option<Presentation>>,
    track: seek::Track,
}

impl AsRef<Player> for Clip {
    fn as_ref(&self) -> &Player { &self.player }
}

impl Clip {
    fn new(player: Player) -> Self {
        Self { player, speed: Cell::default(), overlay: Cell::default(), reported: Cell::default(), track: Default::default() }
    }

    fn observe(&self, event: OverlayEvent, tx: &mut Tx) -> bool {
        let mut state = self.overlay.get();
        let was = state.shown();
        if let Some(Effect::WakeAt(due)) = video_overlay::step(&mut state, event) { tx.wake_at(due); }
        self.overlay.set(state);
        was != state.shown()
    }

    fn speed_event(&self, event: speed::Event) {
        let mut state = self.speed.get();
        if let Some(rate) = speed::step(&mut state, event) { self.player.set_rate(rate); }
        self.speed.set(state);
    }

    fn shown(&self) -> bool {
        self.speed.get() == speed::State::Choosing || self.overlay.get().shown() || self.track.dragging() || crate::style::hover_none()
    }

    fn presentation_changed(&self, animate_hide: bool, tx: &mut Tx) -> bool {
        let next = Presentation {
            face: ClipFace::of(&self.player), size: self.player.natural_size(), length: self.player.duration(),
            speed: self.speed.get(), rate: self.player.rate(),
            inspecting: self.track.dragging(), shown: self.shown(), compact: self.track.compact(&self.player),
            accessible_second: tx.assistive_technology().then(|| self.track.position(&self.player) as u64),
        };
        let last = self.reported.replace(Some(next));
        if last == Some(next) { return false; }
        if last.is_some_and(|p| p.shown && !next.shown) && animate_hide { tx.animated(); } else { tx.instant(); }
        true
    }

    fn refresh<S: TimelineHost>(&self, s: &mut S, tx: &mut Tx) {
        if self.presentation_changed(s.smooth_timeline() && !s.reduced_motion(), tx) { s.media_store_mut().videos.slots.invalidate(); }
        else { tx.live_only(); }
    }
}

impl Clips {
    pub(crate) fn version(&self) -> u64 { self.slots.version() }

    /// Natural width/height ratio of an active gallery clip, if already loaded.
    pub(crate) fn natural_aspect(&self, session: Option<&str>, gallery_key: &str, index: usize) -> Option<f32> {
        let key = (session.unwrap_or("").to_owned(), gallery_key.to_owned(), index);
        let (w, h) = self.slots.get_active(&key)?.player.natural_size()?;
        (w > 0 && h > 0).then(|| w as f32 / h as f32)
    }

    /// Pauses any playing clips owned by galleries whose key starts with `key_prefix`.
    pub(crate) fn pause_prefix(&self, session: Option<&str>, key_prefix: &str) {
        self.slots.pause_prefix(session, key_prefix, |c| &c.player);
    }

    pub(crate) fn finish_loading(&self, key: &crate::media::ClipKey, token: u64, href: String, source: Option<String>) -> bool {
        self.slots.finish_loading(key, token, href, source)
    }

    /// Renders a click-to-load video tile fitted inside a media bento frame (`opencode#68464`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn view_in_gallery<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        session: &str,
        gallery_key: &str,
        index: usize,
        display_path: &str,
        path: &str,
        folder_hint: Option<&str>,
        lookup: bool,
        size: (f32, f32),
    ) -> El {
        let (key, resolved) = self.slots.resolve_player(s, session, gallery_key, index, path, ClipKind::Video, Clip::new);
        let name = opencode_kit::path::basename(path);
        if let Some(clip) = resolved {
            return self.render_clip::<S>(p, index, path, name, clip).size(size.0, size.1);
        }
        let loading = self.slots.is_loading(&key, path);
        let play = opencode_i18n::t!("rune.video.playInline");
        let shown_path = middle_truncate(display_path, 48);
        let click_path = path.to_owned();
        let click_folder = folder_hint.map(str::to_owned);
        let badge = if loading {
            rune_kit::Loader::new().size(16.0).color(p.text).build(&crate::palette::kit(p))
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
            .hover_motion(crate::style::INSTANT, crate::style::INSTANT)
            .border(1.0, p.border_muted)
            .role("button")
            .focusable(true)
            .label(format!("{play}: {display_path}"))
            .help(display_path.to_owned())
            .child(
                el().size(36.0, 36.0)
                    .radius(18.0)
                    .fill(p.layer3)
                    .center()
                    .child(badge),
            )
            .child(
                text(name.to_owned())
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
            .on_press(move |s: &mut S, tx: &mut Tx| {
                let Some(token) = s.media_store_mut().videos.slots.begin_loading(key.clone(), click_path.clone()) else {
                    tx.live_only();
                    return;
                };
                match s.load_reply_media(ClipKind::Video, &key, token, &click_path, click_folder.as_deref(), lookup, tx) {
                    ReplyMediaLoad::Ready(verified) => {
                        s.media_store_mut().videos.slots.finish_loading(&key, token, click_path.clone(), Some(verified));
                        tx.instant();
                    }
                    ReplyMediaLoad::Pending => tx.instant(),
                    ReplyMediaLoad::Failed => {
                        s.media_store_mut().videos.slots.finish_loading(&key, token, click_path.clone(), None);
                        tx.instant();
                    }
                }
            })
    }

    pub(crate) fn has_active_work(&self) -> bool {
        self.slots.any_active(|c| {
            c.player.is_playing()
                || c.track.dragging()
                || matches!(c.overlay.get(), Overlay::Loading | Overlay::Active { .. })
        })
    }

    pub(crate) fn poll(&self, active: Option<&str>, animate_hide: bool, tx: &mut Tx) -> bool {
        self.slots.poll_slots(active, |c| &c.player, |is_active, c| {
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
                // When tucked away the movie's own frame clock suffices.
                if !paused && c.shown() { tx.wake_at(now + 1.0 / 60.0); }
            }
            c.presentation_changed(animate_hide, tx)
        })
    }

    fn render_clip<S: TimelineHost>(&self, p: &Pal, at: usize, href: &str, name: &str, clip: Rc<Clip>) -> El {
        if ClipFace::of(&clip.player) == ClipFace::Failed {
            return failed_clip_button::<S>(p, format!("clip-{at}"), href.to_owned(), name, false, move || {
                ClipFace::of(&clip.player) == ClipFace::Failed
            });
        }
        let mut key_buf = [0u8; 32];
        transport::stage::<S>(p, clip, name).key(format_index_key(b"clip-", at, &mut key_buf))
    }

    fn view<S: TimelineHost>(&self, s: &S, p: &Pal, session: &str, row_key: &str, embed: &Embed) -> El {
        let Embed { end: at, display_path, href, name } = embed;
        let (key, resolved) = self.slots.resolve_player(s, session, row_key, *at, href, ClipKind::Video, Clip::new);
        if let Some(clip) = resolved {
            return self.render_clip::<S>(p, *at, href, name, clip);
        }
        let loading = self.slots.is_loading(&key, href);
        let play = opencode_i18n::t!("rune.video.playInline");
        let shown_path = middle_truncate(display_path, 56);
        let click_href = href.clone();
        inline_play_pill(
            p,
            format!("clip-play-{at}"),
            None,
            false,
            format!("{play}: {display_path}"),
            display_path.clone(),
            &PLAY_ICON,
            play.to_owned(),
            shown_path,
            loading,
        )
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let Some(token) = s.media_store_mut().videos.slots.begin_loading(key.clone(), click_href.clone()) else {
                tx.live_only();
                return;
            };
            match s.load_reply_video(&key, token, &click_href, tx) {
                ReplyMediaLoad::Ready(verified) => {
                    s.media_store_mut().videos.slots.finish_loading(&key, token, click_href.clone(), Some(verified));
                    if s.smooth_timeline() && !s.reduced_motion() { tx.animated(); } else { tx.instant(); }
                }
                ReplyMediaLoad::Pending => tx.instant(),
                ReplyMediaLoad::Failed => {
                    s.media_store_mut().videos.slots.finish_loading(&key, token, click_href.clone(), None);
                    tx.instant();
                }
            }
        })
    }
}

pub(crate) fn reply<S: TimelineHost>(s: &S, p: &Pal, session: &str, row_key: &str, src: &str, streaming: bool, render: impl Fn(Range<usize>, &str) -> El) -> Option<El> {
    // During streaming the final paragraph may still acquire more prose.
    if streaming || !src.contains('[') || !opencode_kit::path::mentions_video(src) { return None; }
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
        } else { None };
        if let Some(href) = candidate {
            let before = src[..range.start].rsplit('\n').next().unwrap_or("");
            let after = src[range.end..].split('\n').next().unwrap_or("");
            if before.trim().is_empty() && after.trim().is_empty() && !src[range.clone()].contains('\n')
                && let Some(display_path) = s.reply_video_source(session, href)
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
            Event::End(_) => { depth -= 1; if depth == 0 { paragraph = false; } }
            _ => {}
        }
    }
    if clips.is_empty() { return None; }
    // Keep every clip control inline beside its link even when document-wide reference definitions
    // are present, appending reference definitions invisibly to each Markdown slice.
    let mut out = col().w_full().gap(8.0);
    let mut from = 0;
    let mut key_buf = [0u8; 32];
    for embed in clips {
        let end = embed.end;
        let key = format_index_key(b"md-", from, &mut key_buf);
        out.push_child(render(from..end, &ref_defs).key(key));
        out.push_child(s.media_store().videos.view(s, p, session, row_key, &embed));
        from = end;
    }
    if has_visible_markdown(&src[from..], &ref_defs) {
        let key = format_index_key(b"md-", from, &mut key_buf);
        out.push_child(render(from..src.len(), &ref_defs).key(key));
    }
    Some(out)
}

//! Non-generic image viewer state transitions, polling, and reply-strip lookup helpers compiled
//! once inside `session-view` behind [`ViewerOps`].

use std::rc::Rc;

use opencode_kit::model::{Attachment, Transcript};
use rune::{AnimExt, Image, Key, KeyEvent, Spring, Tx};
use rune_knobs::Knobs;

use super::super::MediaStore;
use super::{FadeEvent, GalleryStrip, HELD, Landing, Strip, Viewing, inner};
use crate::TimelineHost;
use crate::detail::Detail;
use crate::line_reveal::Hold;
use crate::media::index::ReplyIndex;
use crate::timeline::Projection;

/// Dyn-compatible host boundary for non-generic image viewer helpers.
///
/// Read-only methods inspect `TimelineHost::media_store` without calling `media_store_mut` so
/// tracked host state stays clean until a clip, resolution promotion, or zoom glide mutates it.
pub(super) trait ViewerOps: 'static {
    fn knobs(&self) -> &Knobs;
    fn reduced_motion(&self) -> bool;
    fn smooth_timeline(&self) -> bool;
    fn active_session_id(&self) -> Option<&str>;
    fn reply_index(&self, session: &str) -> Option<&ReplyIndex>;
    fn session_directory(&self, session: &str) -> Option<&str>;
    fn full_codemode(&self, session: &str) -> bool;
    fn transcript_media(&self) -> bool;
    fn timeline_detail(&self) -> Detail;
    fn line_hold(&self) -> &Hold;
    fn media_store(&self) -> &MediaStore;
    fn media_store_mut(&mut self) -> &mut MediaStore;
    fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
    fn timeline_rows(&self, t: &Transcript) -> Rc<Projection>;
    fn chips(&self, body: &str) -> Option<String>;
    fn on_landing_complete(&self, tx: &mut Tx, token: u64);
}

const _: Option<&dyn ViewerOps> = None;

impl<S: TimelineHost> ViewerOps for S {
    fn knobs(&self) -> &Knobs {
        <S as TimelineHost>::knobs(self)
    }
    fn reduced_motion(&self) -> bool {
        <S as TimelineHost>::reduced_motion(self)
    }
    fn smooth_timeline(&self) -> bool {
        <S as TimelineHost>::smooth_timeline(self)
    }
    fn active_session_id(&self) -> Option<&str> {
        <S as TimelineHost>::active_session_id(self)
    }
    fn reply_index(&self, session: &str) -> Option<&ReplyIndex> {
        <S as TimelineHost>::reply_index(self, session)
    }
    fn session_directory(&self, session: &str) -> Option<&str> {
        <S as TimelineHost>::session_directory(self, session)
    }
    fn full_codemode(&self, session: &str) -> bool {
        <S as TimelineHost>::full_codemode(self, session)
    }
    fn transcript_media(&self) -> bool {
        <S as TimelineHost>::transcript_media(self)
    }
    fn timeline_detail(&self) -> Detail {
        <S as TimelineHost>::timeline_detail(self)
    }
    fn line_hold(&self) -> &Hold {
        <S as TimelineHost>::line_hold(self)
    }
    fn media_store(&self) -> &MediaStore {
        <S as TimelineHost>::media_store(self)
    }
    fn media_store_mut(&mut self) -> &mut MediaStore {
        <S as TimelineHost>::media_store_mut(self)
    }
    fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
        let _ = <S as TimelineHost>::with_transcript(self, session, f);
    }
    fn timeline_rows(&self, t: &Transcript) -> Rc<Projection> {
        crate::timeline::rows(self, t)
    }
    fn chips(&self, body: &str) -> Option<String> {
        crate::session_chips::chips(self, body)
    }
    fn on_landing_complete(&self, tx: &mut Tx, token: u64) {
        tx.on_anim_complete(token, |s: &mut S, _, _| {
            <S as TimelineHost>::media_store_mut(s)
                .header_fade
                .step(FadeEvent::FlightEnded);
        });
    }
}

#[inline(never)]
pub(super) fn flight(knobs: &Knobs) -> Spring {
    Spring::new(knobs.get(&crate::knobs::IMAGE_FLIGHT), 0.0)
}

#[inline(never)]
fn show(store: &mut MediaStore, v: Viewing) {
    store.zoom.reset();
    store.viewing = Some(v);
}

#[inline(never)]
pub(super) fn open(s: &mut dyn ViewerOps, v: Viewing, tx: &mut Tx) {
    show(s.media_store_mut(), v);
    if !s.reduced_motion() {
        tx.animated();
    }
    tx.focus(rune_kit::image_zoom::CLOSE_KEY, false);
}

#[inline(never)]
pub(super) fn view_image(
    s: &mut dyn ViewerOps,
    key: &str,
    files: &[Attachment],
    index: usize,
    tx: &mut Tx,
) -> bool {
    let strip = Strip::new(key, files.into(), index);
    let id = strip.id();
    let gallery = reply_strip(s, &id).unwrap_or_else(|| GalleryStrip::from_strip(&strip));
    let Some(v) = inner::viewing_in(s.media_store(), gallery) else {
        return false;
    };
    open(s, v, tx);
    true
}

#[inline(never)]
pub(super) fn reply_strip(s: &dyn ViewerOps, target_id: &str) -> Option<GalleryStrip> {
    let session = s.active_session_id()?;
    let ctx = inner::ReplyStripCtx {
        index: s.reply_index(session),
        directory: s.session_directory(session),
        script_diffs: s.full_codemode(session),
        transcript_media: s.transcript_media(),
        knobs: s.knobs(),
        detail: s.timeline_detail(),
        line_hold: s.line_hold(),
        md: &s.media_store().markdown,
    };
    let chips = |body: &str| s.chips(body);
    let mut found = None;
    s.visit_transcript(session, &mut |t| {
        let proj = s.timeline_rows(t);
        found = inner::reply_strip_in(t, &proj, &ctx, target_id, &chips);
    });
    found
}

/// ← and →: the reply's or gallery's previous or next picture, fitted, stopping at either end
/// (`packages/ui/src/components/image-preview.tsx`, `opencode#68452`). Zoomed in, the arrows
/// leave the current image alone. The viewer takes every bare arrow, so none moves the timeline's
/// focus behind it.
#[inline(never)]
pub(super) fn arrow(s: &mut dyn ViewerOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt || m.logo || m.shift || !matches!(ev.key, Key::Left | Key::Right) {
        return false;
    }
    if s.media_store().zoom.owns_escape() {
        return true;
    }
    if let Some(v) = inner::next_strip_viewing(s.media_store(), ev.key == Key::Left) {
        // Swap in place as official Desktop does (`image-preview.tsx:59-60`) rather than
        // cross-flying outgoing and incoming thumbnails across the screen.
        tx.instant();
        show(s.media_store_mut(), v);
    }
    true
}

#[inline(never)]
pub(super) fn poll(s: &mut dyn ViewerOps, now: f64, tx: &mut Tx) -> bool {
    // Touch the tracked host store only when a clip changes, a full-res lightbox fetch/decode
    // transitions state, or a zoom glide is running.
    let active = s.active_session_id();
    let animate_hide = s.smooth_timeline() && !s.reduced_motion();
    let clips = s.media_store().videos.poll(active, animate_hide, tx)
        | s.media_store().audio.poll(active, tx);
    if clips {
        let _ = s.media_store_mut();
    }
    let event = inner::poll_resolution_event(s.media_store());
    let (promoted, size_changed) = match event {
        Some((ev, nat)) => inner::apply_resolution_event(s.media_store_mut(), ev, nat),
        None => (false, false),
    };
    if size_changed && !s.reduced_motion() {
        tx.animated();
    }
    clips | promoted | (s.media_store().zoom.gliding() && s.media_store_mut().zoom.poll(now, tx))
}

/// Only a fully visible thumbnail can fly home above the header and composer.
#[inline(never)]
pub(super) fn landing(
    s: &dyn ViewerOps,
    id: &str,
    window_layout: &dyn Fn(&str) -> Option<[f32; 4]>,
) -> Landing {
    let home = window_layout(HELD);
    let port = if id.starts_with("composer:") {
        window_layout("attachments-scroll")
    } else {
        if let (Some([_, y, _, h]), Some([_, top, _, height])) =
            (home, window_layout("timeline-top-fade"))
            && y < top + height
            && y + h > top
        {
            return Landing::HeaderFade;
        }
        s.active_session_id()
            .and_then(|id| window_layout(&format!("timeline-stage-{id}")))
    };
    if inner::rect_in_port(home, port) {
        Landing::Unclipped
    } else {
        Landing::Clipped
    }
}

#[inline(never)]
pub(super) fn close(s: &mut dyn ViewerOps, tx: &mut Tx, landing: &Landing) {
    s.media_store_mut().viewing = None;
    if s.reduced_motion() {
        return;
    }
    tx.animated();
    match landing {
        Landing::Unclipped => tx.unclipped_flights(),
        Landing::Clipped => {}
        Landing::HeaderFade => {
            const IMAGE_LANDING: u64 = u64::from_be_bytes(*b"img-land");
            s.media_store_mut()
                .header_fade
                .step(FadeEvent::ReturnThroughHeader);
            tx.motion_curve(flight(s.knobs()).completion(IMAGE_LANDING));
            s.on_landing_complete(tx, IMAGE_LANDING);
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn open_markdown_image(
    s: &mut dyn ViewerOps,
    id: &str,
    name: &str,
    dir: Option<&str>,
    src: &str,
    fallback: Image,
    fallback_nat: Option<[u32; 2]>,
    tx: &mut Tx,
) {
    let strip = reply_strip(s, id);
    let v = Viewing::for_markdown(
        &s.media_store().markdown,
        id.to_owned(),
        name.to_owned(),
        dir.map(str::to_owned),
        src.to_owned(),
        fallback,
        fallback_nat,
        strip,
    );
    open(s, v, tx);
}

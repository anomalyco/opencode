//! Lazy WebAssembly code-splitting hook table and readiness bridge routing experimental
//! `transcript_media`, tool media bento/audio galleries (`gallery`, `bento`, `audio`, `turn`,
//! `tools`, and [`UiState`] byte accounting), and [`crate::tools::media`] tool rows and wire
//! metadata decoding into the existing `#[rune::split("media_lightbox")]`
//! chunk.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Inherits
//! `#![forbid(unsafe_code)]` from `session-view`'s crate root. Entrypoints live on
//! [`DetailsSplitBridge`] so `session-view/src/lib.rs` and `diagram/mod.rs` stay untouched.

use std::any::{Any, TypeId};
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{Attachment, Message, ToolPayload, Transcript};
use rune::{El, Tracked, Tx};

use super::audio::AudioClips;
use super::gallery::{
    GalleryArgs, ReplyMdArgs, render_gallery_impl, reply_markdown_impl, turn_gallery_impl,
};
use super::index::ReplyIndex;
use super::knobs::Config;
use super::parse::MediaTag;
use super::tools::gallery_for_tool_impl;
use super::turn::{
    TurnMediaFiles, gallery_for_turn_impl, text_media_stamp_impl, tool_media_stamp_impl,
    turn_id_impl, turn_media_impl, turn_media_stamp_impl, turn_range_impl, turn_tool_media_impl,
};
use super::{ClipKey, UiState};
use crate::TimelineHost;
use crate::detail::Detail;
use crate::diagram::{DetailsSplitBridge, LightboxLoadState, lightbox_state, request_lightbox_load};
use crate::images::{MediaStore, shows};
use crate::palette::Pal;
use crate::tools::media::{
    cache_bytes_impl, job_stamp_impl, own_media_impl, rest_trim_impl, shows_body_impl, tool_impl,
};
use crate::tools::{Call, Ctx};

type FinishLoadingFn = fn(&AudioClips, &ClipKey, u64, String, Option<String>) -> bool;
type GalleryFn = fn(&dyn Any, &Pal, GalleryArgs<'_>) -> Option<El>;
#[allow(clippy::type_complexity)]
type ReplyMarkdownFn =
    fn(&dyn Any, &Pal, ReplyMdArgs<'_>, &dyn Fn(Range<usize>, &str) -> El) -> Option<El>;
type TurnGalleryFn = fn(&dyn Any, &Pal, &str, &TurnMediaFiles, &Config, f32) -> Option<El>;
type ToolGalleryFn = fn(&dyn Any, &Pal, &str, &[Attachment], &[String]) -> Option<El>;
type TurnIdFn = for<'a> fn(&'a Transcript, usize) -> &'a str;
type GalleryForTurnFn =
    fn(&str, &[Message], &str, &Config, Detail, Option<&ReplyIndex>) -> Option<TurnMediaFiles>;
type HostStampFn = fn(&dyn Any, &Transcript, usize, u64, Detail) -> u64;
type MediaToolShowsBodyFn = fn(&dyn Any, Ctx<'_>, &Call<'_>, MediaTag) -> bool;
type MediaToolViewFn = fn(&dyn Any, &Pal, Ctx<'_>, &Call<'_>, MediaTag) -> Option<El>;

pub(super) enum ToolGallery {
    Rendered(Option<El>),
    Fallback,
}

#[derive(Clone, Copy)]
struct MediaHooks {
    host: TypeId,
    ui_state_estimated_bytes: fn(&UiState) -> usize,
    audio_slots_bytes: fn(&AudioClips) -> usize,
    audio_finish_loading: FinishLoadingFn,
    audio_has_active_work: fn(&AudioClips) -> bool,
    audio_poll: fn(&AudioClips, Option<&str>, &mut Tx) -> bool,
    render_gallery: GalleryFn,
    reply_markdown: ReplyMarkdownFn,
    turn_gallery: TurnGalleryFn,
    gallery_for_tool: ToolGalleryFn,
    turn_range: fn(&Transcript, usize) -> Range<usize>,
    turn_id: TurnIdFn,
    turn_media: fn(&[Message], &str, &[String]) -> Vec<String>,
    turn_tool_media: fn(&[Message], Detail) -> Vec<String>,
    gallery_for_turn: GalleryForTurnFn,
    text_media_stamp: HostStampFn,
    turn_media_stamp: HostStampFn,
    tool_media_stamp: fn(&Transcript, usize, u64) -> u64,
    media_tool_cache_bytes: fn() -> usize,
    media_tool_rest_trim: fn(bool),
    media_tool_own_media: fn(MediaTag, &ToolPayload) -> bool,
    media_tool_job_stamp: fn(&dyn Any, MediaTag, &ToolPayload) -> Option<u64>,
    media_tool_shows_body: MediaToolShowsBodyFn,
    media_tool_view: MediaToolViewFn,
}

thread_local! {
    static HOOKS: Cell<Option<MediaHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static DEFERRED: Cell<bool> = const { Cell::new(false) };
    static FAILURE_NOTIFIED: Cell<bool> = const { Cell::new(false) };
}

fn render_gallery_hook<S: TimelineHost>(
    host: &dyn Any,
    p: &Pal,
    args: GalleryArgs<'_>,
) -> Option<El> {
    host.downcast_ref::<S>().and_then(|s| render_gallery_impl(s, p, args))
}

fn reply_markdown_hook<S: TimelineHost>(
    host: &dyn Any,
    p: &Pal,
    args: ReplyMdArgs<'_>,
    render: &dyn Fn(Range<usize>, &str) -> El,
) -> Option<El> {
    host.downcast_ref::<S>().and_then(|s| reply_markdown_impl(s, p, args, render))
}

fn turn_gallery_hook<S: TimelineHost>(
    host: &dyn Any,
    p: &Pal,
    session: &str,
    media: &TurnMediaFiles,
    cfg: &Config,
    width: f32,
) -> Option<El> {
    host.downcast_ref::<S>().and_then(|s| turn_gallery_impl(s, p, session, media, cfg, width))
}

fn gallery_for_tool_hook<S: TimelineHost>(
    host: &dyn Any,
    p: &Pal,
    key: &str,
    files: &[Attachment],
    named: &[String],
) -> Option<El> {
    host.downcast_ref::<S>().and_then(|s| gallery_for_tool_impl(s, p, key, files, named))
}

fn text_media_stamp_hook<S: TimelineHost>(
    host: &dyn Any,
    t: &Transcript,
    message: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    host.downcast_ref::<S>().map_or(0, |s| text_media_stamp_impl(s, t, message, media_cfg, detail))
}

fn turn_media_stamp_hook<S: TimelineHost>(
    host: &dyn Any,
    t: &Transcript,
    idx: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    host.downcast_ref::<S>().map_or(0, |s| turn_media_stamp_impl(s, t, idx, media_cfg, detail))
}

fn media_tool_job_stamp_hook<S: TimelineHost>(
    host: &dyn Any,
    kind: MediaTag,
    payload: &ToolPayload,
) -> Option<u64> {
    host.downcast_ref::<S>().and_then(|s| job_stamp_impl(s, kind, payload))
}

fn media_tool_shows_body_hook<S: TimelineHost>(
    host: &dyn Any,
    cx: Ctx<'_>,
    c: &Call<'_>,
    kind: MediaTag,
) -> bool {
    host.downcast_ref::<S>().is_some_and(|s| shows_body_impl(s, cx, c, kind))
}

fn media_tool_view_hook<S: TimelineHost>(
    host: &dyn Any,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    kind: MediaTag,
) -> Option<El> {
    host.downcast_ref::<S>().map(|s| tool_impl(s, p, cx, c, kind))
}

impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn install_media_for<S: TimelineHost>() {
        HOOKS.set(Some(MediaHooks {
            host: TypeId::of::<S>(),
            ui_state_estimated_bytes: UiState::estimated_bytes_impl,
            audio_slots_bytes: AudioClips::slots_bytes_impl,
            audio_finish_loading: AudioClips::finish_loading_impl,
            audio_has_active_work: AudioClips::has_active_work_impl,
            audio_poll: AudioClips::poll_impl,
            render_gallery: render_gallery_hook::<S>,
            reply_markdown: reply_markdown_hook::<S>,
            turn_gallery: turn_gallery_hook::<S>,
            gallery_for_tool: gallery_for_tool_hook::<S>,
            turn_range: turn_range_impl,
            turn_id: turn_id_impl,
            turn_media: turn_media_impl,
            turn_tool_media: turn_tool_media_impl,
            gallery_for_turn: gallery_for_turn_impl,
            text_media_stamp: text_media_stamp_hook::<S>,
            turn_media_stamp: turn_media_stamp_hook::<S>,
            tool_media_stamp: tool_media_stamp_impl,
            media_tool_cache_bytes: cache_bytes_impl,
            media_tool_rest_trim: rest_trim_impl,
            media_tool_own_media: own_media_impl,
            media_tool_job_stamp: media_tool_job_stamp_hook::<S>,
            media_tool_shows_body: media_tool_shows_body_hook::<S>,
            media_tool_view: media_tool_view_hook::<S>,
        }));
    }

    #[doc(hidden)]
    pub fn on_media_split_state_changed(store: &MediaStore) -> bool {
        let should_notify = match lightbox_state() {
            LightboxLoadState::Ready => {
                FAILURE_NOTIFIED.set(false);
                DEFERRED.replace(false)
            }
            LightboxLoadState::Failed { .. } => DEFERRED.get() && !FAILURE_NOTIFIED.replace(true),
            LightboxLoadState::Idle | LightboxLoadState::Loading => false,
        };
        if !should_notify {
            return false;
        }
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
        store.media_ui.invalidate();
        true
    }

    #[inline]
    pub(crate) fn media_tool_cache_bytes() -> usize {
        HOOKS.get().map_or(0, |h| (h.media_tool_cache_bytes)())
    }

    #[inline]
    pub(crate) fn media_tool_rest_trim(full_rest: bool) {
        if let Some(h) = HOOKS.get() {
            (h.media_tool_rest_trim)(full_rest);
        }
    }

    #[inline]
    pub(crate) fn media_tool_own_media(kind: MediaTag, payload: &ToolPayload) -> bool {
        if let Some(h) = HOOKS.get() {
            return (h.media_tool_own_media)(kind, payload);
        }
        defer_and_request();
        false
    }

    #[inline]
    pub(crate) fn media_tool_job_stamp<S: TimelineHost>(
        s: &S,
        kind: MediaTag,
        payload: &ToolPayload,
    ) -> Option<u64> {
        host_hooks::<S>().and_then(|h| (h.media_tool_job_stamp)(s, kind, payload))
    }

    #[inline]
    pub(crate) fn media_tool_shows_body<S: TimelineHost>(
        s: &S,
        cx: Ctx<'_>,
        c: &Call<'_>,
        kind: MediaTag,
    ) -> bool {
        if let Some(h) = host_hooks::<S>() {
            return (h.media_tool_shows_body)(s, cx, c, kind);
        }
        defer_and_request();
        false
    }

    #[inline]
    pub(crate) fn media_tool_view<S: TimelineHost>(
        s: &S,
        p: &Pal,
        cx: Ctx<'_>,
        c: &Call<'_>,
        kind: MediaTag,
    ) -> Option<El> {
        if let Some(h) = host_hooks::<S>() {
            return (h.media_tool_view)(s, p, cx, c, kind);
        }
        defer_and_request();
        None
    }
}

#[inline]
fn host_hooks<S: TimelineHost>() -> Option<MediaHooks> {
    HOOKS.get().filter(|h| h.host == TypeId::of::<S>())
}

#[inline]
fn defer_and_request() {
    let first = !DEFERRED.replace(true);
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
    if first && lightbox_state() == LightboxLoadState::Idle {
        request_lightbox_load();
    }
}

#[inline]
pub(super) fn ui_state_estimated_bytes(ui: &UiState) -> usize {
    HOOKS.get().map_or(0, |h| (h.ui_state_estimated_bytes)(ui))
}

#[inline]
pub(super) fn audio_slots_bytes(clips: &AudioClips) -> usize {
    HOOKS.get().map_or(0, |h| (h.audio_slots_bytes)(clips))
}

#[inline]
pub(super) fn audio_finish_loading(
    clips: &AudioClips,
    key: &ClipKey,
    token: u64,
    href: String,
    source: Option<String>,
) -> bool {
    HOOKS.get().is_some_and(|h| (h.audio_finish_loading)(clips, key, token, href, source))
}

#[inline]
pub(super) fn audio_has_active_work(clips: &AudioClips) -> bool {
    HOOKS.get().is_some_and(|h| (h.audio_has_active_work)(clips))
}

#[inline]
pub(super) fn audio_poll(clips: &AudioClips, active: Option<&str>, tx: &mut Tx) -> bool {
    HOOKS.get().is_some_and(|h| (h.audio_poll)(clips, active, tx))
}

#[inline]
pub(super) fn render_gallery<S: TimelineHost>(
    s: &S,
    p: &Pal,
    args: GalleryArgs<'_>,
) -> Option<El> {
    if let Some(h) = host_hooks::<S>() {
        return (h.render_gallery)(s, p, args);
    }
    if args.paths.is_empty() || args.width <= 0.0 || args.width.is_nan() {
        return None;
    }
    defer_and_request();
    None
}

#[inline]
pub(super) fn reply_markdown<S: TimelineHost>(
    s: &S,
    p: &Pal,
    args: ReplyMdArgs<'_>,
    render: &dyn Fn(Range<usize>, &str) -> El,
) -> Option<El> {
    if let Some(h) = host_hooks::<S>() {
        return (h.reply_markdown)(s, p, args, render);
    }
    if !args.cfg.enabled {
        return None;
    }
    defer_and_request();
    None
}

#[inline]
pub(super) fn turn_gallery<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    media: &TurnMediaFiles,
    cfg: &Config,
    width: f32,
) -> Option<El> {
    if let Some(h) = host_hooks::<S>() {
        return (h.turn_gallery)(s, p, session, media, cfg, width);
    }
    if media.paths.is_empty() || !cfg.enabled || !cfg.turn {
        return None;
    }
    defer_and_request();
    None
}

#[inline]
pub(super) fn gallery_for_tool<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    files: &[Attachment],
    named: &[String],
) -> ToolGallery {
    if let Some(h) = host_hooks::<S>() {
        return ToolGallery::Rendered((h.gallery_for_tool)(s, p, key, files, named));
    }
    if !shows(files) {
        return ToolGallery::Rendered(None);
    }
    defer_and_request();
    if FAILURE_NOTIFIED.get() || matches!(lightbox_state(), LightboxLoadState::Failed { .. }) {
        FAILURE_NOTIFIED.set(true);
        return ToolGallery::Fallback;
    }
    ToolGallery::Rendered(None)
}

#[inline]
pub(super) fn turn_range(t: &Transcript, idx: usize) -> Range<usize> {
    HOOKS.get().map_or(0..0, |h| (h.turn_range)(t, idx))
}

#[inline]
pub(super) fn turn_id(t: &Transcript, idx: usize) -> &str {
    HOOKS.get().map_or("", |h| (h.turn_id)(t, idx))
}

#[inline]
pub(super) fn turn_media(messages: &[Message], shown: &str, skip: &[String]) -> Vec<String> {
    if let Some(h) = HOOKS.get() {
        return (h.turn_media)(messages, shown, skip);
    }
    defer_and_request();
    Vec::new()
}

#[inline]
pub(super) fn turn_tool_media(messages: &[Message], detail: Detail) -> Vec<String> {
    if let Some(h) = HOOKS.get() {
        return (h.turn_tool_media)(messages, detail);
    }
    defer_and_request();
    Vec::new()
}

#[inline]
pub(super) fn gallery_for_turn(
    id: &str,
    messages: &[Message],
    last_text: &str,
    cfg: &Config,
    detail: Detail,
    index: Option<&ReplyIndex>,
) -> Option<TurnMediaFiles> {
    if let Some(h) = HOOKS.get() {
        return (h.gallery_for_turn)(id, messages, last_text, cfg, detail, index);
    }
    if !cfg.enabled || !cfg.turn {
        return None;
    }
    defer_and_request();
    None
}

#[inline]
pub(super) fn text_media_stamp<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    message: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    if let Some(h) = host_hooks::<S>() {
        return (h.text_media_stamp)(s, t, message, media_cfg, detail);
    }
    defer_and_request();
    0
}

#[inline]
pub(super) fn turn_media_stamp<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    idx: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    if let Some(h) = host_hooks::<S>() {
        return (h.turn_media_stamp)(s, t, idx, media_cfg, detail);
    }
    defer_and_request();
    0
}

#[inline]
pub(super) fn tool_media_stamp(t: &Transcript, start: usize, media_cfg: u64) -> u64 {
    if let Some(h) = HOOKS.get() {
        return (h.tool_media_stamp)(t, start, media_cfg);
    }
    defer_and_request();
    0
}

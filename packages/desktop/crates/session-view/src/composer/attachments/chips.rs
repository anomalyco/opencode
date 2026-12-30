//! Composer attachment chip strip, cards, progress ring, and file type labels.

use std::borrow::Cow;

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Live, ScrollPos, SurfaceFit, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::super::ComposerHost;
use opencode_kit::{model::Attachment, prompt::PathAttachment};
use crate::focus::FocusExt;
use crate::images::{Fetched, Strip, identity, opens};
use crate::palette::Pal;
use crate::user_parts::{CARD_SUBTITLE, CARD_TITLE};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[path = "split_bridge.rs"]
#[doc(hidden)]
pub mod split_bridge;

/// Image and loading footprint (OpenCode 26f2522e60, `packages/app/src/composer/editor/editor.tsx`).
const THUMB: (f32, f32) = (78.0, 52.0);

mod ops {
    use std::sync::Arc;

    use opencode_kit::model::Attachment;
    use opencode_kit::prompt::PathAttachment;
    use rune::{El, Image};
    use rune_knobs::Knobs;

    use super::{ComposerHost, Strip, opens, remove_button, with_alt_mention};
    use crate::TimelineHost;
    use crate::images::MediaStore;
    use crate::palette::Pal;

    pub(super) enum RemoveKind {
        Attachment(String),
        Path(String),
        Upload(String),
    }

    pub(super) trait ChipsOps: 'static {
        fn quote_chips(&self, p: &Pal) -> Vec<El>;
        fn attachments(&self) -> &[Attachment];
        fn path_attachments(&self) -> &[PathAttachment];
        fn uploading(&self) -> Vec<(String, String, u32)>;
        fn active_attachment(&self) -> Option<String>;
        fn alt_held(&self) -> bool;
        fn attachment_epoch(&self) -> u64;
        fn queue_card_key(&self, file: &str) -> Option<String>;
        fn knobs(&self) -> &Knobs;
        fn media_store(&self) -> &MediaStore;
        fn smooth_timeline(&self) -> bool;
        fn reduced_motion(&self) -> bool;
        fn with_alt_mention(&self, target: El, alt_held: bool, att_key: &str, retain: Option<Arc<()>>) -> El;
        fn open_image(&self, thumb: El, held: El, strip: Strip, img: Image) -> El;
        fn remove_btn(&self, p: &Pal, name: &str, w: f32, kind: RemoveKind) -> El;
    }

    const _: Option<&dyn ChipsOps> = None;

    impl<S: ComposerHost> ChipsOps for S {
        fn quote_chips(&self, p: &Pal) -> Vec<El> { <S as ComposerHost>::composer_quote_chips(self, p) }
        fn attachments(&self) -> &[Attachment] { <S as ComposerHost>::composer_attachments(self) }
        fn path_attachments(&self) -> &[PathAttachment] { <S as ComposerHost>::composer_path_attachments(self) }
        fn uploading(&self) -> Vec<(String, String, u32)> { <S as ComposerHost>::composer_uploading(self) }
        fn active_attachment(&self) -> Option<String> { <S as ComposerHost>::composer_active_attachment(self) }
        fn alt_held(&self) -> bool { <S as ComposerHost>::composer_alt_held(self) }
        fn attachment_epoch(&self) -> u64 { <S as TimelineHost>::working_state(self).fades.attachment_epoch() }
        fn queue_card_key(&self, file: &str) -> Option<String> { <S as ComposerHost>::composer_queue_card_key(self, file) }
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        fn smooth_timeline(&self) -> bool { <S as TimelineHost>::smooth_timeline(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn with_alt_mention(&self, target: El, alt_held: bool, att_key: &str, retain: Option<Arc<()>>) -> El { with_alt_mention::<S>(target, alt_held, att_key, retain) }
        fn open_image(&self, thumb: El, held: El, strip: Strip, img: Image) -> El { opens(self, thumb, held, strip, img, None) }
        fn remove_btn(&self, p: &Pal, name: &str, w: f32, kind: RemoveKind) -> El {
            remove_button(p, name, w, move |s: &mut S| match &kind {
                RemoveKind::Attachment(id) => s.composer_remove_attachment(id),
                RemoveKind::Path(path) => s.composer_remove_path_attachment(path),
                RemoveKind::Upload(id) => s.composer_cancel_upload(id),
            })
        }
    }
}

/// Renders the composer's attachment chips: quote cards, image thumbnails, `160px` file
/// cards, and in-progress uploads, each with a round hover remove button.
#[inline]
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn chips<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    split_bridge::chips(s, p)
}

/// Renders the composer's attachment chips: quote cards, image thumbnails, `160px` file
/// cards, and in-progress uploads, each with a round hover remove button.
#[inline]
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub fn chips<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    chips_inner(s, p, None)
}

pub(crate) fn preview_chips<S: ComposerHost>(s: &S, p: &Pal, files: &[Attachment], paths: &[PathAttachment], cards: Vec<El>) -> Option<El> {
    chips_inner(s, p, Some((files, paths, cards)))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline(never)]
fn chips_impl<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    chips_inner(s, p, None)
}

#[inline]
fn reset_fades() {
    FADE_LEFT.with(|o| o.set(0.0));
    FADE_RIGHT.with(|o| o.set(0.0));
}

#[inline(never)]
fn chips_inner(s: &dyn ops::ChipsOps, p: &Pal, preview: Option<(&[Attachment], &[PathAttachment], Vec<El>)>) -> Option<El> {
    let live = preview.is_none();
    let (files, paths, quotes) = preview.unwrap_or_else(|| (s.attachments(), s.path_attachments(), s.quote_chips(p)));
    let uploading = if live { s.uploading() } else { Vec::new() };
    if quotes.is_empty() && files.is_empty() && paths.is_empty() && uploading.is_empty() {
        if live { reset_fades(); }
        return None;
    }
    let active_att = live.then(|| s.active_attachment()).flatten();
    let alt_held = live && s.alt_held();
    let att_epoch = s.attachment_epoch();
    let queue_card = |card: El, file: &str| match live.then(|| s.queue_card_key(file)).flatten() {
        Some(key) => card.matched(key),
        None => card,
    };
    let chip_fade = opencode_ui::popover::motion::slide(s.knobs());
    let focus_ring = rune::Shadow { spread: 2.0, color: p.v2.border_focus, ..rune::Shadow::default() };
    // Chips come and go as the composer's height is already animating; their own exit must not
    // fade in place for 180 ms under Reduce Motion and overlap the row that takes their place.
    let mut r = row()
        .key("attachments-strip")
        .px(8.0)
        .pt(8.0)
        .pb(4.0)
        .gap(8.0)
        .child_exit(Transition::none())
        .children(quotes);
    for f in files {
        let id = identity(f);
        let att_key = opencode_kit::prompt::inline_attachment_key(f);
        let active = active_att.as_deref() == Some(att_key.as_str());
        let store = s.media_store();
        let (w, body) = match store.image_sized(f, 160.0) {
            Some(img) if !img.is_ready() => (THUMB.0, thumb_flight(att_epoch, &id)),
            Some(img) if img.error().is_none() => {
                let mut thumb = el().key("attachment-thumb").label(f.name.clone()).size(THUMB.0, THUMB.1).radius(6.0).fill(p.layer2).pixels_fit(img.pixels(), SurfaceFit::Fill);
                if !active {
                    thumb = thumb.child(el().key("thumb-ring").absolute(0.0, 0.0).size(THUMB.0, THUMB.1).radius(6.0).box_shadow(Pal::ring_in(p.border)).inert().a11y_hidden());
                }
                let inner = if alt_held {
                    s.with_alt_mention(thumb, true, &att_key, store.retain_pin(f))
                } else {
                    let held = el().key("held").size(THUMB.0, THUMB.1);
                    s.open_image(thumb, held, Strip::new(format!("composer:{id}"), std::sync::Arc::from([f.clone()]), 0), img)
                };
                (THUMB.0, thumb_flight(att_epoch, &id).child(inner))
            }
            None if f.is_image() && store.fetched(f) == Some(Fetched::Loading) => {
                (THUMB.0, thumb_flight(att_epoch, &id).fill(p.layer2).box_shadow(Pal::ring_in(p.border)))
            }
            _ => {
                let face = card_frame(p, p.hover, &f.name, file_subtitle_text(p, rune::TextStr::from(type_label_cow(&f.name)))).help(f.name.clone()).help_above();
                let face = if f.is_image() { face } else { queue_card(face, &att_key) };
                (160.0, s.with_alt_mention(face, alt_held, &att_key, None))
            }
        };
        let remove = s.remove_btn(p, &f.name, w, ops::RemoveKind::Attachment(id.clone()));
        r = r.child(with_prefixed_key("chip-", &id, |k| attachment_chip(k, active, active_att.is_some() && !active, chip_fade, focus_ring, body, remove)));
    }
    for f in paths {
        let att_key = opencode_kit::prompt::path_attachment_key(&f.path);
        let active = active_att.as_deref() == Some(att_key.as_str());
        let remove = s.remove_btn(p, &f.name, 160.0, ops::RemoveKind::Path(f.path.clone()));
        // Official wraps composer file cards in `<Tooltip value={file.path} placement="top">` (`editor.tsx:848`).
        let body = s.with_alt_mention(queue_card(path_card(p, f), &att_key).help(f.path.clone()).help_above(), alt_held, &att_key, None);
        r = r.child(with_prefixed_key("path-", &f.path, |k| attachment_chip(k, active, active_att.is_some() && !active, chip_fade, focus_ring, body, remove)));
    }
    // An upload's card and its cancel (`editor.tsx:880-899`).
    for (id, name, percent) in uploading {
        let cancel = s.remove_btn(p, "", 160.0, ops::RemoveKind::Upload(id.clone()));
        let trimmed = name.trim();
        let cancel = if trimmed.is_empty() {
            cancel.label_static(opencode_i18n::t!("ui.promptInput.cancelUpload"))
        } else {
            cancel.label(opencode_i18n::t!("prompt.toast.uploading.cancelFile", filename = trimmed))
        };
        r = r.child(with_prefixed_key("uploading-", &id, |k| el().key(k)).hover_group_focus().child(upload_card(p, &name, percent)).child(cancel));
    }
    if !live {
        // Only the active strip may publish its scroll position to the editor's fades.
        return Some(el().w_full().clip_corners([10.0, 10.0, 0.0, 0.0])
            .child(el().w_full().scroll_x().child(r.instant_entrances())));
    }
    // One row that scrolls sideways with no bar (`editor.tsx:758-910`), and a 24 pt bg-base
    // fade on each side that shows while chips hide under it (`attachments.css`).
    let glass = opencode_ui::glass::is_active();
    let strip = el().key("attachments-scroll").w_full().scroll_x();
    let strip = if glass {
        reset_fades();
        strip.scroll_fade(rune::ScrollFade::feather(24.0))
    } else {
        strip.on_scroll_offset(|at: ScrollPos| {
            FADE_LEFT.with(|o| o.set(if at.offset[0] > 0.1 { 1.0 } else { 0.0 }));
            FADE_RIGHT.with(|o| o.set(if at.max[0] > 0.0 && at.offset[0] < at.max[0] - 1.0 { 1.0 } else { 0.0 }));
        })
    }
    .child(r);
    // Let the slot open before the first card becomes legible. The slot's
    // feather ends in the strip's 4 pt bottom padding, clear of the resting card.
    let arrival = if s.smooth_timeline() && !s.reduced_motion() {
        let mut tr = Transition::opacity().springs(rune::SpringPair::new(opencode_ui::roll::SLIDE, rune::Spring::NONE));
        tr.insertion.opacity_window = (0.35, 1.0);
        tr
    } else {
        Transition::none()
    };
    let mut out = el()
        .key("attachments")
        .transition(arrival)
        .w_full()
        // The fades keep to the composer's rounded top corners.
        .clip_corners([10.0, 10.0, 0.0, 0.0])
        // Only the outer strip fades in. The individual chips mount whole.
        .child(strip.instant_entrances());
    if !glass {
        let fade = |key: &'static str, side: &'static rune::tls::LocalKey<Live<f32>>, angle: f32| {
            let (left, right) = if angle > 0.0 { (Some(0.0), None) } else { (None, Some(0.0)) };
            side.with(|o| {
                el().key(key)
                    .pin(left, Some(0.0), right, Some(0.0))
                    .w(24.0)
                    .linear_gradient(angle, [(0.0, p.bg_base), (1.0, p.bg_base.alpha(0.0))])
                    .live_opacity(o)
                    .inert()
            })
        };
        out = out
            .child(fade("attachments-fade-left", &FADE_LEFT, std::f32::consts::FRAC_PI_2).instant_entrances())
            .child(fade("attachments-fade-right", &FADE_RIGHT, -std::f32::consts::FRAC_PI_2).instant_entrances());
    }
    Some(out)
}

rune::tls::thread_local! {
    /// Whether chips hide under the strip's left and right edges: one composer shows at a time.
    static FADE_LEFT: Live<f32> = Live::new(0.0);
    static FADE_RIGHT: Live<f32> = Live::new(0.0);
}

/// The round button on a chip's corner that shows on hover, for a chip `w` wide.
#[inline]
pub fn remove_button<S: 'static>(
    p: &Pal,
    name: &str,
    w: f32,
    on: impl Fn(&mut S) + 'static,
) -> El {
    remove_button_inner(p, name, w).on_press(move |s: &mut S, tx: &mut Tx| {
        tx.follow_edge();
        on(s);
    })
}

#[inline(never)]
fn remove_button_inner(p: &Pal, name: &str, w: f32) -> El {
    let base = opencode_i18n::t!("ui.promptInput.removeAttachment");
    let trimmed = name.trim();
    let btn = el().key("remove").role("button");
    let btn = if trimmed.is_empty() {
        btn.label_static(base)
    } else {
        btn.label(format!("{base}: {trimmed}"))
    };
    let glass = opencode_ui::glass::is_active();
    let (fill, outline, ink) = if glass {
        (
            rune::color::hex("#18181c").unwrap_or(rune::Color::BLACK),
            rune::Color::WHITE.alpha(if p.dark { 0.44 } else { 0.80 }),
            rune::Color::WHITE,
        )
    } else {
        (p.icon_muted, p.icon_contrast, p.icon_contrast)
    };
    let btn = btn
        .absolute(w - 12.0, -4.0)
        .size(16.0, 16.0)
        .radius(8.0)
        .center()
        .focus_inset(p)
        .fill(fill)
        .outline(1.0, 0.0, outline)
        .group_opacity(if crate::style::hover_none() { 1.0 } else { 0.0 }, 1.0)
        .child(icon(&ic::XMARK_SMALL, 12.0).color(ink));
    if glass {
        btn.hover(rune::Color::WHITE.alpha(0.14)).press(rune::Color::WHITE.alpha(0.24))
    } else {
        btn
    }
}

fn thumb_flight(att_epoch: u64, id: &str) -> El {
    el().key("thumb-flight")
        .size(THUMB.0, THUMB.1)
        .radius(6.0)
        .matched(format!("composer-att-{att_epoch}-{id}"))
        .matched_motion(opencode_ui::roll::SLIDE)
}

fn with_alt_mention<S: ComposerHost>(el: El, alt_held: bool, att_key: &str, retain: Option<std::sync::Arc<()>>) -> El {
    if !alt_held {
        return el;
    }
    let mk = att_key.to_owned();
    el.preserve_focus_on_press(true).on_press(move |s: &mut S, tx: &mut Tx| {
        let _ = &retain;
        s.composer_mention_attachment(&mk, tx);
    })
}

fn attachment_chip(
    key: &str,
    active: bool,
    dimmed: bool,
    chip_fade: rune::Spring,
    focus_ring: rune::Shadow,
    body: El,
    remove: El,
) -> El {
    let mut chip = el()
        .key(key)
        .self_start()
        .radius(6.0)
        .hover_group_focus();
    if active {
        chip = chip.box_shadow(focus_ring);
    }
    let alpha = if dimmed { if opencode_ui::glass::is_active() { 0.70 } else { 0.55 } } else { 1.0 };
    chip.child(body.opacity(alpha).opacity_motion(chip_fade)).child(remove)
}

fn card_frame(p: &Pal, fill: rune::Color, title: &str, subtitle: El) -> El {
    card_ink(p, title, subtitle, None).fill(fill).box_shadow(Pal::ring_in(p.border))
}

/// Also positions the queue label over a single arriving card, even in a narrow row.
pub(crate) fn card_slot() -> El {
    col().w(160.0).padding(8.0).gap(6.0).radius(6.0)
}

pub(crate) fn card_ink(p: &Pal, title: &str, subtitle: El, opacity: Option<&rune::Tween<f32>>) -> El {
    let ink = |el: El| match opacity { Some(a) => el.live_opacity(a), None => el };
    let name = text(title).font(CARD_TITLE).color(p.text).truncate_fade().w_full();
    card_slot().key("card").child(ink(name)).child(ink(subtitle))
}

fn card_icon_subtitle(p: &Pal, glyph: &'static rune::Icon, label: &str) -> El {
    row().key("subtitle").w_full().min_h(16.0).gap(4.0).center_y()
        .child(icon(glyph, 12.0).color(p.muted))
        .child(text(label).font(CARD_SUBTITLE).color(p.muted).truncate_fade().shrink().min_w(0.0))
}

/// Card for a path-referenced attachment: directories (`application/x-directory`) render a
/// folder glyph beside the localized `Folder` subtitle; files use [`card`] with [`type_label`].
pub fn path_card(p: &Pal, r: &opencode_kit::prompt::PathAttachment) -> El {
    card_frame(p, p.hover, &r.name, path_subtitle(p, &r.name, r.mime == opencode_kit::prompt::DIRECTORY_MIME))
}

/// `AttachmentCard` (`attachment-card.css`): 160 wide, 8 in, its title over its subtitle 6
/// apart (the subtitle's line at least 16 tall), on the hover overlay with a 0.5 hairline in
/// `border-base`.
pub fn card(p: &Pal, title: &str, subtitle: String) -> El {
    card_frame(p, p.hover, title, file_subtitle(p, subtitle))
}

pub(crate) fn file_subtitle(p: &Pal, subtitle: String) -> El {
    file_subtitle_text(p, rune::TextStr::from(subtitle))
}

fn file_subtitle_text(p: &Pal, subtitle: rune::TextStr) -> El {
    row().key("subtitle").w_full().min_h(16.0).center_y().child(text(subtitle).font(CARD_SUBTITLE).color(p.muted).truncate_fade())
}

/// Reuse the composer's exact two lines while its surface morphs into a queue row.
pub fn file_caption(p: &Pal, name: &str, folder: bool) -> El {
    card_ink(p, name, path_subtitle(p, name, folder), None)
}

pub(crate) fn path_subtitle(p: &Pal, name: &str, folder: bool) -> El {
    if !folder { return file_subtitle_text(p, rune::TextStr::from(type_label_cow(name))); }
    card_icon_subtitle(p, &ic::FOLDER, opencode_i18n::t!("deepLink.open.folder"))
}

/// An upload's card (`editor.tsx:880-890`): its file's name over the progress ring and the
/// percent 4 apart.
pub fn upload_card(p: &Pal, title: &str, percent: u32) -> El {
    let subtitle = row()
        .key("subtitle")
        .w_full()
        .min_h(16.0)
        .gap(4.0)
        .center_y()
        .child(progress_circle(p, percent))
        .child(text(opencode_i18n::t!("ui.promptInput.uploading", percent = percent)).font(CARD_SUBTITLE).color(p.muted).truncate_fade());
    card_frame(p, p.hover, title, subtitle)
}

/// `ProgressCircle`'s compact look (`progress-circle.css`): a 14 pt ring, 1.5 wide, its track
/// `bg-layer-04` and the part done `icon-base` from twelve o'clock clockwise, which moves on
/// `stroke-dashoffset 0.35s cubic-bezier(0.65, 0, 0.35, 1)`. Each half of the ring is a
/// half-circle turning into a clip of its own, so the arc grows as the halves turn.
pub fn progress_circle(p: &Pal, percent: u32) -> El {
    const SIZE: f32 = 14.0;
    const STROKE: f32 = 1.5;
    let r = SIZE / 2.0 - STROKE / 2.0;
    // Clockwise from twelve o'clock, `from` to `to` turns.
    let arc = |from: f32, to: f32| -> Vec<[f32; 2]> {
        let mut pts = Vec::with_capacity(25);
        for i in 0..=24 {
            let t = std::f32::consts::TAU * (from + (to - from) * i as f32 / 24.0);
            pts.push([SIZE / 2.0 + r * t.sin(), SIZE / 2.0 - r * t.cos()]);
        }
        pts
    };
    let ring = |from: f32, to: f32, color: rune::Color| rune::Shape::with_capacity(1).view_box(SIZE, SIZE).stroke_with(arc(from, to), false, STROKE, rune::LineCap::Butt, color);
    let done = (percent.min(100) as f32) / 100.0;
    let track = if opencode_ui::glass::is_active() { p.q.border_strong } else { p.q.layer4 };
    // Settled software renderers paint the exact arc directly without rotated layers (`NeedsGpu::TurnedLayer`).
    if crate::style::settled_software() {
        let mut out = el().key("progress-circle").size(SIZE, SIZE).shape(ring(0.0, 1.0, track));
        if done > 0.0 {
            out = out.child(el().key("progress-arc").absolute(0.0, 0.0).size(SIZE, SIZE).shape(ring(0.0, done, p.icon)));
        }
        return out;
    }
    let curve = || rune::Curve::tween(0.35, rune::Easing::cubic(0.65, 0.0, 0.35, 1.0));
    // A half turned `turn` of half a circle about the ring's centre, seen through the half at `x`.
    let half = |key: &'static str, x: f32, from: f32, turn: f32| {
        el().key(key).absolute(x, 0.0).size(SIZE / 2.0, SIZE).clip_soft(0.0).child(
            el().absolute(-x, 0.0).size(SIZE, SIZE).shape(ring(from, from + 0.5, p.icon)).rotate(turn * std::f32::consts::PI).rotate_motion(curve()),
        )
    };
    el()
        .key("progress-circle")
        .size(SIZE, SIZE)
        .shape(ring(0.0, 1.0, track))
        .child(half("progress-right", SIZE / 2.0, 0.5, (done * 2.0).min(1.0)))
        .child(half("progress-left", 0.0, 0.0, (done * 2.0 - 1.0).max(0.0)))
}

/// A file sent as context without a mention (`editor.tsx:802-830`): the card on the base
/// surface (the hover overlay in dark, `attachment-card.css`), its subtitle the file's 12 pt
/// icon, then its type and lines (`TypeScript:12-20`).
pub fn context_card(p: &Pal, title: &str, icon: El, label: String) -> El {
    let sub = row().h(16.0).gap(4.0).center_y().child(icon).child(text(label).font(CARD_SUBTITLE).color(p.muted).truncate_fade().shrink().min_w(0.0));
    card_frame(p, if p.dark || opencode_ui::glass::is_active() { p.hover } else { p.bg_base }, title, sub)
}

fn type_label_cow(name: &str) -> Cow<'static, str> {
    let base = opencode_kit::path::basename(name);
    let ext = match base.rfind('.') {
        Some(i) if i > 0 => &base[i + 1..],
        _ => return Cow::Borrowed(opencode_i18n::t!("ui.common.file")),
    };
    if ext.eq_ignore_ascii_case("pdf") {
        return Cow::Borrowed("PDF");
    }
    lookup_language(ext).map_or_else(|| Cow::Owned(ext.to_uppercase()), Cow::Borrowed)
}

/// Desktop's `typeLabel` (`message-file.ts`): a source file's language by its extension, any
/// other extension in capitals, and File without one (a dotfile has none).
pub fn type_label(name: &str) -> String {
    type_label_cow(name).into_owned()
}

fn lookup_language(ext: &str) -> Option<&'static str> {
    let bytes = ext.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_EXT_LEN || !bytes.is_ascii() { return None; }
    let mut buf = [0u8; MAX_EXT_LEN];
    for (dst, &b) in buf.iter_mut().zip(bytes) { *dst = b.to_ascii_lowercase(); }
    let key = &buf[..bytes.len()];
    let (mut lo, mut hi) = (0usize, EXT_COUNT);
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        let entry = &LANGUAGES.pool[LANGUAGES.ext_off[mid] as usize..LANGUAGES.ext_off[mid + 1] as usize];
        match entry.cmp(key) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => {
                let lang = LANGUAGES.ext_lang[mid] as usize;
                let name = &LANGUAGES.pool[LANGUAGES.lang_off[lang] as usize..LANGUAGES.lang_off[lang + 1] as usize];
                let Ok(s) = core::str::from_utf8(name) else { unreachable!("ASCII") };
                return Some(s);
            }
        }
    }
    None
}

struct PackedLanguages {
    lang_off: [u16; LANG_COUNT + 1],
    ext_off: [u16; EXT_COUNT + 1],
    ext_lang: [u8; EXT_COUNT],
    pool: [u8; POOL_LEN],
}

const fn raw_dims() -> (usize, usize, usize) {
    let (mut exts_n, mut bytes, mut max_ext, mut i) = (0usize, 0usize, 0usize, 0usize);
    while i < LANG_COUNT {
        let (lang, exts) = RAW_LANGUAGES[i];
        bytes += lang.len();
        exts_n += exts.len();
        let mut j = 0usize;
        while j < exts.len() {
            let len = exts[j].len();
            bytes += len;
            if len > max_ext { max_ext = len; }
            j += 1;
        }
        i += 1;
    }
    (exts_n, bytes, max_ext)
}

const fn bytes_lt(a: &[u8], b: &[u8]) -> bool {
    let len = if a.len() < b.len() { a.len() } else { b.len() };
    let mut i = 0usize;
    while i < len {
        if a[i] != b[i] { return a[i] < b[i]; }
        i += 1;
    }
    a.len() < b.len()
}

const fn append_bytes(pool: &mut [u8; POOL_LEN], mut pos: usize, src: &[u8]) -> usize {
    let mut i = 0usize;
    while i < src.len() {
        assert!(src[i].is_ascii(), "packed language pool must be ASCII");
        pool[pos] = src[i];
        pos += 1;
        i += 1;
    }
    pos
}

const fn pack_languages() -> PackedLanguages {
    let mut out = PackedLanguages {
        lang_off: [0; LANG_COUNT + 1],
        ext_off: [0; EXT_COUNT + 1],
        ext_lang: [0; EXT_COUNT],
        pool: [0; POOL_LEN],
    };
    let mut pairs = [("", 0u8); EXT_COUNT];
    let (mut pos, mut count, mut i) = (0usize, 0usize, 0usize);
    while i < LANG_COUNT {
        let (lang, exts) = RAW_LANGUAGES[i];
        assert!(!lang.is_empty(), "language name must be non-empty");
        assert!(i <= u8::MAX as usize && pos <= u16::MAX as usize, "language table index overflow");
        out.lang_off[i] = pos as u16;
        pos = append_bytes(&mut out.pool, pos, lang.as_bytes());
        let mut j = 0usize;
        while j < exts.len() {
            let ext = exts[j];
            let bytes = ext.as_bytes();
            assert!(!bytes.is_empty(), "extension must be non-empty");
            let mut k = 0usize;
            while k < bytes.len() {
                assert!(!bytes[k].is_ascii_uppercase(), "extension must be lowercase ASCII");
                k += 1;
            }
            let mut m = count;
            while m > 0 && bytes_lt(bytes, pairs[m - 1].0.as_bytes()) {
                pairs[m] = pairs[m - 1];
                m -= 1;
            }
            assert!(m == 0 || bytes_lt(pairs[m - 1].0.as_bytes(), bytes), "duplicate extension");
            pairs[m] = (ext, i as u8);
            count += 1;
            j += 1;
        }
        i += 1;
    }
    assert!(pos <= u16::MAX as usize && count == EXT_COUNT, "packed language table mismatch");
    out.lang_off[LANG_COUNT] = pos as u16;
    let mut p = 0usize;
    while p < EXT_COUNT {
        assert!(pos <= u16::MAX as usize, "packed pool offset overflows u16");
        out.ext_off[p] = pos as u16;
        out.ext_lang[p] = pairs[p].1;
        pos = append_bytes(&mut out.pool, pos, pairs[p].0.as_bytes());
        p += 1;
    }
    assert!(pos <= u16::MAX as usize && pos == POOL_LEN, "packed pool length mismatch");
    out.ext_off[EXT_COUNT] = pos as u16;
    out
}

const LANG_COUNT: usize = RAW_LANGUAGES.len();
const RAW_DIMS: (usize, usize, usize) = raw_dims();
const EXT_COUNT: usize = RAW_DIMS.0;
const POOL_LEN: usize = RAW_DIMS.1;
const MAX_EXT_LEN: usize = RAW_DIMS.2;
/// Relocation-free `.rodata` pool packed at compile time from [`RAW_LANGUAGES`].
static LANGUAGES: PackedLanguages = pack_languages();

const RAW_LANGUAGES: &[(&str, &[&str])] = &[
    ("Assembly", &["asm", "s"]),
    ("Astro", &["astro"]),
    ("Batch File", &["bat", "cmd"]),
    ("C", &["c", "h"]),
    ("C#", &["cs"]),
    ("C++", &["cpp", "cc", "cxx", "hpp", "hh", "hxx"]),
    ("Clojure", &["clj", "cljs", "cljc", "edn"]),
    ("CSS", &["css"]),
    ("CUDA", &["cu", "cuh"]),
    ("Dart", &["dart"]),
    ("Diff", &["diff", "patch"]),
    ("Elixir", &["ex", "exs"]),
    ("Elm", &["elm"]),
    ("Erlang", &["erl", "hrl"]),
    ("F#", &["fs", "fsi", "fsx"]),
    ("Fortran", &["f", "f77", "f90", "f95", "f03", "f08", "for"]),
    ("GDScript", &["gd"]),
    ("Gleam", &["gleam"]),
    ("GLSL", &["glsl", "vert", "frag", "geom", "comp"]),
    ("Go", &["go"]),
    ("GraphQL", &["graphql", "gql"]),
    ("Groovy", &["groovy", "gradle"]),
    ("Haskell", &["hs"]),
    ("HCL", &["hcl"]),
    ("HLSL", &["hlsl"]),
    ("HTML", &["html", "htm"]),
    ("Java", &["java"]),
    ("JavaScript", &["js", "cjs", "mjs"]),
    ("JSON", &["json"]),
    ("JSON Lines", &["jsonl"]),
    ("JSON with Comments", &["jsonc"]),
    ("JSON5", &["json5"]),
    ("JSX", &["jsx"]),
    ("Julia", &["jl"]),
    ("Kotlin", &["kt", "kts"]),
    ("LaTeX", &["tex", "latex"]),
    ("Less", &["less"]),
    ("Lua", &["lua"]),
    ("Markdown", &["md", "markdown"]),
    ("MDX", &["mdx"]),
    ("Nim", &["nim"]),
    ("Nix", &["nix"]),
    ("OCaml", &["ml", "mli"]),
    ("Perl", &["pl", "pm"]),
    ("PHP", &["php"]),
    ("PowerShell", &["ps1", "psm1"]),
    ("Protocol Buffer", &["proto"]),
    ("Python", &["py", "pyi"]),
    ("R", &["r"]),
    ("Ruby", &["rb"]),
    ("Rust", &["rs"]),
    ("Sass", &["sass"]),
    ("Scala", &["scala", "sbt"]),
    ("SCSS", &["scss"]),
    ("Shell", &["sh", "bash", "zsh"]),
    ("Solidity", &["sol"]),
    ("SQL", &["sql"]),
    ("Svelte", &["svelte"]),
    ("SVG", &["svg"]),
    ("Swift", &["swift"]),
    ("Terraform", &["tf", "tfvars"]),
    ("TOML", &["toml"]),
    ("TSX", &["tsx"]),
    ("TypeScript", &["ts", "cts", "mts"]),
    ("Vue", &["vue"]),
    ("WebAssembly", &["wat", "wasm"]),
    ("WGSL", &["wgsl"]),
    ("XML", &["xml"]),
    ("YAML", &["yaml", "yml"]),
    ("Zig", &["zig"]),
];

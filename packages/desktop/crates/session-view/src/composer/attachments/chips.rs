//! Composer attachment chip strip, cards, progress ring, and file type labels.

use opencode_kit::model::Attachment;
use opencode_kit::prompt::PathAttachment;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Live, ScrollPos, SurfaceFit, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::super::ComposerHost;
use crate::focus::FocusExt;
use crate::images::{Fetched, Strip, identity, opens};
use crate::palette::Pal;
use crate::user_parts::{CARD_SUBTITLE, CARD_TITLE};

/// Image and loading footprint (OpenCode 26f2522e60, `packages/app/src/composer/editor/editor.tsx`).
const THUMB: (f32, f32) = (78.0, 52.0);

pub(in crate::composer) const STRIP_H: f32 = 8.0 + THUMB.1 + 4.0;

/// Inline media can still be waiting for its bytes after a restart.
pub enum InlineChip<'a> {
    Loaded(&'a Attachment),
    Saved(&'a str),
}

/// Actions that change the draft owning an embedded attachment strip.
pub enum ChipAction { Mention, Remove }

/// Apply an action to an attachment in a secondary editor. Arguments are
/// the window, editor scope, action, attachment key and input transaction.
pub type ChipEdit<S> = fn(&mut S, &str, ChipAction, &str, &mut Tx);

/// A secondary editor supplies its own files and selection.
pub struct EmbeddedChips<'a, S> {
    pub scope: &'a str,
    pub files: Vec<InlineChip<'a>>,
    pub paths: &'a [PathAttachment],
    pub uploading: Vec<(String, String, u32)>,
    pub active: Option<String>,
    pub fades: &'a ChipFades,
    pub edit: Option<ChipEdit<S>>,
}

/// Independent horizontal scroll indicators for one mounted composer.
#[derive(Clone)]
pub struct ChipFades(Live<f32>, Live<f32>);

impl Default for ChipFades {
    /// Both edges start unobscured until the strip measures its overflow.
    fn default() -> Self { Self(Live::new(0.0), Live::new(0.0)) }
}

/// Defer draft-specific callbacks to the window without specializing the layout.
trait ChipEvents {
    fn mention(&self, face: El, key: &str, pin: Option<std::sync::Arc<()>>) -> El;
    fn remove(&self, p: &Pal, name: &str, width: f32, key: &str) -> El;
}

impl<S: 'static> ChipEvents for (&str, Option<ChipEdit<S>>) {
    /// Bind `face` to the draft's attachment `key` and keep its thumbnail `pin` alive.
    fn mention(&self, face: El, key: &str, pin: Option<std::sync::Arc<()>>) -> El {
        let Some(edit) = self.1 else { return face };
        let scope = self.0.to_owned();
        let key = key.to_owned();
        face.preserve_focus_on_press(true).on_press(move |s: &mut S, tx: &mut Tx| {
            let _ = &pin;
            edit(s, &scope, ChipAction::Mention, &key, tx);
        })
    }
    /// Bind the remove control for attachment `key` with label `name`, card `width` and palette `p`.
    fn remove(&self, p: &Pal, name: &str, width: f32, key: &str) -> El {
        let Some(edit) = self.1 else { return el().inert() };
        let scope = self.0.to_owned();
        let key = key.to_owned();
        remove_with_tx(p, name, width, move |s: &mut S, tx| edit(s, &scope, ChipAction::Remove, &key, tx))
    }
}

/// Render `input` using the same attachment strip as host `s` in palette `p`.
pub fn chips_for<S: ComposerHost>(s: &S, p: &Pal, input: EmbeddedChips<'_, S>) -> Option<El> {
    let events = (input.scope, input.edit);
    chips_inner(s, p, Some(StripInput {
        scope: input.scope, files: input.files, paths: input.paths, uploading: input.uploading,
        active: input.active, fades: input.fades, events: &events,
    }))
}

/// The input borrows the draft and its event handler only during layout.
struct StripInput<'a> {
    scope: &'a str,
    files: Vec<InlineChip<'a>>,
    paths: &'a [PathAttachment],
    uploading: Vec<(String, String, u32)>,
    active: Option<String>,
    fades: &'a ChipFades,
    events: &'a dyn ChipEvents,
}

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
        fn secret_chips(&self, p: &Pal) -> Vec<El>;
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
        fn secret_chips(&self, p: &Pal) -> Vec<El> { <S as ComposerHost>::composer_secret_chips(self, p) }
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
pub fn chips<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    chips_inner(s, p, None)
}

#[inline(never)]
fn chips_inner(s: &dyn ops::ChipsOps, p: &Pal, input: Option<StripInput<'_>>) -> Option<El> {
    let (quotes, secrets, files, paths, uploading, active_att, fades, target) = match input {
        Some(input) => (
            Vec::new(), Vec::new(), input.files, input.paths, input.uploading, input.active,
            input.fades.clone(), Some((input.scope, input.events)),
        ),
        None => (
            s.quote_chips(p), s.secret_chips(p), s.attachments().iter().map(InlineChip::Loaded).collect(),
            s.path_attachments(), s.uploading(), s.active_attachment(), PRIMARY_FADES.with(Clone::clone), None,
        ),
    };
    if quotes.is_empty() && secrets.is_empty() && files.is_empty() && paths.is_empty() && uploading.is_empty() {
        fades.0.set(0.0);
        fades.1.set(0.0);
        return None;
    }
    let alt_held = s.alt_held();
    let att_epoch = s.attachment_epoch();
    let queue_card = |card: El, file: &str| match target.is_none().then(|| s.queue_card_key(file)).flatten() {
        Some(key) => card.matched(key),
        None => card,
    };
    let mention = |face: El, key: &str, pin| match target {
        Some((_, events)) if alt_held => events.mention(face, key, pin),
        Some(_) => face,
        None => s.with_alt_mention(face, alt_held, key, pin),
    };
    let remove = |name: &str, width: f32, key: &str, id: String, path: bool| match target {
        Some((_, events)) => events.remove(p, name, width, key),
        None if path => s.remove_btn(p, name, width, ops::RemoveKind::Path(id)),
        None => s.remove_btn(p, name, width, ops::RemoveKind::Attachment(id)),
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
    for (index, file) in files.into_iter().enumerate() {
        let (name, loaded) = match file {
            InlineChip::Loaded(f) => (f.name.as_str(), Some(f)),
            InlineChip::Saved(name) => (name, None),
        };
        let (id, att_key) = match (target, loaded) {
            (None, Some(f)) => (identity(f), opencode_kit::prompt::inline_attachment_key(f)),
            (Some((scope, _)), _) => (format!("{scope}:{index}"), format!("slot:{index}")),
            (None, None) => continue,
        };
        let active = active_att.as_deref() == Some(att_key.as_str());
        let store = s.media_store();
        let (w, body) = match (loaded, loaded.and_then(|f| store.image_sized(f, 160.0))) {
            (_, Some(img)) if !img.is_ready() => (THUMB.0, thumb_flight(att_epoch, &id)),
            (Some(f), Some(img)) if img.error().is_none() => {
                let mut thumb = el().key("attachment-thumb").label(f.name.clone()).size(THUMB.0, THUMB.1).radius(6.0).fill(p.layer2).pixels_fit(img.pixels(), SurfaceFit::Fill);
                if !active {
                    thumb = thumb.child(el().key("thumb-ring").absolute(0.0, 0.0).size(THUMB.0, THUMB.1).radius(6.0).box_shadow(Pal::ring_in(p.border)).inert().a11y_hidden());
                }
                let inner = if alt_held {
                    mention(thumb, &att_key, store.retain_pin(f))
                } else {
                    let held = el().key("held").size(THUMB.0, THUMB.1);
                    s.open_image(thumb, held, Strip::new(format!("composer:{id}"), std::sync::Arc::from([f.clone()]), 0), img)
                };
                (THUMB.0, thumb_flight(att_epoch, &id).child(inner))
            }
            (Some(f), None) if f.is_image() && store.fetched(f) == Some(Fetched::Loading) => (THUMB.0, thumb_flight(att_epoch, &id)),
            _ => {
                let face = card(p, name, type_label(name)).help(name.to_owned()).help_above();
                let face = if loaded.is_some_and(Attachment::is_image) { face } else { queue_card(face, &att_key) };
                (160.0, mention(face, &att_key, None))
            }
        };
        let chip = format!("chip-{id}");
        let button = remove(name, w, &att_key, id, false);
        r = r.child(attachment_chip(chip, active, active_att.is_some() && !active, chip_fade, focus_ring, body, button));
    }
    for f in paths {
        let att_key = opencode_kit::prompt::path_attachment_key(&f.path);
        let active = active_att.as_deref() == Some(att_key.as_str());
        let remove = remove(&f.name, 160.0, &att_key, f.path.clone(), true);
        // Official wraps composer file cards in `<Tooltip value={file.path} placement="top">` (`editor.tsx:848`).
        let body = mention(queue_card(path_card(p, f), &att_key).help(f.path.clone()).help_above(), &att_key, None);
        r = r.child(attachment_chip(format!("path-{}", f.path), active, active_att.is_some() && !active, chip_fade, focus_ring, body, remove));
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
    r = r.children(secrets);
    // One row that scrolls sideways with no bar (`editor.tsx:758-910`), and a 24 pt bg-base
    // fade on each side that shows while chips hide under it (`attachments.css`).
    let fade = |key: &str, side: &Live<f32>, angle: f32| {
        let (left, right) = if angle > 0.0 { (Some(0.0), None) } else { (None, Some(0.0)) };
        el().key(key.to_owned())
            .pin(left, Some(0.0), right, Some(0.0))
            .w(24.0)
            .linear_gradient(angle, [(0.0, p.bg_base), (1.0, p.bg_base.alpha(0.0))])
            .live_opacity(side)
            .inert()
    };
    let scroll = fades.clone();
    let strip = el()
        .key("attachments-scroll")
        .w_full()
        .scroll_x()
        .on_scroll_offset(move |at: ScrollPos| {
            scroll.0.set(if at.offset[0] > 0.1 { 1.0 } else { 0.0 });
            scroll.1.set(if at.max[0] > 0.0 && at.offset[0] < at.max[0] - 1.0 { 1.0 } else { 0.0 });
        })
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
    Some(
        el().key("attachments")
            .transition(arrival)
            .w_full()
            // The fades keep to the composer's rounded top corners.
            .clip_corners([10.0, 10.0, 0.0, 0.0])
            // Only the outer strip fades in. The individual chips mount whole.
            .child(strip.instant_entrances())
            .child(fade("attachments-fade-left", &fades.0, std::f32::consts::FRAC_PI_2).instant_entrances())
            .child(fade("attachments-fade-right", &fades.1, -std::f32::consts::FRAC_PI_2).instant_entrances()),
    )
}

thread_local! {
    static PRIMARY_FADES: ChipFades = ChipFades::default();
}

/// The round button on a chip's corner that shows on hover, for a chip `w` wide.
pub fn remove_button<S: 'static>(
    p: &Pal,
    name: &str,
    w: f32,
    on: impl Fn(&mut S) + 'static,
) -> El {
    remove_with_tx(p, name, w, move |s, _| on(s))
}

/// Give `on` the transaction for editing the owning field when removing a
/// chip of width `w` labelled `name`, styled with palette `p`.
fn remove_with_tx<S: 'static>(p: &Pal, name: &str, w: f32, on: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    let base = opencode_i18n::t!("ui.promptInput.removeAttachment");
    let trimmed = name.trim();
    let btn = el().key("remove").role("button");
    let btn = if trimmed.is_empty() {
        btn.label_static(base)
    } else {
        btn.label(format!("{base}: {trimmed}"))
    };
    btn.absolute(w - 12.0, -4.0)
        .size(16.0, 16.0)
        .radius(8.0)
        .center()
        .focus_default(p)
        .fill(p.icon_muted)
        .outline(1.0, 0.0, p.icon_contrast)
        .group_opacity(if crate::style::hover_none() { 1.0 } else { 0.0 }, 1.0)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.follow_edge();
            on(s, tx);
        })
        .child(icon(&ic::XMARK_SMALL, 12.0).color(p.icon_contrast))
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
    key: String,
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
        .opacity(if dimmed { 0.55 } else { 1.0 })
        .opacity_motion(chip_fade)
        .hover_group_focus();
    if active {
        chip = chip.box_shadow(focus_ring);
    }
    chip.child(body).child(remove)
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
    let name = text(title.to_owned()).font(CARD_TITLE).color(p.text).truncate_fade().w_full();
    card_slot().key("card").child(ink(name)).child(ink(subtitle))
}

fn card_icon_subtitle(p: &Pal, glyph: &'static rune::Icon, label: String) -> El {
    row().key("subtitle").w_full().min_h(16.0).gap(4.0).center_y()
        .child(icon(glyph, 12.0).color(p.muted))
        .child(text(label).font(CARD_SUBTITLE).color(p.muted).truncate_fade().shrink().min_w(0.0))
}

/// Card for a path-referenced attachment: directories (`application/x-directory`) render a
/// folder glyph beside the localized `Folder` subtitle; files use [`card`] with [`type_label`].
pub fn path_card(p: &Pal, r: &opencode_kit::prompt::PathAttachment) -> El {
    card_frame(p, p.hover, &r.name, path_subtitle(p, &r.name, r.mime == opencode_kit::prompt::DIRECTORY_MIME))
}

/// Card for an attached write-only environment secret (`editor.tsx:957-983`, `message-content.tsx:539-548`).
/// `base_surface` uses the composer's `surface="base"` fill; timeline cards use `p.hover`.
pub fn secret_card(p: &Pal, name: &str, scope: opencode_kit::model::EnvSecretScope, base_surface: bool) -> El {
    let label = match scope {
        opencode_kit::model::EnvSecretScope::Project => opencode_i18n::t!("ui.secret.card.project"),
        opencode_kit::model::EnvSecretScope::Global => opencode_i18n::t!("ui.secret.card.global"),
    };
    let fill = if base_surface && !p.dark { p.bg_base } else { p.hover };
    card_frame(p, fill, name, card_icon_subtitle(p, &ic::LOCK, label.to_owned()))
}

/// `AttachmentCard` (`attachment-card.css`): 160 wide, 8 in, its title over its subtitle 6
/// apart (the subtitle's line at least 16 tall), on the hover overlay with a 0.5 hairline in
/// `border-base`.
pub fn card(p: &Pal, title: &str, subtitle: String) -> El {
    card_frame(p, p.hover, title, file_subtitle(p, subtitle))
}

pub(crate) fn file_subtitle(p: &Pal, subtitle: String) -> El {
    row().key("subtitle").w_full().min_h(16.0).center_y().child(text(subtitle).font(CARD_SUBTITLE).color(p.muted).truncate_fade())
}

/// Reuse the composer's exact two lines while its surface morphs into a queue row.
pub fn file_caption(p: &Pal, name: &str, folder: bool) -> El {
    card_ink(p, name, path_subtitle(p, name, folder), None)
}

pub(crate) fn path_subtitle(p: &Pal, name: &str, folder: bool) -> El {
    if !folder { return file_subtitle(p, type_label(name)); }
    card_icon_subtitle(p, &ic::FOLDER, opencode_i18n::t!("deepLink.open.folder").to_owned())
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
        (0..=24).map(|i| {
            let t = std::f32::consts::TAU * (from + (to - from) * i as f32 / 24.0);
            [SIZE / 2.0 + r * t.sin(), SIZE / 2.0 - r * t.cos()]
        }).collect()
    };
    let ring = |from: f32, to: f32, color: rune::Color| rune::Shape::new().view_box(SIZE, SIZE).stroke_with(arc(from, to), false, STROKE, rune::LineCap::Butt, color);
    let done = (percent.min(100) as f32) / 100.0;
    // Settled software renderers paint the exact arc directly without rotated layers (`NeedsGpu::TurnedLayer`).
    if crate::style::settled_software() {
        let mut out = el().key("progress-circle").size(SIZE, SIZE).shape(ring(0.0, 1.0, p.q.layer4));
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
        .shape(ring(0.0, 1.0, p.q.layer4))
        .child(half("progress-right", SIZE / 2.0, 0.5, (done * 2.0).min(1.0)))
        .child(half("progress-left", 0.0, 0.0, (done * 2.0 - 1.0).max(0.0)))
}

/// A file sent as context without a mention (`editor.tsx:802-830`): the card on the base
/// surface (the hover overlay in dark, `attachment-card.css`), its subtitle the file's 12 pt
/// icon, then its type and lines (`TypeScript:12-20`).
pub fn context_card(p: &Pal, title: &str, icon: El, label: String) -> El {
    let sub = row().h(16.0).gap(4.0).center_y().child(icon).child(text(label).font(CARD_SUBTITLE).color(p.muted).truncate_fade().shrink().min_w(0.0));
    card_frame(p, if p.dark { p.hover } else { p.bg_base }, title, sub)
}

/// Desktop's `typeLabel` (`message-file.ts`): a source file's language by its extension, any
/// other extension in capitals, and File without one (a dotfile has none).
pub fn type_label(name: &str) -> String {
    let base = opencode_kit::path::basename(name);
    let ext = match base.rfind('.') {
        Some(i) if i > 0 => base[i + 1..].to_ascii_lowercase(),
        _ => return opencode_i18n::t!("ui.common.file").into(),
    };
    if ext == "pdf" {
        return "PDF".into();
    }
    LANGUAGES.iter().find(|(_, exts)| exts.contains(&ext.as_str())).map_or_else(|| ext.to_uppercase(), |(lang, _)| (*lang).to_owned())
}

static LANGUAGES: &[(&str, &[&str])] = &[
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

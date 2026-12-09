//! Tool-call image gallery aware of the timeline media experiment (`opencode#68464`):
//! hides images already claimed by a reply (`dedupe == Reply`) and applies `Strip` tile sizing
//! (`Large` = 200 pt fill, `Named` = 280 pt fit) while keeping Rune's default bento grid untouched
//! whenever `transcript_media` is off or `Strip::Small`.

use std::sync::Arc;

use opencode_kit::model::Attachment;
use rune::{El, SurfaceFit, TextStyle, col, el, row, text};

use crate::TimelineHost;
use crate::images::{Fetched, OUTLINE_PHOTO, Strip as LightboxStrip, bento, gallery, opens, shows};
use crate::media::knobs::Strip;
use crate::media::turn::{ToolImageSize, shown_tool_images, tool_image_size};
use crate::palette::Pal;

const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const THUMB_MAX_PT: f32 = 480.0;

#[allow(clippy::too_many_arguments)]
pub(crate) fn gallery_for_tool<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    files: &[Attachment],
    named: &[String],
    promoted: &[String],
    strip_mode: Strip,
) -> Option<El> {
    if !s.transcript_media() {
        return gallery(s, p, key, files, false, 0.0, None);
    }
    let kept: Vec<Attachment> = shown_tool_images(files, named).into_iter().cloned().collect();
    if kept.is_empty() {
        return None;
    }
    if strip_mode == Strip::Small {
        return gallery(s, p, key, &kept, false, 0.0, None);
    }
    let images: Vec<&Attachment> = kept.iter().filter(|f| shows(std::slice::from_ref(f))).collect();
    if images.is_empty() {
        return None;
    }
    let strip: Arc<[Attachment]> = images.iter().map(|&f| f.clone()).collect();
    let store = s.media_store();
    let mut items = row().key(key.to_owned()).w_full().gap(8.0).flex_wrap().items_end();
    let mut chips = Vec::new();
    for (i, f) in images.into_iter().enumerate() {
        let k = format!("img-{i}");
        let tile_size = tool_image_size(&f.name, strip_mode, promoted);
        let (target_h, fit) = match tile_size {
            ToolImageSize::Large => (200.0_f32, SurfaceFit::Fill),
            ToolImageSize::Named => (280.0_f32, SurfaceFit::Fit),
            ToolImageSize::Small => (88.0_f32, SurfaceFit::Fill),
        };
        let (nat_w, nat_h) = store.thumbnail_size(f);
        let aspect = (nat_w / nat_h.max(1.0)).clamp(0.5, 2.5);
        let max_w = crate::genui::width(s).max(target_h);
        let w = (target_h * aspect).clamp(target_h * 0.6, max_w).round();
        let h = target_h;
        let max_pt = w.max(h).max(THUMB_MAX_PT);
        let ring = el()
            .key("border")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(bento::RADIUS)
            .box_shadow(Pal::ring_in(p.border))
            .inert()
            .a11y_hidden();
        let base = el().key(k.clone()).label(f.name.clone()).size(w, h).radius(bento::RADIUS).fill(p.layer2);
        match store.image_sized(f, max_pt) {
            Some(img) if img.error().is_none() => {
                let thumb = base.pixels_fit(img.pixels(), fit).child(ring);
                let held = el().key(format!("{k}-held")).size(w, h);
                items = items.child(
                    opens(s, thumb, held, LightboxStrip::new(key, strip.clone(), i), img, None)
                        .cursor(rune::Cursor::ZoomIn),
                );
            }
            None if store.fetched(f) == Some(Fetched::Loading) => {
                items = items.child(base.child(ring));
            }
            _ if f.is_image() && f.unavailable().is_none() => {
                let err_label = opencode_i18n::t!("ui.fileMedia.state.error", kind = opencode_i18n::t!("ui.fileMedia.kind.image"));
                let failed = base.center().child(rune::icon(&OUTLINE_PHOTO, 20.0).color(p.icon_faint)).child(ring);
                if f.media.is_some() {
                    let retry = f.clone();
                    items = items.child(
                        failed
                            .role("button")
                            .label(err_label)
                            .cursor(rune::Cursor::Pointer)
                            .on_press(move |s: &mut S, tx: &mut rune::Tx| {
                                tx.instant();
                                s.media_store().retry(&retry);
                            }),
                    );
                } else {
                    items = items.child(failed.role("img").label(err_label));
                }
            }
            _ => {
                let label = f.unavailable().map_or_else(|| f.name.clone(), str::to_owned);
                chips.push(row().key(k).h(32.0).px(10.0).center_y().radius(8.0).fill(p.layer2).child(text(label).font(SMALL).color(p.muted)));
            }
        }
    }
    let mut out = col().w_full().pb(8.0).gap(8.0).child(items);
    if !chips.is_empty() {
        out = out.child(row().key(format!("{key}-chips")).w_full().gap(8.0).flex_wrap().children(chips));
    }
    Some(out)
}
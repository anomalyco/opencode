//! Tool-call image gallery aware of the timeline media experiment (`opencode#68464`):
//! hides images already claimed by a reply (`dedupe == Reply`) and applies `Strip` tile sizing
//! (`Small` = 88 pt fill, `Large` = 200 pt fill, `Named` = 280 pt fit / 88 pt fill) while keeping
//! Rune's default bento grid untouched whenever `transcript_media` is off.

use std::sync::Arc;

use opencode_kit::model::Attachment;
use rune::{El, SurfaceFit, col, el, row};

use crate::TimelineHost;
use crate::images::{
    Strip as LightboxStrip, TileState, bento, classify_tile, failed_tile_icon, failed_tile_label,
    gallery, opens, shows, tile_ring, unavailable_chip,
};
use crate::media::knobs::Strip;
use crate::media::turn::{ToolImageSize, shown_tool_images, tool_image_size};
use crate::palette::Pal;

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
    let images: Vec<&Attachment> = shown_tool_images(files, named)
        .into_iter()
        .filter(|&f| shows(std::slice::from_ref(f)))
        .collect();
    if images.is_empty() {
        return None;
    }
    let strip: Arc<[Attachment]> = images.iter().map(|&f| f.clone()).collect();
    let store = s.media_store();
    let mut items = row().key(key.to_owned()).w_full().gap(8.0).flex_wrap().items_end();
    let mut has_tiles = false;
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
        let max_pt = match tile_size {
            ToolImageSize::Small => w.max(h).max(240.0),
            ToolImageSize::Large | ToolImageSize::Named => w.max(h).max(THUMB_MAX_PT),
        };
        let ring = tile_ring("border", p.border);
        let base = el().key(k.clone()).label(f.name.clone()).size(w, h).radius(bento::RADIUS).fill(p.layer2);
        match classify_tile(store, f, max_pt) {
            TileState::Ready(img) => {
                has_tiles = true;
                let thumb = base.pixels_fit(img.pixels(), fit).child(ring);
                let held = el().key(format!("{k}-held")).size(w, h);
                items = items.child(
                    opens(s, thumb, held, LightboxStrip::new(key, strip.clone(), i), img, None)
                        .cursor(rune::Cursor::ZoomIn),
                );
            }
            TileState::Loading => {
                has_tiles = true;
                items = items.child(base.child(ring));
            }
            TileState::Failed => {
                has_tiles = true;
                let err_label = failed_tile_label();
                let failed = base.center().child(failed_tile_icon(p)).child(ring);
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
            TileState::Unavailable => chips.push(unavailable_chip(p, k, f)),
        }
    }
    let mut out = col().w_full().pb(8.0).gap(8.0);
    if has_tiles {
        out = out.child(items);
    }
    if !chips.is_empty() {
        out = out.child(row().key(format!("{key}-chips")).w_full().gap(8.0).flex_wrap().children(chips));
    }
    Some(out)
}
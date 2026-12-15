//! Tool-call image gallery aware of the timeline media experiment (`opencode#68464`):
//! hides images already claimed by a reply (`dedupe == Reply`) and renders 88 pt `Fill` tiles
//! while keeping Rune's default bento grid untouched whenever `transcript_media` is off.

use std::sync::Arc;

use opencode_kit::model::Attachment;
use rune::{El, SurfaceFit, col, el, row};

use crate::TimelineHost;
use crate::images::{
    Strip as LightboxStrip, TileState, bento, classify_tile, failed_tile_icon, failed_tile_label,
    gallery, opens, shows, tile_ring, unavailable_chip,
};
use crate::media::turn::shown_tool_images;
use crate::palette::Pal;

const TILE_H: f32 = 88.0;

pub(crate) fn gallery_for_tool<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    files: &[Attachment],
    named: &[String],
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
        let (nat_w, nat_h) = store.thumbnail_size(f);
        let aspect = (nat_w / nat_h.max(1.0)).clamp(0.5, 2.5);
        let max_w = crate::genui::width(s).max(TILE_H);
        let w = (TILE_H * aspect).clamp(TILE_H * 0.6, max_w).round();
        let h = TILE_H;
        let max_pt = w.max(h).max(240.0);
        let ring = tile_ring("border", p.border);
        let base = el().key(k.clone()).label(f.name.clone()).size(w, h).radius(bento::RADIUS).fill(p.layer2);
        match classify_tile(store, f, max_pt) {
            TileState::Ready(img) => {
                has_tiles = true;
                let thumb = base.pixels_fit(img.pixels(), SurfaceFit::Fill).child(ring);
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

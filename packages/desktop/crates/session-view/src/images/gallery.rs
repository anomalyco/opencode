//! Bento attachment gallery rendering and parallel pre-dispatch for synchronous fixture images.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
use std::sync::Arc;

use opencode_kit::model::Attachment;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::model::{Message, Part, Transcript};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Image, SurfaceFit, col, el, row};

use crate::TimelineHost;
use crate::palette::Pal;

#[cfg(not(target_arch = "wasm32"))]
use super::budget::Pin;
#[cfg(not(target_arch = "wasm32"))]
use super::cache::{
    PIXEL_BUDGET, PREPARE_MAX_IMAGES, RefSlot, TileKey, cap_map, decode_thumb, dimensions,
    display_scale, scaled_weight, target_px,
};
use super::cache::{SINGLE_THUMB_MAX_PT, THUMB_MAX_PT};
#[cfg(not(target_arch = "wasm32"))]
use super::{Fetched, LATEST, decodable};
use super::{
    MediaStore, Strip, TileState, bento, classify_tile, failed_tile_icon, failed_tile_label,
    opens, retry_tile_button, shows, tile_ring, unavailable_chip,
};

pub(super) trait GalleryOps: 'static {
    fn media_store(&self) -> &MediaStore;
    fn width(&self) -> f32;
    #[cfg(not(target_arch = "wasm32"))]
    fn visit_displayed_transcript(&self, f: &mut dyn FnMut(&Transcript));
    fn open(&self, thumb: El, held: El, strip: Strip, img: Image, message: Option<&str>) -> El;
    fn retry(&self, tile: El, retry: Attachment) -> El;
}

const _: Option<&dyn GalleryOps> = None;

impl<S: TimelineHost> GalleryOps for S {
    fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
    fn width(&self) -> f32 { crate::genui::width(self) }
    #[cfg(not(target_arch = "wasm32"))]
    fn visit_displayed_transcript(&self, f: &mut dyn FnMut(&Transcript)) {
        if let Some(id) = <S as TimelineHost>::displayed_session_id(self) {
            <S as TimelineHost>::with_transcript(self, id, f);
        }
    }
    fn open(&self, thumb: El, held: El, strip: Strip, img: Image, message: Option<&str>) -> El {
        opens(self, thumb, held, strip, img, message)
    }
    fn retry(&self, tile: El, retry: Attachment) -> El {
        tile.on_press(move |s: &mut S, tx: &mut rune::Tx| {
            tx.instant();
            s.media_store().retry(&retry);
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct CurrentGallery<'a> {
    shown: &'a [(usize, &'a Attachment)],
    tiles: &'a [bento::Tile],
    sizes: &'a [(f32, f32)],
    cap: f32,
    col_w: f32,
}

#[cfg(not(target_arch = "wasm32"))]
struct FixtureTarget {
    hash: String,
    mime: String,
    max_pt: f32,
    in_current: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct FixtureDispatch {
    hash: String,
    mime: String,
    bytes: Arc<[u8]>,
    size: Option<[u32; 2]>,
    live: Arc<()>,
    max_pt: f32,
}

#[cfg(not(target_arch = "wasm32"))]
impl MediaStore {
    /// A newly landed ref has no slot yet. Read its header before choosing the
    /// decode bucket, so the first frame uses the real aspect rather than the placeholder.
    fn gallery_size(&self, f: &Attachment) -> (f32, f32) {
        let Some(hash) = &f.media else { return self.thumbnail_size(f) };
        if self.slot.ref_sizes.borrow().contains_key(hash) || self.slot.refs.borrow().contains_key(hash) {
            return self.thumbnail_size(f);
        }
        if let Some(Fetched::Ready(bytes)) = self.fetched(f)
            && let Some(size) = dimensions(&bytes)
        {
            let mut sizes = self.slot.ref_sizes.borrow_mut();
            cap_map(&mut sizes);
            sizes.insert(hash.clone(), size);
        }
        self.thumbnail_size(f)
    }
}

/// Cover the actual crop, not just the long side of the slot. Round up to
/// 32-point steps so dragging a divider doesn't request a decode per pixel.
#[cfg(not(target_arch = "wasm32"))]
fn tile_target([_, _, w, h]: bento::Tile, (sw, sh): (f32, f32), cap: f32) -> f32 {
    let hi = if cap.is_finite() { cap.max(0.0) } else { 32.0 };
    let lo = 32.0_f32.min(hi);
    if !sw.is_finite() || !sh.is_finite() || sw <= 0.0 || sh <= 0.0 { return lo; }
    let side = sw.max(sh) * (w / sw).max(h / sh);
    if !side.is_finite() { return lo; }
    ((side / 32.0).ceil() * 32.0).clamp(lo, hi)
}

#[cfg(not(target_arch = "wasm32"))]
fn record_target(
    targets: &mut Vec<FixtureTarget>,
    fixtures: &HashSet<String>,
    f: &Attachment,
    pt: f32,
    in_current: bool,
) {
    let Some(hash) = f.media.as_deref() else { return };
    if !decodable(&f.mime) || !fixtures.contains(hash) { return; }
    if let Some(entry) = targets.iter_mut().find(|e| e.hash == hash) {
        entry.max_pt = entry.max_pt.max(pt);
        entry.in_current |= in_current;
        return;
    }
    targets.push(FixtureTarget { hash: hash.to_owned(), mime: f.mime.clone(), max_pt: pt, in_current });
}

#[cfg(not(target_arch = "wasm32"))]
fn record_slice_targets(
    store: &MediaStore,
    fixtures: &HashSet<String>,
    files: &[Attachment],
    col_w: f32,
    targets: &mut Vec<FixtureTarget>,
) {
    let has_fixture = files.iter().any(|f| {
        f.unavailable().is_none()
            && shows(std::slice::from_ref(f))
            && f.media.as_deref().is_some_and(|h| fixtures.contains(h))
    });
    if !has_fixture { return; }
    let mut total = 0usize;
    let mut shown = Vec::new();
    for f in files {
        if !shows(std::slice::from_ref(f)) { continue; }
        total += 1;
        if f.unavailable().is_none() { shown.push(f); }
    }
    let cap = if total == 1 { SINGLE_THUMB_MAX_PT } else { THUMB_MAX_PT };
    let sizes: Vec<(f32, f32)> = shown.iter().map(|f| store.gallery_size(f)).collect();
    let bento_w = if sizes.len() > 1 { col_w } else { 0.0 };
    let (_, tiles) = bento::tiles(&sizes, bento_w);
    for (f, (tile, size)) in shown.iter().zip(tiles.iter().zip(&sizes)) {
        record_target(targets, fixtures, f, tile_target(*tile, *size, cap), false);
    }
}

/// Starts decoding every unique pending synchronous fixture image at its maximum tile target across
/// `current` and the displayed transcript's newest `LATEST` window before the first tile calls
/// `Image::wait()`. Keeps `ImageCache`'s worker pool busy in parallel and avoids decoding a shared
/// fixture twice when a smaller gallery renders before a larger one.
#[cfg(not(target_arch = "wasm32"))]
fn prewarm_sync_fixtures(s: &dyn GalleryOps, store: &MediaStore, current: &CurrentGallery<'_>) {
    let mut targets = Vec::new();
    {
        let fixtures = store.sync_fixtures.borrow();
        for ((_, f), (tile, size)) in current.shown.iter().zip(current.tiles.iter().zip(current.sizes)) {
            record_target(&mut targets, &fixtures, f, tile_target(*tile, *size, current.cap), true);
        }
        s.visit_displayed_transcript(&mut |t| {
            let window = &t.messages[t.messages.len().saturating_sub(LATEST)..];
            for m in window.iter().rev() {
                let parts: &[Part] = match m {
                    Message::Assistant(a) => &a.parts,
                    Message::Note { step, .. } => &step.parts,
                    _ => continue,
                };
                for part in parts.iter().rev() {
                    if let Part::Tool(tool) = part {
                        record_slice_targets(store, &fixtures, &super::shown_tool_files(&tool.name, &tool.payload, tool.files()), current.col_w, &mut targets);
                    }
                }
            }
        });
    }
    if targets.is_empty() { return; }
    let scale = display_scale();
    let display = store.display_retention();
    let (mut to_dispatch, mut weight) = (Vec::new(), 0usize);
    {
        let refs = store.slot.refs.borrow();
        for target in targets {
            let wanted_px = target_px(target.max_pt, scale);
            let Some(slot) = refs.get(&target.hash) else { continue };
            let (bytes, size, live) = match slot {
                RefSlot::Decoded { thumb, .. } if thumb.covers(wanted_px, display) => continue,
                RefSlot::Decoded { bytes, size, live, .. } | RefSlot::Held { bytes, size, live, .. } => {
                    (bytes.clone(), *size, live.clone())
                }
            };
            let est = scaled_weight(size, wanted_px);
            if !target.in_current && (to_dispatch.len() >= PREPARE_MAX_IMAGES || weight.saturating_add(est) > PIXEL_BUDGET) {
                continue;
            }
            weight = weight.saturating_add(est);
            to_dispatch.push(FixtureDispatch { hash: target.hash, mime: target.mime, bytes, size, live, max_pt: target.max_pt });
        }
    }
    if to_dispatch.is_empty() { return; }
    let cache = store.image_cache();
    let now = store.slot.clock.next_tick();
    let cur_frame = store.slot.clock.touch_frame();
    // Enqueue newest/extra tiles first so `ImageCache`'s LIFO queue serves current-gallery tiles first on <=2 cores.
    for item in to_dispatch.into_iter().rev() {
        let (mut img, mut thumb) = decode_thumb(&cache, &item.bytes, &item.mime, item.size, item.max_pt, scale, display);
        let mut refs = store.slot.refs.borrow_mut();
        if let Some(RefSlot::Decoded { image, thumb: old, .. }) = refs.get(&item.hash) {
            store.upgrades.request(|| TileKey::Ref(item.hash.clone()), &mut img, &mut thumb, image, old);
        }
        let prev = refs.insert(
            item.hash.clone(),
            RefSlot::Decoded { image: img, bytes: item.bytes, size: item.size, thumb, last_used: now, last_frame: cur_frame, live: item.live },
        );
        drop(refs);
        drop(prev);
        store.media.state.lock().unwrap_or_else(|e| e.into_inner()).insert(item.hash, Fetched::Decoded);
    }
    store.evict_pixels(PIXEL_BUDGET, Pin::None);
}

/// Dispatches pending synchronous fixture decodes for the displayed transcript before the frame's
/// shell and timeline views build, so `ImageCache` workers run concurrently instead of starting
/// right before `Image::wait()`. Returns in O(1) without touching layout or transcript state when
/// no synchronous fixtures are staged.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn prewarm_frame_fixtures<S: TimelineHost>(s: &S) {
    let store = <S as TimelineHost>::media_store(s);
    if store.sync_fixtures.borrow().is_empty() {
        return;
    }
    prewarm_sync_fixtures(
        s,
        store,
        &CurrentGallery { shown: &[], tiles: &[], sizes: &[], cap: 0.0, col_w: crate::genui::width(s) },
    );
}

#[inline(never)]
pub(super) fn gallery_inner(s: &dyn GalleryOps, p: &Pal, key: &str, files: &[Attachment], end: bool, inset: f32, message: Option<&str>) -> Option<El> {
    let images: Vec<&Attachment> = files.iter().filter(|f| shows(std::slice::from_ref(f))).collect();
    if images.is_empty() {
        return None;
    }
    let store = s.media_store();
    // Pictures (ready, loading, or failed) intentionally render in the bento block (differs on
    // purpose from official's 88 px strip); server-unavailable placeholders show as named chips
    // (`tool-result-images.tsx:78-94`, `message-part.css:821`).
    let mut shown = Vec::new();
    let mut chips = Vec::new();
    let cap = if images.len() == 1 { SINGLE_THUMB_MAX_PT } else { THUMB_MAX_PT };
    for (i, &f) in images.iter().enumerate() {
        if f.unavailable().is_some() {
            chips.push(unavailable_chip(p, format!("img-{i}"), f));
        } else {
            shown.push((i, f));
        }
    }
    // The web path still decodes before layout at its original fixed target.
    #[cfg(target_arch = "wasm32")]
    let states: Vec<_> = shown.iter().map(|(_, f)| classify_tile(store, f, cap)).collect();
    #[cfg(target_arch = "wasm32")]
    let sizes: Vec<_> = shown.iter().zip(&states)
        .map(|((_, f), st)| if matches!(st, TileState::Ready(_)) { store.thumbnail_size(f) } else { (160.0, 120.0) })
        .collect();
    #[cfg(not(target_arch = "wasm32"))]
    let sizes: Vec<_> = shown.iter().map(|(_, f)| store.gallery_size(f)).collect();
    let bento_w = if sizes.len() > 1 { s.width() - inset } else { 0.0 };
    let ((bw, bh), tiles) = bento::tiles(&sizes, bento_w);
    #[cfg(not(target_arch = "wasm32"))]
    let has_sync_fixture = !shown.is_empty() && {
        let fixtures = store.sync_fixtures.borrow();
        !fixtures.is_empty() && shown.iter().any(|(_, f)| f.media.as_deref().is_some_and(|h| fixtures.contains(h)))
    };
    #[cfg(not(target_arch = "wasm32"))]
    if has_sync_fixture {
        let col_w = if sizes.len() > 1 && inset == 0.0 { bento_w } else { s.width() };
        prewarm_sync_fixtures(s, store, &CurrentGallery { shown: &shown, tiles: &tiles, sizes: &sizes, cap, col_w });
    }
    #[cfg(not(target_arch = "wasm32"))]
    let states = tiles.iter().zip(&sizes).zip(&shown).map(|((tile, size), (_, f))| {
        classify_tile(store, f, tile_target(*tile, *size, cap))
    });
    let mut block = el().key(key).size(bw, bh);
    // Inset shadows paint beneath `pixels_fit`, so mirror official's `&::after` hairline overlay
    // (`packages/session-ui/src/components/message-part.css:801-815`): 0.5 pt `border-base` at rest,
    // fading to `border-strong` on hover (`transition: box-shadow 0.15s ease`).
    let bordered = |e: El, interactive: bool| {
        if interactive {
            e.hover_group()
                .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
                .child(tile_ring("border", p.border).group_opacity(1.0, 0.0))
                .child(tile_ring("hover-border", p.q.border_strong).group_opacity(0.0, 1.0))
        } else {
            e.child(tile_ring("border", p.border))
        }
    };
    let mut strip: Option<Arc<[Attachment]>> = None;
    for ((&(i, f), st), &[x, y, w, h]) in shown.iter().zip(states).zip(&tiles) {
        let suffix = match st { TileState::Ready(_) => "", TileState::Loading => "-loading", _ => "-failed" };
        let k = format!("img-{i}{suffix}");
        let tile = el().key(k.clone()).label(f.name.clone()).size(w, h).radius(bento::RADIUS).fill(p.layer2);
        block = block.child(match st {
            TileState::Ready(img) => {
                let held = with_prefixed_key(&k, "-held", |hk| el().key(hk)).size(w, h).absolute(x, y);
                // The tile crops to its slot rather than letterboxing inside it.
                let thumb = bordered(tile.pixels_fit(img.pixels(), SurfaceFit::Fill).absolute(x, y), true);
                let strip_files = Arc::clone(strip.get_or_insert_with(|| images.iter().map(|&a| a.clone()).collect()));
                // `opens` sets `Cursor::ZoomIn` (`message-part.css:772,799`).
                s.open(thumb, held, Strip::new(key, strip_files, i), img, message)
            }
            TileState::Loading => bordered(tile.absolute(x, y), false),
            TileState::Failed | TileState::Unavailable => {
                let err_label = failed_tile_label();
                let failed = tile.center().absolute(x, y).child(failed_tile_icon(p));
                if f.media.is_some() {
                    s.retry(retry_tile_button(bordered(failed, true), err_label), f.clone())
                } else {
                    bordered(failed, false).role("img").label(err_label)
                }
            }
        });
    }
    let mut out = col().w_full().pb(8.0).gap(8.0);
    if bh > 0.0 { out = out.child(if end { row().w_full().justify_end().child(block) } else { block }); }
    if !chips.is_empty() {
        let r = with_prefixed_key(key, "-chips", |k| row().key(k)).w_full().gap(8.0).flex_wrap().children(chips);
        out = out.child(if end { r.justify_end() } else { r });
    }
    Some(out)
}

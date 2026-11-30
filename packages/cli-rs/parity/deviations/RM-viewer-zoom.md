# RM: the media viewer does not zoom, pan, or show the Kitty transport

TypeScript (`packages/tui/src/component/media/viewer.tsx`, `zoom.ts`): the viewer zooms a picture or video with `+`,
`-`, `=` and the wheel, cycles fit, fill and actual size with `f`, resets with `r`, and pans a zoomed one with the
arrows and a drag, by giving `<image>` and `<video>` a `crop` of the source in whole pixels. The keys panel lists
those keys, the details show the zoom, and they name the Kitty transport (`kitty · file`, `probing` or `raw`). While
rich media is on, Kitty frames pass through temporary files (`renderer.kittyImageTransport = "file"`).

Rust (`crates/tui/src/media/viewer.rs`): the viewer always fits the whole picture. The zoom keys, the wheel and the
drag do nothing, the keys panel leaves their rows out, the details always say `Zoom  fit`, and the protocol row names
only the protocol. Kitty frames go inline, as OpenTUI sends them by default.

Reason: the pinned `opentui` crate (0.9.9) lacks what this needs, and the brief rules out patching it. It needs, in
`anomalyco/opentui`'s Rust crate:

- `ImageView::crop(Option<Crop>)` and `VideoView::crop(Option<Crop>)`, with `Crop { left, top, width, height }` in
  source pixels, wrapping `ot_scene_set_crop`, which `opentui-sys` 0.9.9 already declares; Core's `checkCrop` rules
  (a positive size inside the source) as the error.
- `App::set_kitty_image_transport(KittyImageTransport::{Inline, File})` and a status with the file transport's state
  (`ready`, `probing`, `failed`), as Core's `renderer.kittyImageTransport` and `kittyImageTransportStatus`.
- A zoom port then follows `zoom.ts` as it is now: `zoomAt` lands on the fit when steps multiply back to within 1e-9
  of 1, and keeps the pixel under the pointer as far from the stage's center as the pointer.
- The terminal's pixel size, as Core's `renderer.resolution`, for actual size and the pixels a cell holds;
  `Session::cell_aspect` alone cannot tell a known 2:1 cell from an unknown one, so the client takes an aspect of exactly
  2 as unknown when it picks Sixel.

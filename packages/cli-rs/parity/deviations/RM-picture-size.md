# RM: pictures are decoded at the size they are drawn at

TypeScript (`packages/tui/src/component/media/tile.tsx`, `viewer.tsx`, `context/media.tsx`): a media tile and a filmstrip
card decode the whole picture on the UI thread, and the viewer's filmstrip is built again, card by card, for each item
and resize. Kitty frames pass through temporary files only while rich media is on.

Rust (`crates/tui/src/media/tile.rs`, `viewer.rs`, `files.rs`, `mod.rs`): a tile or card decodes its picture off the UI
thread and keeps it scaled to twice the pixels it is drawn at, without the encoded bytes; a tile that grows reads it
again. The viewer's stage still decodes the whole picture, off the UI thread, for zoom. A rebuilt filmstrip keeps the
cards it still shows. Kitty frames also pass through files while the transcript shows pictures without rich media
(`session.image_preview`).

Reason: a picture of 8 megapixels is 32 MB of pixels for a tile of a few hundred; sixteen of them held 740 MB. The file
transport sends the pictures of the older previews as rich media's are, instead of as inline base64.
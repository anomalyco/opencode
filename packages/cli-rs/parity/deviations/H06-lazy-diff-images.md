# H06: an image card reads its preview as it comes near the view

TypeScript: the diff viewer mounts every file's card in its scrollbox (`diff-viewer.tsx`), and each image card's
`DiffViewerImage` starts its working-tree read as it mounts. Opening a diff reads every changed image at once.

Rust: the viewer's `layout` call names the cards' `file` anchors, and only the image cards within a screen above or
below the view read their bytes (`Diffs::near`, `crates/tui/src/plugins/diffs/mod.rs`). A card scrolled to later shows
"Loading image…" until its read returns. Cards on screen when the diff opens or reloads read at once, as in TS.

Reason: each read holds its body, its base64 reply and its decoded bytes, and decodes the image in full for its size.
With 20 changed screenshots, reading them all at open is hundreds of MB, most of it for cards never scrolled to.

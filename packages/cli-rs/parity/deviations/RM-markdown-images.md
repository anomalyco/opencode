# RM: a reply's Markdown images show under it

TypeScript: a finished reply shows the existing videos its text names (`mentionedVideos`,
`packages/tui/src/component/media/model.ts`). A local Markdown image, `![Preview](./screenshot.png)`, shows no
picture.

Rust: with `rich_media`, the reply also shows the existing local images of its Markdown under the text part that names
them, and the media viewer lists them (`markdown_images` in `crates/tui/src/media/model.rs`). Paths are read like those
of videos. Images in fenced or inline code, remote and `data:` URLs, and missing files show nothing.

Reason: agents show screenshots this way. The rules are those of the open TypeScript change #72992; once it lands, this
file goes and `reply_media_matches_typescript` covers images too.

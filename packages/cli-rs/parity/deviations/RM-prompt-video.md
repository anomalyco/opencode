# RM: when a prompt's video is read

TypeScript (`packages/tui/src/component/prompt/local-attachment.ts`, `prompt/index.tsx`): under rich media a pasted
`.mp4`, `.mov` or `.m4v` path attaches as `[Video N]` with its `file://` URL and path, so pasting does not stall
typing while it is encoded. Sending reads it, and any video history or the stash kept as a path, again into a `data:`
URI. A local server's `file://` video without a path, as an undo restores it, gets its path at once, and putting a
stash entry back restarts its kept videos' grace period. The palette's `prompt.images.view` reads "View media
attachments".

Rust (`crates/ui/src/prompt_input/attach.rs`, `crates/tui/src/prompt/media.rs`): the paste already resolves files on
a worker, so it reads the video there, within the same 20 MiB a paste may attach, and attaches it as a `data:` URI
with its path; the
label is the same `[Video N]`, history and the stash write the same entries, and the request is the same unless the file
changes between paste and send. A prompt put back from history or the stash reads its kept videos again on a worker
then; a file it could not read is left out when the prompt is sent, with TypeScript's warning. A `file://` video
without a path is not given one, a restored stash entry does not touch its kept videos, and the palette entry keeps
"View image attachments".

Reason: reading at send would block the UI thread or reorder the submit, which sends synchronously after the store
admits the prompt. Reading at paste and at restore is off the UI thread and sends the same bytes in the common case.

# V01: "Loading session history…" during a scroll backfill

TypeScript: the row under the transcript shows `Loading session history…` only while `session.first` loads every
older page (`routes/session/index.tsx:1574-1576`). A scroll near the top loads the next older page with no hint.

Rust: the same row shows `Loading session history…` while the reader waits at the top for an older page, including
the page a scroll near the top asks for (`crates/tui/src/routes/session/messages/list.rs`, `load_older`). A page
read ahead of the reader (MS2) shows no hint until the reader reaches the loaded top.

Reason: on a slow server the reader otherwise sees the top of the transcript with no sign that more is coming.
The text, color (`text.feedback.info`), and place are TypeScript's. When E.8 adds `session.first`, it shows the
same hint for its load.

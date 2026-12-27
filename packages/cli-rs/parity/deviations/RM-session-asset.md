# RM: media gallery backed by `session_asset` index

TypeScript (`packages/tui/src/component/media/model.ts`): discovers the session gallery only by reading message pages
and scanning attachments, tool outputs, and reply video mentions on the client.

Rust (`crates/store/src/assets.rs`, `crates/tui/src/media/`): lazily queries
`GET /api/experimental/session/:sessionID/asset` when opening the media viewer gallery (and keeps it live via
`session.asset.*`, revert, move, and reconnect events). When the server returns `503` (the `session_asset` flag is off)
or an unrouted `404` (older or mock servers), it falls back to the TypeScript-equivalent transcript page walker.

Reason: avoids paging full transcripts and issuing per-mention file checks on long sessions, and reuses the server's
indexed coverage (multi-image generation, generated videos, written files, and reply images).

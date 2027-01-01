# F03: `/btw` still uses the pre-#69799 one-shot description

TypeScript (`packages/tui/src/feature-plugins/prompt/btw.tsx:291`): #69799 (`7fafc0befcd`) turned `/btw` into side
threads and changed its description to `"Ask about the session in a side thread, without adding to the conversation"`,
which no longer fuzzy-matches `/find`.

Rust (`crates/tui/src/plugins/btw.rs:66`): still implements the one-shot `/btw` dialog and describes it as
`"One-shot answer from the session's context without adding to the conversation"`, so `P.8/select-search`'s `slash`
checkpoint still shows `/btw` below `/find` (shifting `/find` up one row).

Reason: #69799 has not been ported to `cli-rs` yet. Delete this file and its `P.8/select-search` allowance when
porting #69799.

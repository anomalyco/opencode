# PRD 001 — Amendment 1 (WS-1 lease extension)

Date: 2026-12-22. Applies to workstream WS-1 only; the WS-1 JSON manifest entry and its turnkey blueprint section in the main PRD were amended in place (strict-parser re-validated: 5 ownedFiles, 5 atomicChanges).

## What changed and why

WS-1's worker hit its lease boundary and emitted a BLOCKER REPORT: `packages/desktop/apps/desktop/src/stories/composer/prompt_history.rs:17` calls the pre-change two-argument `PromptHistory::add(Entry, bool)`. The scoped signature from WS-0 is `add(scope: Option<&str>, entry: Entry, shell: bool)`, so the Composer/History story fixture no longer compiles. The worker correctly refused to touch an unowned file.

The file was added to WS-1's `ownedFiles` (now 5, at the per-workstream cap) with an exact replacement block as File 5 in the WS-1 turnkey blueprint. The two `caches.rs` atomic changes were consolidated into one (test module named inside it) to stay within the 5-change cap.

## The fix, precisely

The story seeds the `PROMPTS` slot and replays real ↑/↓ keys through `App::history_key`, so the seeded scope must equal what `SuggestionsHost::prompt_scope` reports at replay time (`App::active_session_id`, route-derived). The story therefore:

1. Routes itself to the existing fixture session `crate::stories::fixture_ids::MAIN` via `crate::Route::here` (the established pattern in `stories/demo.rs:56` and `stories/timeline/tool_group.rs:277`), making the demo deterministic from any starting route.
2. Seeds the three prompts under `s.active_session_id()` — the same source the read path uses — so the replay recalls exactly what it recorded.

## Corrections to the main PRD's Pre-Design Checkpoint

- Checkpoint item 3 claimed the only `PROMPTS` writer is `App::record_sent`. False: the Composer/History story (`stories/composer/prompt_history.rs`) is a second writer. This amendment and the lease extension cover it.
- The critic review additionally found a fourth `PromptHistory::remove` call site not listed in checkpoint item 3: `shell/menus/add_menu/split/pending.rs:328`. Its signature is unchanged by this PRD, so it compiles and gains all-bucket scanning automatically; recorded here for completeness.

## Review state

- Critic review of the WS-0 diff: VERDICT ACCEPTABLE for the three feature-crate files. All design invariants verified by trace (per-session isolation, legacy never surfaced, LRU keep-rule arithmetic re-done by hand, byte budgets, hydration Phase machine, serde round-trip). The critic's only blocking concern was this same unowned story caller, now covered by the lease extension.
- Critic-accepted nits, no action: (a) `hydrate` no longer re-saves an over-budget v1 doc immediately (memory bounded either way; disk converges on next save); (b) v2 parsing builds a `Value` DOM at startup where v1 used the zero-DOM fast path (one-shot, bounded by the 4 MiB doc cap; the zero-DOM path lives in the frozen `opencode-ui` crate); (c) a comment in `prompt_history.rs` describes a legacy-over-budget state the `Inner` caps make unreachable via the API (defensive wording, harmless).
- Pre-existing, unrelated to this branch: workspace-wide `clippy -D warnings` fails in `crates/net-trust` (rust 1.99.0 lints on an untouched crate). Will be reported as-is at final verification, not fixed here.
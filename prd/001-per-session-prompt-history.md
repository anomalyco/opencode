# PRD 001 — Per-session prompt history (↑ recalls only the current session)

Today: 2026-12-22

Fork: `github.com/stasars/opencode` (fork of `anomalyco/opencode`), branch `per-session-prompt-history`, worktree `.worktrees/per-session-history`. All paths below are relative to the repository root; Rust crate paths are relative to `packages/desktop/`.

## Background

In the OpenCode desktop app (Rune), pressing ↑ in the composer recalls previously sent prompts. The recall list is stored as one global document (`opencode.global.dat:prompt-history.v1`) with two flat lists (`normal`, `shell`) and no session attribution, so ↑ walks prompts sent in every session. The requested behavior: ↑ recalls only prompts sent in the session currently open.

## Problem

`packages/desktop/features/composer-input/src/prompt_history.rs#PromptHistory` wraps a single global `session_view::composer::history::PromptHistory<String>` (re-export of `opencode_ui::prompt_history::PromptHistory`, `packages/desktop/crates/opencode-ui/src/prompt_history.rs:178`) and persists it as one JSON document. Every read consumer (↑/↓ walk, Shift+↑ history list) indexes that one list via `SuggestionsHost::prompts()` (`features/composer-input/src/suggestions/mod.rs:45`), so cross-session prompts surface everywhere.

## Pre-Design Checkpoint

1. Storage document key and format verified: `PROMPT_HISTORY_DOCUMENT = "opencode.global.dat:prompt-history.v1"` (`features/composer-input/src/prompt_history.rs:17`); wire format `{"normal":[{text,pills}],"shell":[...]}` written by `PromptHistory::to_json_string` (`crates/opencode-ui/src/prompt_history.rs:250`) and read by `from_json_str` (`:224`); document cap 4 MiB enforced by `MAX_SEED_DOC_BYTES` (`crates/opencode-storage/src/native/seed/drafts.rs:15`), which `set_doc` rejects with an error above the cap.
2. Read funnel verified — exactly 9 call sites of `entries(shell)`: `features/composer-input/src/suggestions/mod.rs` lines 249, 257, 579, 602; `features/composer-input/src/suggestions/history.rs` lines 32, 71, 83; `apps/desktop/src/session/composer/attachments/split/actions.rs:205`; `apps/desktop/src/shell/perf/breakdown/caches.rs:92`. All go through `SuggestionsHost::prompts()`; no other module reads the store.
3. Write funnel verified: the only recorder is `App::record_sent` (`apps/desktop/src/session/composer/prompt_history.rs:13`), called from 4 sites (`session/inbox/send.rs:195`, `session/composer/attachments/split/pending.rs:452`, `shell/menus/add_menu/split/lazy.rs:546,549`), each wrapping a send closure. Failed-send removal goes through `PromptHistory::remove(&Entry, bool)` at `session/inbox/send_failed/mod.rs:258`, `session/inbox/send_failed/stories.rs:609`, `workspace/lifecycle/new_session/mod.rs:649` — signature stays unchanged (removal scans all buckets).
4. Session identity verified: `App::active_session_id()` is inherent on `App` (`apps/desktop/src/shell/panels.rs:393`, reads `Route::Session { id }`); plain draft sends choose the session id client-side before the write (`session/inbox/send.rs:492-501`, `opencode_kit::client::session_id()`), and `begin_start` navigates synchronously via `open_with(id, ...)` (`workspace/lifecycle/new_session/mod.rs:173,189`) — so the post-send `active_session_id()` in `record_sent` is the new session's id. Exception, corrected by amendment 2 (part-2): command sends from the draft page diverge at `send.rs:411-414` into `add_menu.rs:449-454`'s `Write::Start`, which has no client-side id and navigates only when the server's `Incoming::Created` promotes the draft; WS-3 stashes those records and files them at that promotion.
5. Hydration lifecycle verified: `PromptHistory::load` + `hydrate(waker)` (`features/composer-input/src/prompt_history.rs:41,58`), driven by `dialogs/model_prefs.rs:197-203` and `workspace/windows/adapter.rs:435-436`; `Phase` state machine (Waiting/Read/Off) buffers sends made before storage is ready and replays them on hydrate. The rewrite keeps this machine intact (AGENTS.md "Explicit state machines" rule).
6. Slot registration verified: `register_slot<T: Default + 'static>` (`crates/opencode-kernel/src/lib.rs:253`); the rewritten struct keeps `#[derive(Default)]`.
7. Legacy seed migration verified: `convert_prompt_history` (`crates/opencode-storage/src/native/seed/mod.rs:662-669`) writes v1-format docs only during one-time import from the old Electron app; the new reader treats any v1 doc as the hidden `legacy` bucket, so imported history stays on disk and never surfaces in ↑ — consistent with the recorded decision.
8. Consumers of `opencode_ui::prompt_history` outside the wrapper use `Entry` only (send-failed outbox, queue, stories) — `Entry` is unchanged, so those call sites are untouched. `PromptHistory::step` (the `Scope`-generic walk) is used only by `crates/session-view/examples/support/story.rs` — untouched.
9. Budget constants verified exported: `MAX_NORMAL_BYTES` (2 MiB), `MAX_SHELL_BYTES` (1 MiB) via `pub use self::budget::...` (`crates/opencode-ui/src/prompt_history.rs:27`), reachable as `session_view::composer::history::MAX_NORMAL_BYTES` (`crates/session-view/src/composer/mod.rs:9` re-exports the module).

### Problem Solver Decision Record

- **Broken Assumption & Escape Altitude L\*:** The broken assumption is "prompt history is one user-level list" (L4/L5 altitude — the storage schema and module contract encoded a global scope). Escape altitude: L10 Storage & Index Engine — the contradiction dissolves by partitioning the stored structure by session id instead of filtering at read time with tags.
- **Concept-Tree Occam Prune:** Pruned branch A (tag every `Entry` with a session id and filter in `entries()`): rejected — adds a field to the hot wire type, breaks `Entry` equality used by failed-send removal, and still materializes filtered views per keypress. Pruned branch B (one storage document per session): rejected — requires save/load plumbing at every session switch with loss-on-switch failure modes, and multiplies storage keys. Pruned branch C (per-session documents + hydration swap): same switch-race flaw as B with more moving parts.
- **Unified Concept Set (Speed & Reliability):** Lens 13 (Disjoint Ownership & Partitioning — per-session buckets in the existing single document) fused with Lens 9 (Idempotency & Replayability — the existing `Phase` hydrate/replay machine and v1-tolerant reader make migration and restart recovery deterministic). K→1 collapse: the nine `entries(shell)` call sites collapse into one scope-aware accessor; the two byte-budget constants collapse into one shared total enforced by LRU eviction.
- **Rejected Epicycle & Solution Occam Delta:** Rejected epicycle: a new `SessionPromptHistory` type + migration service + settings toggle (Rung 5-style machinery). Chosen design entity delta: Δfiles = 0 new files in `crates/` (wrapper rewritten in place), Δtypes = 0 new public types (private `Sent`, private bucket map), Δstorage keys = 0 (same document key), Δconfig knobs = 0. The `opencode-ui` crate is untouched, so the embeddable `session-view` API and its example keep compiling unchanged.
- **Chosen Mechanism:** Rung 3 deterministic primitives only: a `BTreeMap<String, Inner>` bucket map keyed by session id, a `Vec<String>` LRU order, whole-session eviction under the pre-existing total byte budgets (2 MiB normal / 1 MiB shell, unchanged), and a versioned JSON document (`v:2`) whose reader also accepts the v1 shape as the frozen `legacy` bucket. No runtime scanning beyond the bucket map lookup (O(log n) over sessions), no locks, no probabilistic behavior.
- **Codebase Consolidation:** Reuses `opencode_ui::prompt_history::PromptHistory<String>` per bucket (dedup, byte capping, hashing, trimming all inherited unchanged), reuses the existing document key and hydration waker flow, reuses `Entry` verbatim, and reuses the suggestions machine untouched except for one new host-trait method with a default.
- **Verification Proof Contract (for QA):**
  - Repro Command (pre-change behavior): open two sessions, send a distinct prompt in each, press ↑ in either composer — the other session's prompt appears in the walk.
  - Invariant Assertion (post-change): in session B, ↑ recalls only prompts recorded under B's session id; session A's prompts never appear; a fresh session recalls nothing; the v1 document's prompts never appear in any session.
  - Regression Suite: `cd packages/desktop && cargo test -p opencode-feature-composer-input` (unit + E2E flow tests added by this PRD), `cargo check -p opencode-desktop`, `scripts/clippy.sh`, `scripts/guardrails.sh` (deviation: the workspace "zero automated tests" rule in `scripts/arch-check.sh` flags the new inline `#[cfg(test)]` modules — accepted deliberately for this fork per the user's instruction; all other guardrail checks must pass).

## Design

Storage document (same key `opencode.global.dat:prompt-history.v1`), new shape:

```json
{"v":2,"sessions":{"<sessionId>":{"normal":[{"text":"...","pills":[[s,e,"id"]]}],"shell":[]}},"order":["<oldest sid>","<newest sid>"],"legacy":{"normal":[...],"shell":[...]}}
```

- `sessions`: per-session lists; each value uses the existing v1 list format, parsed/serialized by the untouched `opencode_ui` inner type (per-list caps and dedup inherited).
- `order`: LRU eviction order (oldest first), touched on every recorded send.
- `legacy`: the pre-change global list. Kept on disk, never returned by `entries()`, never evicted; counted against the shared byte budgets so the document stays under the 4 MiB `set_doc` cap.
- Reader tolerance: a document without `v`/`sessions` (v1 shape, or the Electron seed import) parses entirely as `legacy`. A v2 document without `legacy` parses `legacy` as empty. Unparseable documents parse as empty everywhere (same failure behavior as today's reader).
- Budget enforcement on every recorded send: combined raw bytes over `legacy` + all `sessions` stay ≤ 2 MiB (normal) and ≤ 1 MiB (shell); over budget, least-recently-used sessions are evicted whole (the just-written session is never evicted). With budgets unchanged, the serialized document stays within the same size envelope the pre-change global lists had.
- `entries(scope, shell)`: returns the session bucket's list; `None` scope (composer off a session page) and unknown sessions return a shared empty list. `add(scope, ...)`: writes the session bucket; `None` scope writes `legacy` (kept, hidden). `remove(entry, shell)`: scans every bucket (failed-send removal call sites keep their current signature).
- Read side: `SuggestionsHost` gains `fn prompt_scope(&self) -> Option<String>` (default `None`); the desktop `App` implements it as `active_session_id()`. The nine `entries()` call sites pass the scope. ↑/↓ walking, Shift+↑ list, preview/apply effects, and the attachment-split gate all become per-session with no machine changes.
- Write side: `App::record_sent` computes the scope after the send closure runs (the route is already the new session's, including draft starts) and passes it to `record_if_sent`.

```mermaid
flowchart LR
  A[send prompt] --> B{route after send}
  B -->|Route::Session id| C[sessions id bucket]
  B -->|no session route| D[legacy bucket - kept, never recalled]
  C --> E[LRU touch + budget enforce]
  E --> F[save v2 document]
  F --> G[hydrate on launch: v1 doc becomes legacy]
```

## Questions & Answers

- Q: What happens to prompts sent before this change? A: Recorded decision from the user: they stay in the document's `legacy` bucket on disk and are hidden from ↑ everywhere (they carry no session attribution; showing them in every session would reintroduce the reported problem).
- Q: Should shell-mode (`!`) history also be per-session? A: Yes — it shares the same bucket structure; `entries(scope, shell)` scopes both lists identically.
- Q: What does ↑ do on a page without a session (e.g. a fresh draft before any send)? A: Nothing to recall (empty list); the first send lands in the session the send creates. Plain draft sends choose the session id client-side before the write and navigate synchronously. Command sends from the draft page create their session on the server instead — amendment 2 (WS-3) holds those records in a bounded pending queue and files them when the `Incoming::Created` draft promotion names the session.
- Q: Why not tag entries instead of buckets? A: Tagging changes the `Entry` wire type and its equality semantics (failed-send removal matches entries by value), and forces materialized filtered views on every keypress. Buckets keep `Entry` frozen and reads zero-copy.
- Open questions: 0.

## Workstream Manifest

```json
{
  "prdId": "001-per-session-prompt-history",
  "worktreePath": ".worktrees/per-session-history",
  "openQuestions": 0,
  "integrationVerifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input",
  "workstreams": [
    {
      "id": "WS-0",
      "wave": 0,
      "layer": "interfaces_first",
      "title": "Per-session prompt-history store + scoped suggestion host",
      "description": "Rewrite the composer-input prompt-history wrapper into per-session buckets with a v2 document (v1-tolerant, legacy hidden), add prompt_scope to SuggestionsHost, update all feature-crate entries() call sites, and add inline unit tests.",
      "atomicChanges": [
        "packages/desktop/features/composer-input/src/prompt_history.rs: replace the single global inner list with sessions BTreeMap<String, Inner<String>> + order Vec<String> LRU + frozen legacy bucket + empty fallback; entries(scope, shell), add(scope, entry, shell), record_if_sent(composer, entry, shell, scope), remove(entry, shell) scanning all buckets, for_each_list visitor; parse_document/serialize_document for the v2 shape with v1-as-legacy tolerance; LRU eviction under MAX_NORMAL_BYTES/MAX_SHELL_BYTES totals.",
        "packages/desktop/features/composer-input/src/prompt_history.rs: add an inline #[cfg(test)] mod tests covering v1 parse, v2 round-trip, per-session isolation, legacy hiding, None-scope behavior, LRU eviction keep-rule, and remove-across-buckets.",
        "packages/desktop/features/composer-input/src/suggestions/mod.rs: add SuggestionsHost::prompt_scope(&self) -> Option<String> default None; pass scope at the four entries() call sites (Effect::Preview, Effect::Apply, history_key_in, open_history).",
        "packages/desktop/features/composer-input/src/suggestions/history.rs: pass scope at the three entries() call sites (collect_matching, has_history_id, first_history_id)."
      ],
      "ownedFiles": [
        "packages/desktop/features/composer-input/src/prompt_history.rs",
        "packages/desktop/features/composer-input/src/suggestions/mod.rs",
        "packages/desktop/features/composer-input/src/suggestions/history.rs"
      ],
      "readOnlyContext": [
        "prd/001-per-session-prompt-history.md",
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs",
        "packages/desktop/crates/opencode-ui/src/prompt_history/budget.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input"
    },
    {
      "id": "WS-1",
      "wave": 1,
      "layer": "providers_parallel",
      "dependsOn": ["WS-0"],
      "title": "Desktop app scope plumbing + byte accounting",
      "description": "Implement prompt_scope on the App suggestions host, record sends under the post-send active session id, scope the attachment-split history gate, extend perf byte accounting over all buckets, and reseed the Composer/History story under a session scope.",
      "atomicChanges": [
        "packages/desktop/apps/desktop/src/session/composer/suggestions.rs: implement SuggestionsHost::prompt_scope for App as self.active_session_id().map(str::to_owned).",
        "packages/desktop/apps/desktop/src/session/composer/prompt_history.rs: in App::record_sent compute the scope after send(self) via self.active_session_id().map(str::to_owned) and pass scope.as_deref() to record_if_sent.",
        "packages/desktop/apps/desktop/src/session/composer/attachments/split/actions.rs: scope the has_entries gate at line 205 with s.active_session_id().map(str::to_owned) passed to entries().",
        "packages/desktop/apps/desktop/src/shell/perf/breakdown/caches.rs: rewrite prompt_history_bytes to iterate prompts.for_each_list(...) covering every bucket, and add an inline #[cfg(test)] mod tests building PromptHistory::load(false), adding entries under two scopes, and asserting prompt_history_bytes counts entries from both buckets.",
        "packages/desktop/apps/desktop/src/stories/composer/prompt_history.rs: route the story to crate::stories::fixture_ids::MAIN via crate::Route::here and seed the three prompts under s.active_session_id() so the scoped history.add(scope, entry, shell) call compiles and the up-arrow replay recalls exactly what it recorded."
      ],
      "ownedFiles": [
        "packages/desktop/apps/desktop/src/session/composer/suggestions.rs",
        "packages/desktop/apps/desktop/src/session/composer/prompt_history.rs",
        "packages/desktop/apps/desktop/src/session/composer/attachments/split/actions.rs",
        "packages/desktop/apps/desktop/src/shell/perf/breakdown/caches.rs",
        "packages/desktop/apps/desktop/src/stories/composer/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/001-per-session-prompt-history.md",
        "packages/desktop/features/composer-input/src/prompt_history.rs",
        "packages/desktop/apps/desktop/src/shell/panels.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-desktop prompt_history"
    },
    {
      "id": "WS-2",
      "wave": 2,
      "layer": "consumers_after",
      "dependsOn": ["WS-0", "WS-1"],
      "title": "End-to-end prompt-history flow tests",
      "description": "Add final-wave end-to-end flow tests exercising the full lifecycle: v1 document migration to hidden legacy, per-session record/recall isolation, serialize/parse round-trip, and LRU eviction under the shared budgets.",
      "atomicChanges": [
        "packages/desktop/features/composer-input/src/prompt_history.rs: add an inline #[cfg(test)] mod e2e_flow_tests with an end-to-end flow test: load(false), record_if_sent under sessions A and B, assert entries isolation per scope, serialize_document then parse_document round-trip preserving both buckets and order, a v1-shaped document parsing to hidden legacy, and a budget-overflow case evicting the oldest session while keeping the just-written one."
      ],
      "ownedFiles": [
        "packages/desktop/features/composer-input/src/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/001-per-session-prompt-history.md",
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input e2e_flow"
    },
    {
      "id": "WS-3",
      "wave": 3,
      "layer": "consumers_after",
      "dependsOn": ["WS-0", "WS-1", "WS-2"],
      "title": "Stash-and-file command draft sends",
      "description": "Hold scopeless sends in a bounded store-side pending queue and file them into the session when the Incoming::Created draft promotion names it, fixing command sends from the draft page that recorded into the hidden legacy bucket; plus the critic's victim-choice test strength and the trailing-newline nit.",
      "atomicChanges": [
        "packages/desktop/features/composer-input/src/prompt_history.rs: add the MAX_PENDING = 8 bound, a pending VecDeque<(Entry, bool)> field, pub fn stash_pending(&mut self, entry: Entry, shell: bool) (newest kept, oldest dropped past the cap), and pub fn drain_pending_into(&mut self, scope: &str) -> bool filing every stashed entry via add_in, riding the Phase::Waiting sent replay and saving when Phase::Read.",
        "packages/desktop/features/composer-input/src/prompt_history.rs: extend the inline unit tests with a stash/drain test covering filing, queue clearing, and the 8-entry bound, and rewrite the e2e flow tests' step-5 eviction block as the victim-choice version asserting no false eviction under budget, then ses_old evicted while ses_mid and the just-written ses_fresh survive.",
        "packages/desktop/apps/desktop/src/session/composer/prompt_history.rs: in App::record_sent, when the post-send scope is None and the send emptied the composer, call stash_pending instead of recording scopeless; restore the file's trailing newline; correct the scope comment to name the command-draft promotion path.",
        "packages/desktop/apps/desktop/src/shell/menus/add_menu/pending.rs: in promote_created_impl, immediately after the matched draft tab becomes a session tab (self.tabs[idx] = Tab::session_on(...)), drain the store's pending queue into the new session id via drain_pending_into(session); the unmatched-req_id fallback must not drain."
      ],
      "ownedFiles": [
        "packages/desktop/features/composer-input/src/prompt_history.rs",
        "packages/desktop/apps/desktop/src/session/composer/prompt_history.rs",
        "packages/desktop/apps/desktop/src/shell/menus/add_menu/pending.rs"
      ],
      "readOnlyContext": [
        "prd/001-per-session-prompt-history.md",
        "prd/001-per-session-prompt-history/part-2.md",
        "packages/desktop/crates/opencode-kit/src/client/worker/writes.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input"
    },
    {
      "id": "WS-4",
      "wave": 4,
      "layer": "consumers_after",
      "dependsOn": ["WS-3"],
      "title": "Drop unnecessary mut in the e2e flow test",
      "description": "Remove the unnecessary mut from the e2e flow test's busy composer binding so the crate's test-target clippy is clean under the workspace -D warnings gate; the e2e flow tests module is re-verified by the crate test runner.",
      "instructions": "In `packages/desktop/features/composer-input/src/prompt_history.rs`, inside `mod e2e_flow_tests`'s `end_to_end_send_recall_migrate_evict_flow`, locate the line `let mut busy = TextEdit::new(\"draft text\");` (clippy::unnecessary_mut_passed flags it at the `record_if_sent` call below). Change it to `let busy = TextEdit::new(\"draft text\");` and change the call `h.record_if_sent(&mut busy, entry(\"not sent\"), false, Some(\"ses_a\"));` to `h.record_if_sent(&busy, entry(\"not sent\"), false, Some(\"ses_a\"));`. Change nothing else in the file. Verify with `cd packages/desktop && cargo test -p opencode-feature-composer-input` (all tests must pass) and `cargo clippy -p opencode-feature-composer-input --all-targets` (zero warnings in the crate).",
      "atomicChanges": [
        "packages/desktop/features/composer-input/src/prompt_history.rs: update the e2e flow tests module's busy composer binding — drop the unnecessary `mut` and pass `&busy` to record_if_sent, per clippy::unnecessary_mut_passed — then re-run the crate's unit and e2e tests with cargo test."
      ],
      "ownedFiles": [
        "packages/desktop/features/composer-input/src/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/001-per-session-prompt-history.md"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input"
    },
    {
      "id": "WS-5",
      "wave": 5,
      "layer": "consumers_after",
      "dependsOn": ["WS-4"],
      "title": "Trailing newline + e2e comment wording",
      "description": "Append the trailing newline the WS-3 run claimed but did not deliver to the app-side record_sent file (od-verified missing by the critic), and correct the e2e flow tests' step-5 comment to say two sessions sit under budget before the breaching write.",
      "instructions": "Two surgical edits, nothing else. (1) `packages/desktop/apps/desktop/src/session/composer/prompt_history.rs` currently ends with `}` and no trailing newline (`git diff` shows '\\ No newline at end of file'; the critic od-verified it). Rewrite the file with its exact current content plus a single newline character after the final `}` — prefer the write tool with the full content; if you use edit, the newString must end with a newline. If shell access permits, confirm with `od -c` on the file tail that it ends `} \\n`. (2) In `packages/desktop/features/composer-input/src/prompt_history.rs`, inside `mod e2e_flow_tests`'s step-5 block, change the comment phrase 'three sessions under budget' to 'two sessions under budget' — only ses_old and ses_mid exist before the breaching ses_fresh write; keep the rest of the comment and all code identical. Verify with `cd packages/desktop && cargo test -p opencode-feature-composer-input` (all tests pass) and confirm the app file's diff against HEAD shows no '\\ No newline at end of file' marker.",
      "atomicChanges": [
        "packages/desktop/apps/desktop/src/session/composer/prompt_history.rs: append the missing trailing newline so the file ends with a newline character after the final closing brace; change no other byte (od -c must show the file ending '} \\n').",
        "packages/desktop/features/composer-input/src/prompt_history.rs: update the e2e flow tests' step-5 comment from 'three sessions under budget' to 'two sessions under budget' to match the assertions; no code changes."
      ],
      "ownedFiles": [
        "packages/desktop/apps/desktop/src/session/composer/prompt_history.rs",
        "packages/desktop/features/composer-input/src/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/001-per-session-prompt-history.md",
        "prd/001-per-session-prompt-history/part-2.md"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input"
    }
  ]
}
```

### [WS-0] Per-session prompt-history store + scoped suggestion host

Turnkey blueprint. Working directory for all commands: `packages/desktop`. Do not explore; every file below is fully specified.

**File 1 — replace the entire contents of `packages/desktop/features/composer-input/src/prompt_history.rs` with:**

```rust
//! The prompts you sent, which ↑ and ↓ and Shift+↑ in the composer recall (the suggestion
//! machine's browsing and history list, [`crate::suggestions`]), backed by
//! [`session_view::composer::history`] and kept in the app's database as one document
//! ([`PROMPT_HISTORY_DOCUMENT`]; long prompts are chunked there). The lists are per session:
//! ↑ recalls only the prompts sent in the session the composer sits on, and a session that
//! hasn't sent anything recalls nothing. The pre-scoping global list stays in the document's
//! `legacy` bucket on disk but is never recalled. The first frame doesn't draw it, so it comes
//! in after ([`PromptHistory::hydrate`]).

use std::collections::{BTreeMap, VecDeque};

use opencode_platform::storage;
use rune::{TextEdit, Waker};
use serde_json::{Value, json};

pub use opencode_platform::storage::DocLookup;
pub use session_view::composer::history::Entry;
use session_view::composer::history::{MAX_NORMAL_BYTES, MAX_SHELL_BYTES, PromptHistory as Inner};

/// Document key matching `opencode_storage::PROMPT_HISTORY_DOCUMENT`.
pub const PROMPT_HISTORY_DOCUMENT: &str = "opencode.global.dat:prompt-history.v1";

/// Combined raw-byte budgets over every session's lists plus the frozen legacy bucket — the
/// same totals the pre-scoping global lists had, so the document stays under `opencode-storage`'s
/// 4 MiB cap. Over budget, the least recently used session's lists are evicted whole. A legacy
/// bucket alone over budget leaves the document unsavable, keeping the on-disk copy untouched.
const MAX_TOTAL_NORMAL_BYTES: usize = MAX_NORMAL_BYTES;
const MAX_TOTAL_SHELL_BYTES: usize = MAX_SHELL_BYTES;

#[derive(Default)]
pub struct PromptHistory {
    /// Each session's lists, keyed by session id.
    sessions: BTreeMap<String, Inner<String>>,
    /// Session ids oldest-first, touched on every recorded send: the LRU eviction order.
    order: Vec<String>,
    /// The pre-scoping global list: kept on disk, never recalled.
    legacy: Inner<String>,
    /// Stands in for [`PromptHistory::entries`] so it can keep returning a reference.
    empty: Inner<String>,
    phase: Phase,
}

/// Whether the saved lists are in memory.
#[derive(Default)]
enum Phase {
    /// Not yet: the prompts sent meanwhile (oldest first) go on top of them once they are.
    /// `asked`: their read is on its way.
    Waiting { sent: Vec<Sent>, asked: bool },
    /// In memory: every send saves.
    Read,
    /// A run that keeps nothing.
    #[default]
    Off,
}

/// A prompt sent while the saved lists were still waiting on [`PromptHistory::hydrate`].
struct Sent {
    scope: Option<String>,
    entry: Entry,
    shell: bool,
}

impl PromptHistory {
    /// The saved lists when they're in memory already, else none until [`PromptHistory::hydrate`].
    /// `persists`: sends are saved.
    pub fn load(persists: bool) -> PromptHistory {
        let mut h = PromptHistory {
            sessions: BTreeMap::new(),
            order: Vec::new(),
            legacy: Inner::default(),
            empty: Inner::default(),
            phase: if persists { Phase::Waiting { sent: Vec::new(), asked: false } } else { Phase::Off },
        };
        h.hydrate(None);
        h
    }

    /// Whether saved prompt history is still waiting to be hydrated from storage.
    #[inline]
    pub fn needs_hydrate(&self) -> bool {
        matches!(self.phase, Phase::Waiting { .. })
    }

    /// Takes the saved lists once the storage has them in memory, the prompts sent since launch on
    /// top; the first time they aren't, asks for them (`waker` runs once they're in).
    pub fn hydrate(&mut self, waker: Option<Waker>) {
        let Phase::Waiting { asked, .. } = &mut self.phase else { return };
        if !storage::is_ready() {
            return;
        }
        let text = match storage::doc(PROMPT_HISTORY_DOCUMENT) {
            DocLookup::Ready(Some(text)) => Some(text),
            DocLookup::Ready(None) => None,
            DocLookup::Pending => {
                if !*asked && let Some(w) = waker {
                    *asked = true;
                    storage::load_docs(&[PROMPT_HISTORY_DOCUMENT], Box::new(move || w()));
                }
                return;
            }
        };
        let Phase::Waiting { sent, .. } = std::mem::replace(&mut self.phase, Phase::Read) else { return };
        if let Some(text) = text {
            let (sessions, order, legacy) = parse_document(&text);
            self.sessions = sessions;
            self.order = order;
            self.legacy = legacy;
        }
        let mut changed = false;
        for Sent { scope, entry, shell } in sent {
            changed |= self.add_in(scope.as_deref(), entry, shell);
        }
        if changed {
            self.save();
        }
    }

    /// The session `scope`'s saved list: empty for a scopeless composer and for a session that
    /// hasn't sent a prompt yet. The legacy bucket is never returned.
    pub fn entries(&self, scope: Option<&str>, shell: bool) -> &VecDeque<Entry> {
        match scope.and_then(|s| self.sessions.get(s)) {
            Some(inner) => inner.entries(shell),
            None => self.empty.entries(shell),
        }
    }

    /// Records a sent prompt in session `scope` — the kept-but-unrecalled legacy bucket without
    /// one.
    pub fn add(&mut self, scope: Option<&str>, entry: Entry, shell: bool) {
        if let Phase::Waiting { sent, .. } = &mut self.phase {
            sent.push(Sent { scope: scope.map(str::to_owned), entry: entry.clone(), shell });
        }
        if self.add_in(scope, entry, shell) && matches!(self.phase, Phase::Read) {
            self.save();
        }
    }

    /// Drops a prompt whose send failed and returned to the composer (`removeHistoryEntry`,
    /// `entry.ts:67-76`), from every session's list and the legacy one.
    pub fn remove(&mut self, entry: &Entry, shell: bool) {
        if let Phase::Waiting { sent, .. } = &mut self.phase {
            sent.retain(|s| !(s.shell == shell && s.entry == *entry));
        }
        let mut changed = self.legacy.remove(entry, shell);
        for inner in self.sessions.values_mut() {
            changed |= inner.remove(entry, shell);
        }
        if changed && matches!(self.phase, Phase::Read) {
            self.save();
        }
    }

    /// Captures the composer's current prompt before a send attempt.
    pub fn capture(composer: &TextEdit, shell: bool) -> (Entry, bool) {
        (Entry::of(composer), shell)
    }

    /// Records a prompt captured before sending if sending emptied the composer.
    /// A send that failed or waits leaves the text, and records nothing.
    pub fn record_if_sent(&mut self, composer: &TextEdit, entry: Entry, shell: bool, scope: Option<&str>) {
        if composer.text.is_empty() && !entry.text.is_empty() {
            self.add(scope, entry, shell);
        }
    }

    /// Every stored list (legacy first, then each session, normal and shell), for byte accounting.
    pub fn for_each_list(&self, mut f: impl FnMut(&VecDeque<Entry>)) {
        f(self.legacy.entries(false));
        f(self.legacy.entries(true));
        for inner in self.sessions.values() {
            f(inner.entries(false));
            f(inner.entries(true));
        }
    }

    fn add_in(&mut self, scope: Option<&str>, entry: Entry, shell: bool) -> bool {
        let Some(scope) = scope else {
            return self.legacy.add(entry, shell);
        };
        if entry.text.trim().is_empty() {
            return false;
        }
        let changed = self.sessions.entry(scope.to_owned()).or_default().add(entry, shell);
        if changed {
            self.touch(scope);
            self.enforce_budget(Some(scope));
        }
        changed
    }

    /// Moves `scope` to the newest end of the LRU order.
    fn touch(&mut self, scope: &str) {
        self.order.retain(|s| s != scope);
        self.order.push(scope.to_owned());
    }

    /// Evicts least-recently-used sessions whole until the combined raw bytes fit the budgets;
    /// `keep` — the session just written — is never evicted.
    fn enforce_budget(&mut self, keep: Option<&str>) {
        loop {
            let (normal, shell) = self.totals();
            if normal <= MAX_TOTAL_NORMAL_BYTES && shell <= MAX_TOTAL_SHELL_BYTES {
                return;
            }
            let Some(at) = self.order.iter().position(|s| Some(s.as_str()) != keep) else { return };
            let sid = self.order.remove(at);
            self.sessions.remove(&sid);
        }
    }

    fn totals(&self) -> (usize, usize) {
        let mut normal = 0usize;
        let mut shell = 0usize;
        for inner in std::iter::once(&self.legacy).chain(self.sessions.values()) {
            for e in inner.entries(false) {
                normal = normal.saturating_add(e.byte_len());
            }
            for e in inner.entries(true) {
                shell = shell.saturating_add(e.byte_len());
            }
        }
        (normal, shell)
    }

    fn save(&self) {
        storage::set_doc(PROMPT_HISTORY_DOCUMENT, Some(serialize_document(&self.sessions, &self.order, &self.legacy)));
    }
}

/// The on-disk document: `{"v":2,"sessions":{<sid>:{"normal":[…],"shell":[…]}},
/// "order":[oldest-first sids],"legacy":{…}}`. A pre-scoping v1 document (`{"normal":[…],
/// "shell":[…]}`) parses as the legacy bucket alone.
fn parse_document(text: &str) -> (BTreeMap<String, Inner<String>>, Vec<String>, Inner<String>) {
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
        return (BTreeMap::new(), Vec::new(), Inner::default());
    };
    let mut sessions = BTreeMap::new();
    if let Some(Value::Object(map)) = root.get("sessions") {
        for (sid, v) in map {
            let inner = Inner::from_json(v);
            if !inner.entries(false).is_empty() || !inner.entries(true).is_empty() {
                sessions.insert(sid.clone(), inner);
            }
        }
    }
    let order = match root.get("order") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|sid| sessions.contains_key(*sid))
            .map(str::to_owned)
            .collect(),
        _ => sessions.keys().cloned().collect(),
    };
    let legacy = match root.get("legacy") {
        Some(v) => Inner::from_json(v),
        None => Inner::from_json(&root),
    };
    (sessions, order, legacy)
}

fn serialize_document(sessions: &BTreeMap<String, Inner<String>>, order: &[String], legacy: &Inner<String>) -> String {
    let mut map = serde_json::Map::with_capacity(sessions.len());
    for (sid, inner) in sessions {
        map.insert(sid.clone(), inner.to_json());
    }
    let mut root = serde_json::Map::with_capacity(4);
    root.insert("v".to_owned(), json!(2));
    root.insert("sessions".to_owned(), Value::Object(map));
    root.insert("order".to_owned(), Value::Array(order.iter().map(|s| json!(s.as_str())).collect()));
    root.insert("legacy".to_owned(), legacy.to_json());
    serde_json::to_string(&Value::Object(root))
        .unwrap_or_else(|_| r#"{"v":2,"sessions":{},"order":[],"legacy":{"normal":[],"shell":[]}}"#.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    #[test]
    fn v1_document_parses_as_hidden_legacy() {
        let (sessions, order, legacy) = parse_document(r#"{"normal":[{"text":"old global","pills":[]}],"shell":[]}"#);
        assert!(sessions.is_empty());
        assert!(order.is_empty());
        assert_eq!(legacy.entries(false).len(), 1);
        assert_eq!(legacy.entries(false)[0].text, "old global");
    }

    #[test]
    fn v2_round_trip_preserves_sessions_order_and_legacy() {
        let mut sessions = BTreeMap::new();
        let mut a = Inner::default();
        assert!(a.add(entry("hello from a"), false));
        sessions.insert("ses_a".to_owned(), a);
        let legacy = Inner::default();
        let order = vec!["ses_a".to_owned()];
        let text = serialize_document(&sessions, &order, &legacy);
        let (parsed, parsed_order, parsed_legacy) = parse_document(&text);
        assert_eq!(parsed_order, order);
        assert_eq!(parsed["ses_a"].entries(false).len(), 1);
        assert!(parsed_legacy.entries(false).is_empty());
    }

    #[test]
    fn entries_are_isolated_per_session_and_scope() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("prompt a1"), false);
        h.add(Some("ses_b"), entry("prompt b1"), false);
        h.add(Some("ses_a"), entry("prompt a2"), true);
        assert_eq!(h.entries(Some("ses_a"), false).len(), 1);
        assert_eq!(h.entries(Some("ses_a"), false)[0].text, "prompt a1");
        assert_eq!(h.entries(Some("ses_b"), false).len(), 1);
        assert_eq!(h.entries(Some("ses_b"), true).len(), 1);
        assert!(h.entries(Some("ses_c"), false).is_empty());
        assert!(h.entries(None, false).is_empty());
    }

    #[test]
    fn none_scope_records_into_hidden_legacy() {
        let mut h = PromptHistory::load(false);
        h.add(None, entry("scopeless"), false);
        assert!(h.entries(None, false).is_empty());
        let text = serialize_document(&h.sessions, &h.order, &h.legacy);
        let (_, _, legacy) = parse_document(&text);
        assert_eq!(legacy.entries(false).len(), 1);
    }

    #[test]
    fn empty_entries_are_never_recorded() {
        let mut h = PromptHistory::load(false);
        assert!(!h.add(Some("ses_a"), entry("   "), false));
        assert!(h.entries(Some("ses_a"), false).is_empty());
    }

    #[test]
    fn remove_scans_every_bucket() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("dup"), false);
        h.add(Some("ses_b"), entry("dup"), false);
        h.add(None, entry("dup"), false);
        assert!(h.remove(&entry("dup"), false));
        assert!(h.entries(Some("ses_a"), false).is_empty());
        assert!(h.entries(Some("ses_b"), false).is_empty());
    }

    #[test]
    fn lru_eviction_keeps_the_just_written_session() {
        let mut h = PromptHistory::load(false);
        // One oversized legacy entry forces eviction pressure on every session add.
        let big = "x".repeat(MAX_TOTAL_NORMAL_BYTES);
        h.legacy.add(entry(&big), false);
        h.add(Some("ses_old"), entry("old session prompt"), false);
        h.add(Some("ses_new"), entry("new session prompt"), false);
        // ses_old is least recently used and over budget: evicted whole; ses_new (keep) survives.
        assert!(h.entries(Some("ses_old"), false).is_empty());
        assert_eq!(h.entries(Some("ses_new"), false).len(), 1);
    }
}
```

Note for the worker: the unit-test module above is part of the same file replacement — write the file exactly as specified, including `mod tests`.

**File 2 — `packages/desktop/features/composer-input/src/suggestions/mod.rs`:**

1. In `trait SuggestionsHost`, immediately after the `fn prompts(&self) -> &PromptHistory;` method (line 45), add:

```rust
    /// The session whose sent prompts ↑/↓ recall and the history list shows; `None` off a
    /// session page, which recalls nothing.
    fn prompt_scope(&self) -> Option<String> {
        None
    }
```

2. Line 249 (`Effect::Preview` arm), replace:

```rust
            if let Some(entry) = history_index(&id).and_then(|i| host.prompts().entries(shell).get(i).cloned()) {
```

with:

```rust
            let scope = host.prompt_scope();
            if let Some(entry) = history_index(&id).and_then(|i| host.prompts().entries(scope.as_deref(), shell).get(i).cloned()) {
```

(keep the arm's surrounding lines unchanged; `let shell = host.shell_mode();` stays above).

3. Line 257 (`Effect::Apply` arm), replace:

```rust
            if let Some(entry) = host.prompts().entries(shell).get(index).cloned() {
```

with:

```rust
            let scope = host.prompt_scope();
            if let Some(entry) = host.prompts().entries(scope.as_deref(), shell).get(index).cloned() {
```

4. Line 579 (`history_key_in`), replace:

```rust
    let entries = host.prompts().entries(host.shell_mode()).len();
```

with:

```rust
    let scope = host.prompt_scope();
    let entries = host.prompts().entries(scope.as_deref(), host.shell_mode()).len();
```

5. Line 602 (`open_history`), replace:

```rust
    if host.suggest().state.is_open() || host.prompts().entries(host.shell_mode()).is_empty() || !host.composer().text.is_empty() {
```

with:

```rust
    let scope = host.prompt_scope();
    if host.suggest().state.is_open() || host.prompts().entries(scope.as_deref(), host.shell_mode()).is_empty() || !host.composer().text.is_empty() {
```

**File 3 — `packages/desktop/features/composer-input/src/suggestions/history.rs`:**

1. Line 32 (`collect_matching`), replace:

```rust
    let entries = host.prompts().entries(host.shell_mode());
```

with:

```rust
    let scope = host.prompt_scope();
    let entries = host.prompts().entries(scope.as_deref(), host.shell_mode());
```

2. Line 71 (`has_history_id`), replace:

```rust
    let Some(entry) = host.prompts().entries(host.shell_mode()).get(index) else {
```

with:

```rust
    let scope = host.prompt_scope();
    let Some(entry) = host.prompts().entries(scope.as_deref(), host.shell_mode()).get(index) else {
```

3. Lines 82-83 (`first_history_id`), replace:

```rust
    host.prompts()
        .entries(host.shell_mode())
```

with:

```rust
    let scope = host.prompt_scope();
    host.prompts()
        .entries(scope.as_deref(), host.shell_mode())
```

Verification: `cd packages/desktop && cargo test -p opencode-feature-composer-input` must pass (compiles the crate with the new tests and runs them).

### [WS-1] Desktop app scope plumbing + byte accounting

Turnkey blueprint. Working directory for all commands: `packages/desktop`. WS-0 must be complete (the feature crate exposes the new scoped API).

**File 1 — `packages/desktop/apps/desktop/src/session/composer/suggestions.rs`:** inside `impl SuggestionsHost for App` (starts line 30), immediately after the `fn prompts(&self) -> &PromptHistory { ... }` method (lines 47-49), add:

```rust
    fn prompt_scope(&self) -> Option<String> {
        self.active_session_id().map(str::to_owned)
    }
```

**File 2 — `packages/desktop/apps/desktop/src/session/composer/prompt_history.rs`:** replace the whole file with:

```rust
//! Desktop host adapter for `opencode_feature_composer_input::prompt_history`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::prompt_history::*;

use crate::App;

pub(crate) static PROMPTS: opencode_kernel::Slot<PromptHistory> = opencode_kernel::Slot::new();

impl App {
    /// Runs `send`, and records the prompt in the composer if that sent it (the composer is
    /// empty afterwards). A send that failed or waits leaves the text, and records nothing.
    pub fn record_sent(&mut self, send: impl FnOnce(&mut App)) {
        crate::model_prefs::ensure_prompt_history(self);
        let (entry, shell) = PromptHistory::capture(&self.composer, self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell());
        send(self);
        crate::attachments::undo::trim(self);
        // The send lands the composer on its session — including a draft's, whose id is chosen
        // before the write — so the scope is read after it.
        let scope = self.active_session_id().map(str::to_owned);
        self.kernel.slots.get_mut(&PROMPTS).record_if_sent(&self.composer, entry, shell, scope.as_deref());
    }
}
```

**File 3 — `packages/desktop/apps/desktop/src/session/composer/attachments/split/actions.rs`:** at lines 204-205, replace:

```rust
    let shell = shell_mode(s, true);
    let has_entries = !s.kernel.slots.get(&crate::prompt_history::PROMPTS).entries(shell).is_empty();
```

with:

```rust
    let shell = shell_mode(s, true);
    let scope = s.active_session_id().map(str::to_owned);
    let has_entries = !s.kernel.slots.get(&crate::prompt_history::PROMPTS).entries(scope.as_deref(), shell).is_empty();
```

**File 4 — `packages/desktop/apps/desktop/src/shell/perf/breakdown/caches.rs`:** replace the whole `prompt_history_bytes` function (lines 89-114) with:

```rust
fn prompt_history_bytes(prompts: &crate::prompt_history::PromptHistory) -> usize {
    let mut total = 0usize;
    prompts.for_each_list(|entries| {
        total = total.saturating_add(
            entries
                .len()
                .saturating_mul(std::mem::size_of::<crate::prompt_history::Entry>()),
        );
        for e in entries {
            total = total
                .saturating_add(e.text.capacity())
                .saturating_add(
                    e.pills
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(std::ops::Range<usize>, String)>()),
                )
                .saturating_add(
                    e.pills
                        .iter()
                        .fold(0usize, |a, (_, id)| a.saturating_add(id.capacity())),
                );
        }
    });
    total
}
```

and append at the end of the file:

```rust

#[cfg(test)]
mod tests {
    use super::prompt_history_bytes;
    use opencode_feature_composer_input::prompt_history::{Entry, PromptHistory};

    #[test]
    fn byte_accounting_covers_every_session_bucket() {
        let mut prompts = PromptHistory::load(false);
        prompts.add(Some("ses_a"), Entry { text: "alpha".to_owned(), pills: Vec::new() }, false);
        prompts.add(Some("ses_b"), Entry { text: "beta".to_owned(), pills: Vec::new() }, false);
        assert!(prompt_history_bytes(&prompts) > 0);
    }
}
```

Note: `prompt_history_bytes` is private (`fn`); the test module lives in the same file so it can call it via `super::`. If `opencode_feature_composer_input` is not already a direct dependency of the `opencode-desktop` crate, use the crate's existing re-export path `crate::prompt_history::{Entry, PromptHistory}` in the test imports instead (the app re-exports the feature crate's `prompt_history` module at `apps/desktop/src/session/composer/prompt_history.rs`).

**File 5 — `packages/desktop/apps/desktop/src/stories/composer/prompt_history.rs`** (lease amendment, WS-1 blocker: this story seeds the `PROMPTS` slot with the old two-argument `add`): replace the `open` function's opening through the seeding loop — from `fn open(s: &mut App, tx: &mut Play<App>) {` down to and including the `for text in [...] { ... }` loop's closing `}` — with:

```rust
fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    // History is per session: the story routes to the fixture session and seeds its prompts
    // under that scope, so the up-arrow replay recalls exactly what it recorded.
    *s.route = crate::Route::here(crate::stories::fixture_ids::MAIN.into());
    let history = s.kernel.slots.get_mut(&crate::prompt_history::PROMPTS);
    *history = PromptHistory::default();
    let scope = s.active_session_id().map(str::to_owned);
    for text in ["Add a retry budget to the stream reader", "Why does the sidebar jump on resize?", "Write a test for the fold toggle"] {
        history.add(scope.as_deref(), Entry { text: text.into(), pills: Vec::new() }, false);
    }
```

Everything after the loop (the `*s.composer = TextEdit::new("")` reset, the focus flag, the `tx.after(...)` key replays, and the `rune_register::register!` block) stays exactly as it is. `crate::Route::here(String)` and `crate::stories::fixture_ids::MAIN` are existing crate items used by sibling stories (`stories/timeline/tool_group.rs`, `stories/demo.rs`).

Verification: `cd packages/desktop && cargo test -p opencode-desktop prompt_history` must pass (runs the new byte-accounting test; compiles the app crate against the scoped feature API).

### [WS-2] End-to-end prompt-history flow tests

Turnkey blueprint. Working directory for all commands: `packages/desktop`. WS-0 and WS-1 must be complete.

Append this module to the end of `packages/desktop/features/composer-input/src/prompt_history.rs` (after the existing `mod tests`):

```rust

#[cfg(test)]
mod e2e_flow_tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    /// End-to-end flow: sends land in per-session buckets, each session recalls only its own
    /// prompts, the document round-trips through storage shape unchanged, a pre-change v1
    /// document migrates to the hidden legacy bucket, and budget pressure evicts the oldest
    /// session while sparing the one just written.
    #[test]
    fn end_to_end_send_recall_migrate_evict_flow() {
        // 1. Sends in two sessions plus one scopeless send.
        let mut h = PromptHistory::load(false);
        h.record_if_sent(&TextEdit::new(""), entry("first in A"), false, Some("ses_a"));
        h.record_if_sent(&TextEdit::new(""), entry("second in A"), false, Some("ses_a"));
        h.record_if_sent(&TextEdit::new(""), entry("only in B"), false, Some("ses_b"));
        h.record_if_sent(&TextEdit::new(""), entry("no session"), false, None);
        // A non-empty composer means the send did not go through: nothing records.
        let mut busy = TextEdit::new("draft text");
        h.record_if_sent(&mut busy, entry("not sent"), false, Some("ses_a"));

        // 2. Per-session isolation.
        let a: Vec<&str> = h.entries(Some("ses_a"), false).iter().map(|e| e.text.as_str()).rev().collect();
        assert_eq!(a, vec!["first in A", "second in A"]);
        assert_eq!(h.entries(Some("ses_b"), false).len(), 1);
        assert!(h.entries(None, false).is_empty(), "legacy never surfaces in recall");

        // 3. Document round-trip: serialize exactly what save() would write, parse it back.
        let text = serialize_document(&h.sessions, &h.order, &h.legacy);
        assert!(text.contains("\"v\":2"));
        let (sessions, order, legacy) = parse_document(&text);
        assert_eq!(order, h.order);
        assert_eq!(sessions["ses_a"].entries(false).len(), 2);
        assert_eq!(sessions["ses_b"].entries(false).len(), 1);
        assert_eq!(legacy.entries(false).len(), 1);
        assert_eq!(legacy.entries(false)[0].text, "no session");

        // 4. v1 migration: a pre-change document becomes hidden legacy, nothing else.
        let (v1_sessions, v1_order, v1_legacy) =
            parse_document(r#"{"normal":[{"text":"ancient","pills":[]}],"shell":[{"text":"old shell","pills":[]}]}"#);
        assert!(v1_sessions.is_empty() && v1_order.is_empty());
        assert_eq!(v1_legacy.entries(false).len(), 1);
        assert_eq!(v1_legacy.entries(true).len(), 1);

        // 5. Budget pressure evicts the least recently used session, sparing the written one.
        // Two entry-capped (1 MiB) legacy fills exhaust the 2 MiB normal budget: a single
        // oversized entry is capped to MAX_ENTRY_BYTES and alone never overflows it (WS-0
        // implementation finding).
        let mut pressured = PromptHistory::load(false);
        pressured.legacy.add(entry(&"L".repeat(MAX_TOTAL_NORMAL_BYTES)), false);
        pressured.legacy.add(entry(&"M".repeat(MAX_TOTAL_NORMAL_BYTES)), false);
        pressured.add(Some("ses_old"), entry("old"), false);
        pressured.add(Some("ses_fresh"), entry("fresh"), false);
        assert!(pressured.entries(Some("ses_old"), false).is_empty());
        assert_eq!(pressured.entries(Some("ses_fresh"), false).len(), 1);
    }
}
```

Requirements inside the test: `TextEdit::new("")` must construct an empty `rune::TextEdit` (already imported at the top of the file); if `TextEdit::new` takes a different constructor in this Rune version, use `Default::default()` for the empty composer and set text via the same API the file already uses — do not add new dependencies.

Verification: `cd packages/desktop && cargo test -p opencode-feature-composer-input e2e_flow` must pass.

## Verification Criteria

1. `cd packages/desktop && cargo test -p opencode-feature-composer-input` — all inline unit tests and the E2E flow test pass (real test runner; WS-0 + WS-2).
2. `cd packages/desktop && cargo test -p opencode-desktop prompt_history` — the byte-accounting test passes (WS-1).
3. `cd packages/desktop && cargo check -p opencode-desktop` — the app crate compiles against the scoped API (all 9 `entries()` call sites updated).
4. `cd packages/desktop && scripts/clippy.sh` — zero clippy diagnostics (`-D warnings`).
5. `cd packages/desktop && scripts/guardrails.sh` — all checks pass except the `arch-check.sh` "zero automated tests" rule, which flags the deliberate inline `#[cfg(test)]` modules (documented deviation, accepted for this fork).
6. Runtime: build and run the app (`cargo run -p opencode-desktop -- --live`), send a prompt in session A and session B, confirm ↑ in A recalls only A's prompts and ↑ in a fresh session recalls nothing; confirm the pre-change global history no longer surfaces.
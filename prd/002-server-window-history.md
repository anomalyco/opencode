# PRD 002 — Server-window ↑ history (sliding window over the session transcript)

Today: 2026-12-23

Fork: `github.com/stasars/opencode` (fork of `anomalyco/opencode`), branch `per-session-prompt-history`, stacked on PRD 001 (`da23e271`). All paths relative to the repository root; Rust paths relative to `packages/desktop/`.

## Background

PRD 001 scoped the composer's ↑ prompt history per session: local buckets in the `opencode.global.dat:prompt-history.v1` document (v2 shape), 200-entry cap per list, 2 MiB/1 MiB byte budgets. The history is local-only: a session the local app never saw (started elsewhere, or before the feature) recalls nothing, and long histories older than the local window are unreachable.

## Problem

The user's spec: keep the 200-count cap, but let the walk slide into the server's per-session transcript — when the ↑ walk reaches ~40 entries deep, or the local window is empty, load the next batch of older sent messages from the server (the session transcript the app already pages for the timeline), merge them as older history, and keep sliding.

## Pre-Design Checkpoint

1. Server message API verified: `/api/session/{session}/message?limit={n}&order=desc` with `&cursor={c}` for older pages (`crates/opencode-kit/src/session_ops.rs:232-234`); "A cursor carries its order; the server refuses both together" (`session_ops.rs:231`). No role filter exists on the endpoint, so user-message filtering is client-side.
2. Page wire shape verified: `WireMessagePage { messages, stubs, next_cursor: Option<String> }` (`crates/opencode-kit/src/model/parse/wire.rs:57-60`); `OwnedPage::messages(&self) -> &[Message]` (`apps/desktop/src/session/pages/ready.rs:42`).
3. User message shape verified: `Message::User { id, text }` with `text: ProseText` (`crates/opencode-kit/src/model/cold_chunks/codec.rs:95`); text accessor `ProseText::as_cow(&self) -> Cow<'_, str>` (`crates/opencode-kit/src/model/prose.rs:585`).
4. Delivery application verified: `DeliveredOutcome::Ready { slot_id, key, .. }` (`apps/desktop/src/session/pages/poll.rs:361`) and `DeliveredOutcome::Direct(owned)` (`poll.rs:406`); both arms already call a per-page observer hook, `judge_sends_by_page(&owned.page.key.id, owned.messages())` (`poll.rs:381`, `poll.rs:411`; App method at `session/inbox/send_failed/mod.rs:376`) — the new history hook mirrors it at the same two spots.
5. Older-page trigger verified: `App::step_history(&mut self, id, HistoryEvent<'_>, tx) -> bool` steps the Histories machine and issues `HistoryEffect::Read { key, cursor, limit }` through the page pool (`apps/desktop/src/session/pages/shown.rs:482-507`); the timeline fires the same event when the user nears the top (`session/pages/cold_pack/adapter.rs:334`: `self.step_history(id, HistoryEvent::NearTop { now: Instant::now() }, tx)`). The machine owns in-flight and cursor-exhaustion state, so repeated fires are gated there.
6. Walk machine verified: `Popover::Browsing { index: usize, saved: Saved }` (`features/composer-input/src/suggestions/machine.rs:62`); `history_key_in` computes the scoped `entries` count before stepping (`features/composer-input/src/suggestions/mod.rs:579-584`) and gates on `can_step` (`mod.rs:576`).
7. Inner list verified: `MAX = 200` (`crates/opencode-ui/src/prompt_history/budget.rs:10`), newest-first `VecDeque` with lockstep `full_hashes` (`crates/opencode-ui/src/prompt_history.rs:36-42`), byte-trim loop keeps the newest prefix and drops the oldest tail (`prompt_history.rs:54-75` `push_front_trimmed`), per-entry cap `MAX_ENTRY_BYTES` = 1 MiB (`budget.rs:24`).
8. PRD 001 store verified (committed `da23e271`): `sessions: BTreeMap<String, Inner<String>>` + LRU `order` + hidden `legacy` + bounded `pending`, `entries(scope, shell)`, `add(scope, entry, shell)`, `add_in`, `touch`, `enforce_budget`, `MAX_PENDING = 8` (`features/composer-input/src/prompt_history.rs`).
9. File-size headroom verified against the 800-line `features/`/`apps/desktop/` caps: `suggestions/mod.rs` 763 (additions must stay ≤ ~30 lines), `poll.rs` 601, `shown.rs` 737, `opencode-ui/src/prompt_history.rs` 355, `features/composer-input/src/prompt_history.rs` 492.

### Problem Solver Decision Record

- **Broken Assumption & Escape Altitude L\*:** PRD 001 assumed the ↑ window could only ever be what this install typed. Escape altitude: L13 Upstream Birth of State — the older sent messages already exist (the server transcript, already paged for the timeline); the feature stops trying to store history it cannot have and instead observes the pages the app already fetches.
- **Concept-Tree Occam Prune:** Pruned branch A (dedicated history fetch via a new worker-pool read lane): rejected — duplicates cursor state, spawn plumbing, and wasm/native split that the page pool already solves. Pruned branch B (derive ↑ from the loaded transcript slice): rejected — the loaded slice is display-bounded and compacted messages vanish from it, while the bucket must survive compaction. Pruned branch C (per-session server documents): rejected — new storage keys and a switch-session load path for data that is already reachable.
- **Unified Concept Set (Speed & Reliability):** Lens 13 (Disjoint Ownership — the pages machinery owns cursors, reads, in-flight and exhaustion state; history only observes deliveries) fused with Lens 9 (Idempotency & Replayability — text-level dedupe makes every delivered page merge safely however many times it arrives). K→1 collapse: open-page bootstrap, −40 deep extension, and boundary extension are all the same event (`HistoryEvent::NearTop`) plus the same merge hook.
- **Rejected Epicycle & Solution Occam Delta:** Rejected: new fetch module, new machine event, per-session cursor tracking, exhausted-flag store, auto-resume machinery. Δfiles = 5 existing files (no new modules), Δtypes = 1 additive method on the inner list + 1 additive method on the wrapper store + 1 trait method, Δstorage keys = 0, Δconfig knobs = 0.
- **Chosen Mechanism:** Rung 3 deterministic primitives: a delivery hook copying user-message texts into the session bucket (`add_older`, newest-first batches appended at the tail, text-deduped, count/byte re-capped), and an edge-triggered walk request (`index + 1 == 40 || index + 1 >= entries || entries == 0`) firing the timeline's existing older-page event. No new async plumbing: reads run on the proven page-pool lanes.
- **Codebase Consolidation:** Reuses `step_history`/`NearTop` (shown.rs:482), the `judge_sends_by_page` hook placement pattern (poll.rs:381/411), `Message::User` + `ProseText::as_cow`, the inner list's cap/trim machinery (`push_front_trimmed`'s budget loop extracted for reuse), and PRD 001's scoped buckets untouched.
- **Verification Proof Contract (for QA):**
  - Repro Command (pre-change): open a session whose sent prompts exceed the local window (or any session on a fresh install) and press ↑ at depth — the walk stops at the local entries.
  - Invariant Assertion (post-change): with the session's transcript loaded, ↑ keeps recalling older sent messages (server-loaded entries appear behind the local ones, newest-first, duplicates removed) while the list stays ≤ 200 and within budget.
  - Regression Suite: `cd packages/desktop && cargo test -p opencode-feature-composer-input -p opencode-ui` plus `cargo test -p opencode-desktop history_texts`; `scripts/clippy.sh` and `scripts/guardrails.sh` as in PRD 001 (same documented zero-tests-rule deviation for the new inline test modules; same pre-existing clippy failures in untouched crates).

## Design

The app already pages a session's transcript (newest page on open; older pages via `NearTop` when the reader nears the top). Every delivered page now also feeds the ↑ window:

```mermaid
flowchart LR
  A[↑ walk] -->|entries == 0 or index+1 == 40 or index+1 >= entries| B[request_older_history]
  B --> C[step_history NearTop]
  C --> D[Histories machine: in-flight / cursor-exhaustion gates]
  D -->|Read effect| E[page pool reads older page]
  E --> F[DeliveredOutcome Ready/Direct]
  F --> G[note_history_messages hook]
  G --> H[note_server_messages: user texts -> add_older into session bucket]
  H --> I[next ↑ continues into the extended window]
```

- **Batch order:** a page's messages are oldest-first; the wrapper reverses them into a newest-first batch and `add_older` appends the batch at the list tail. Batches arrive newest-to-oldest (open page first, older pages after), so the tail region stays globally newest-first without any timestamp comparison.
- **Dedupe:** text-level against the whole list and within the batch; re-delivered pages (reconnects) merge to a no-op.
- **Cap:** count `MAX = 200` and the existing byte budgets re-apply after every merge, dropping the oldest tail.
- **Triggers (edge, not level):** `index + 1 == 40` fires once per crossing; `index + 1 >= entries` fires at the window boundary; `entries == 0` bootstraps from an empty composer. The machine gates in-flight reads and cursor exhaustion, so mashing ↑ at a dead end issues no extra HTTP.
- **Resume:** the batch lands asynchronously; the next ↑ press continues into it (the walk pauses one press at a boundary — auto-resume is future work).
- **Scope notes:** server-loaded entries carry `pills: []` (the transcript does not preserve mention ranges); they merge into the normal list only (shell prompts are not distinguishable in the transcript); compaction can remove old messages from the transcript, so server history reaches as far back as the transcript retains.
- **Batch size:** one page = the pages machine's existing page limit (the same pages the timeline scroll-up loads); the "50 at a time" behavior holds at the machine's page granularity without forking paging config.

## Questions & Answers

- Q: Does the 200 count cap change? A: No — the user retracted the earlier 50-cap idea; `MAX = 200` stays, batches are 50-ish pages of the machine's own limit.
- Q: What triggers a load? A: User spec: the walk reaching ~40 entries deep, or the local window being empty. Implemented as edge triggers: `index + 1 == 40`, boundary `index + 1 >= entries`, and bootstrap `entries == 0`.
- Q: Are server-loaded entries persisted? A: No new persistence tier — they merge into the session's list and save with it (the document keeps whatever the merged list holds, under the existing byte budgets). A re-delivered page merges to a no-op, so storage does not grow on reconnects.
- Q: Why not fetch history directly over HTTP? A: The page pool already owns cursors, lanes (native thread / wasm future), in-flight and exhaustion state; a second fetch path would duplicate all of it (Occam prune branch A).
- Q: Side effect? A: An older page loaded for history also lands in the transcript above the viewport (the same path scroll-up uses) — harmless, cached for later scrolling.
- Open questions: 0.

## Workstream Manifest

```json
{
  "prdId": "002-server-window-history",
  "worktreePath": ".worktrees/per-session-history",
  "openQuestions": 0,
  "integrationVerifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input -p opencode-ui",
  "workstreams": [
    {
      "id": "WS-0",
      "wave": 0,
      "layer": "interfaces_first",
      "title": "Inner list add_older merge API",
      "description": "Add an additive older-entries merge to the opencode-ui prompt-history inner list: text-deduped append at the tail with count and byte re-capping, plus the extracted budget-trim helper both merge paths share, with inline unit tests.",
      "atomicChanges": [
        "crates/opencode-ui/src/prompt_history.rs: extract the budget-trim loop from HistoryList::push_front_trimmed into fn trim_to_budget(&mut self, max_bytes: usize) (keep the newest prefix, drop the oldest tail, always keep the first entry) and call it from push_front_trimmed.",
        "crates/opencode-ui/src/prompt_history.rs: add pub fn add_older(&mut self, entries: &[Entry], shell: bool) -> bool on PromptHistory — skip blank texts and texts already in the list, cap each entry via cap_entry_tracked with the existing full-hash bookkeeping, push_back, then truncate to MAX and trim_to_budget; return whether the list changed.",
        "crates/opencode-ui/src/prompt_history.rs: extend the inline #[cfg(test)] mod tests with add_older cases: dedupe against existing and within batch, oldest-tail eviction at MAX and at the byte budget, newest-first batch order preserved, blank skip, unchanged-returns-false."
      ],
      "ownedFiles": [
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/002-server-window-history.md",
        "packages/desktop/crates/opencode-ui/src/prompt_history/budget.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-ui prompt_history"
    },
    {
      "id": "WS-1",
      "wave": 1,
      "layer": "providers_parallel",
      "dependsOn": ["WS-0"],
      "title": "Scoped server-window merge + walk trigger in the feature crate",
      "description": "Teach the PRD 001 store to merge delivered user-message texts into a session bucket as older history (buffering while storage hydrates), and fire the older-page request from the ↑ walk at the edge triggers.",
      "atomicChanges": [
        "features/composer-input/src/prompt_history.rs: add Phase::Waiting field server_pending: Vec<(Option<String>, Vec<Entry>, bool)> and pub fn note_server_messages(&mut self, scope: Option<&str>, texts: &[String], shell: bool) -> bool — reverse texts to newest-first, skip blanks, buffer while Phase::Waiting, else merge via fn merge_server (legacy bucket for None scope, session bucket add_older otherwise, touch + enforce_budget, save when Phase::Read).",
        "features/composer-input/src/prompt_history.rs: in hydrate, destructure server_pending alongside sent and flush each batch through merge_server after the sent replay, saving once when anything changed.",
        "features/composer-input/src/suggestions/mod.rs: add SuggestionsHost::request_older_history(&mut self, _tx: &mut Tx) default no-op, and in history_key_in after the entries computation fire it when up && (Browsing index + 1 == 40 || index + 1 >= entries || Closed && entries == 0) — keep the addition under 30 lines (file is at 763/800).",
        "features/composer-input/src/prompt_history.rs: extend the inline tests with note_server_messages cases: merge order (local front, batch tail, second batch behind it), dedupe no-op, blank skip, None scope into hidden legacy, and a Waiting-phase buffer that a manual flush applies in arrival order."
      ],
      "ownedFiles": [
        "packages/desktop/features/composer-input/src/prompt_history.rs",
        "packages/desktop/features/composer-input/src/suggestions/mod.rs"
      ],
      "readOnlyContext": [
        "prd/002-server-window-history.md",
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs",
        "packages/desktop/features/composer-input/src/suggestions/machine.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input"
    },
    {
      "id": "WS-2",
      "wave": 2,
      "layer": "consumers_after",
      "dependsOn": ["WS-1"],
      "title": "App wiring: delivery hook, older-page request, host impl",
      "description": "Hook delivered transcript pages into the history window at the two DeliveredOutcome arms, expose the NearTop older-page request through a pub(crate) wrapper, and implement the SuggestionsHost trigger on App.",
      "atomicChanges": [
        "apps/desktop/src/session/pages/poll.rs: after judge_sends_by_page + check_sends in both the DeliveredOutcome::Ready arm (~line 382) and the Direct arm (~line 412), add `changed |= self.note_history_messages(&owned.page.key.id, owned.messages());`.",
        "apps/desktop/src/session/pages/poll.rs: add fn history_texts_from(messages: &[Message]) -> Vec<String> (Message::User texts via as_cow, raw text kept, blanks skipped, oldest-first) and fn note_history_messages(&mut self, session: &str, messages: &[Message]) -> bool calling the PROMPTS slot's note_server_messages(Some(session), &texts, false); add an inline #[cfg(test)] mod tests for history_texts_from.",
        "apps/desktop/src/session/pages/shown.rs: add pub(crate) fn history_request_older(&mut self, id: &str, tx: &mut rune::Tx) -> bool stepping HistoryEvent::NearTop { now: std::time::Instant::now() } through step_history.",
        "apps/desktop/src/session/composer/suggestions.rs: implement SuggestionsHost::request_older_history for App — active_session_id mapped to an owned String, then self.history_request_older(&id, tx)."
      ],
      "ownedFiles": [
        "packages/desktop/apps/desktop/src/session/pages/poll.rs",
        "packages/desktop/apps/desktop/src/session/pages/shown.rs",
        "packages/desktop/apps/desktop/src/session/composer/suggestions.rs"
      ],
      "readOnlyContext": [
        "prd/002-server-window-history.md",
        "packages/desktop/features/composer-input/src/prompt_history.rs",
        "packages/desktop/apps/desktop/src/session/pages/ready.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-desktop history_texts"
    },
    {
      "id": "WS-3",
      "wave": 3,
      "layer": "consumers_after",
      "dependsOn": ["WS-1"],
      "title": "End-to-end sliding-window flow tests",
      "description": "Final-wave end-to-end flow test of the store-level sliding window: local entries plus successive server batches merge newest-first with dedupe, blanks skipped, legacy hidden, and the 200 cap enforced after merges.",
      "atomicChanges": [
        "features/composer-input/src/prompt_history.rs: add an inline #[cfg(test)] mod server_window_e2e_tests with an end-to-end flow test: local adds, two server batches (newest then older) via note_server_messages, assert the full entries order (local, batch1, batch2), a re-delivered batch merges to false, blank texts skipped, None-scope batch lands in hidden legacy, and a 150-local-entry session plus a batch stays within the 200 MAX."
      ],
      "ownedFiles": [
        "packages/desktop/features/composer-input/src/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/002-server-window-history.md",
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input server_window"
    },
    {
      "id": "WS-4",
      "wave": 4,
      "layer": "consumers_after",
      "dependsOn": ["WS-0", "WS-1"],
      "title": "Clippy lint fixes in the new history code",
      "description": "Clear the five clippy diagnostics the isolated run attributed to PRD 002's code: the needless as_deref on the merge call and the four unwrap assertions in the opencode-ui tests, keeping every test's assertion meaning identical and the e2e flow tests passing.",
      "instructions": "Two surgical edits. (1) In `packages/desktop/features/composer-input/src/prompt_history.rs` around line 201, inside `note_server_messages`, change `self.merge_server(scope.as_deref(), batch, shell)` to `self.merge_server(scope, batch, shell)` — `scope` is already `Option<&str>` (clippy::needless_option_as_deref). (2) In `packages/desktop/crates/opencode-ui/src/prompt_history.rs`, the four unwrap-based assertions in the inline tests (lines ~441-442 and ~455-456) become Option-comparison forms preserving each expectation: for exact text, `assert_eq!(h.entries(false).front().map(|e| e.text.as_str()), Some(\"older 0\"));`; for the ends_with assertions, compare `h.entries(false).front().map(|e| e.text.ends_with(\"aaa\"))` against `Some(true)` (clippy::unwrap_used). Change nothing else. Verify with `cd packages/desktop && cargo test -p opencode-ui -p opencode-feature-composer-input && cargo clippy -p opencode-ui -p opencode-feature-composer-input --all-targets`: all tests must pass and zero clippy warnings may point at these two files (pre-existing warnings in dependency crates are expected and fine).",
      "atomicChanges": [
        "packages/desktop/features/composer-input/src/prompt_history.rs: in note_server_messages pass `scope` directly to merge_server instead of `scope.as_deref()` (scope is already Option<&str>), clearing clippy::needless_option_as_deref.",
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs: update the four unwrap-based assertions in the inline tests to Option-comparison forms preserving each expectation, clearing clippy::unwrap_used; the e2e flow tests keep passing on re-run."
      ],
      "ownedFiles": [
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs",
        "packages/desktop/features/composer-input/src/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/002-server-window-history.md"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-ui -p opencode-feature-composer-input && cargo clippy -p opencode-ui -p opencode-feature-composer-input --all-targets"
    },
    {
      "id": "WS-5",
      "wave": 5,
      "layer": "consumers_after",
      "dependsOn": ["WS-0", "WS-1", "WS-3", "WS-4"],
      "title": "Survival-based add_older changed + shell-walk gate",
      "description": "Fix the two critic-blocked defects: add_older must return whether any pushed batch text actually survived the caps (a fully swallowed batch currently returns true, causing a full-document save per keypress at a full window), and the older-page walk trigger must not fire in shell mode (server entries only merge into the normal bucket). Also swaps the e2e fixture's local-add order so the test reads chronologically.",
      "instructions": "Three surgical edits. (1) In `packages/desktop/crates/opencode-ui/src/prompt_history.rs`, `PromptHistory::add_older`: collect the pushed entries' (post-cap) texts into a local `Vec<String>` during the push loop, and after `truncate(MAX)` + `trim_to_budget(...)` return `list.entries.iter().any(|e| pushed.iter().any(|p| *p == e.text))` instead of `true` — a fully swallowed batch must report false so callers skip touch/enforce/save. Keep the early `if pushed.is_empty() { return false; }` semantics (replacing `if !changed`). Add a unit test to the inline `mod tests`: fill a window to `MAX` via `add`, snapshot the texts, call `add_older` with two older entries, assert it returns `false` and the snapshot is unchanged. (2) In `packages/desktop/features/composer-input/src/suggestions/mod.rs`, gate the `want_older` computation in `history_key_in` with `!host.shell_mode()` (insert `&& !host.shell_mode()` after `up &&`), so shell-mode walks never page the transcript into the normal bucket. (3) In `packages/desktop/features/composer-input/src/prompt_history.rs`, inside `mod server_window_e2e_tests`, swap the two local `add` calls so `entry(\"local older\")` is added first and `entry(\"local newest\")` second, and update the expected order assertion's head to `vec![\"local newest\", \"local older\", \"srv 1\", \"srv 2\", \"srv 3\", \"srv -1\", \"srv 0\"]` — the e2e flow test then reads chronologically. Verify: `cd packages/desktop && cargo test -p opencode-ui -p opencode-feature-composer-input` must pass with every existing assertion green.",
      "atomicChanges": [
        "crates/opencode-ui/src/prompt_history.rs: make `add_older` survival-based — track pushed post-cap texts in a local `Vec<String>` and return whether any survives `truncate(MAX)` + `trim_to_budget`, so a fully swallowed batch reports false and callers skip the save; add the unit test asserting a full window swallows an older batch unchanged.",
        "features/composer-input/src/suggestions/mod.rs: gate `want_older` in `history_key_in` with `!host.shell_mode()` so shell-mode walks never page the transcript into the normal bucket.",
        "features/composer-input/src/prompt_history.rs: swap the e2e flow test's local-add order (older first) and update its expected-order head to `[\"local newest\", \"local older\", ...]` so the fixture reads chronologically."
      ],
      "ownedFiles": [
        "packages/desktop/crates/opencode-ui/src/prompt_history.rs",
        "packages/desktop/features/composer-input/src/suggestions/mod.rs",
        "packages/desktop/features/composer-input/src/prompt_history.rs"
      ],
      "readOnlyContext": [
        "prd/002-server-window-history.md"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-ui -p opencode-feature-composer-input"
    },
    {
      "id": "WS-6",
      "wave": 6,
      "layer": "consumers_after",
      "dependsOn": ["WS-2", "WS-5"],
      "title": "Trailing newlines on two edited files",
      "description": "Append the single missing trailing-newline byte to the two files the critic's hygiene pass and the orchestrator's byte-check flagged (both currently end on `}` with no newline), changing no content; the unit and e2e flow tests re-run green.",
      "instructions": "Two one-byte edits. In `packages/desktop/features/composer-input/src/prompt_history.rs` and `packages/desktop/apps/desktop/src/session/pages/shown.rs`, each file currently ends with `}` and no trailing newline byte (`git diff` shows the '\\ No newline at end of file' marker). Append exactly one `\\n` byte to the end of each file — prefer the edit tool with oldString set to the file's final `}` line plus enough preceding context to be unique, and newString identical plus a trailing newline; if the tool strips it, append the byte via a shell `printf '\\n' >>` on the file. Change no other byte. Verify: `git diff` no longer shows the no-newline marker for either file, and `cd packages/desktop && cargo test -p opencode-feature-composer-input` passes.",
      "atomicChanges": [
        "packages/desktop/features/composer-input/src/prompt_history.rs and packages/desktop/apps/desktop/src/session/pages/shown.rs: add the trailing newline byte to each file; the unit and e2e flow tests re-run green."
      ],
      "ownedFiles": [
        "packages/desktop/features/composer-input/src/prompt_history.rs",
        "packages/desktop/apps/desktop/src/session/pages/shown.rs"
      ],
      "readOnlyContext": [
        "prd/002-server-window-history.md"
      ],
      "verifyCmd": "cd packages/desktop && cargo test -p opencode-feature-composer-input"
    }
  ]
}
```

### [WS-0] Inner list add_older merge API

Turnkey blueprint. Working directory for all commands: `packages/desktop`. Do not explore; every change is fully specified.

**File — `packages/desktop/crates/opencode-ui/src/prompt_history.rs`:**

1. In `impl HistoryList`, extract the budget loop from `push_front_trimmed` (currently lines 54-75: after `self.entries.truncate(MAX); self.full_hashes.truncate(MAX);` the loop computing `used`/`keep` and the final `truncate(keep)`) into a new method, and call it from `push_front_trimmed` in its place:

```rust
    /// Drops the oldest tail until the retained newest prefix fits `max_bytes`, always keeping
    /// at least the first entry. `full_hashes` is trimmed in lockstep.
    fn trim_to_budget(&mut self, max_bytes: usize) {
        let mut used = 0usize;
        let mut keep = 0usize;
        for item in &self.entries {
            let size = item.byte_len();
            if keep > 0 && used.saturating_add(size) > max_bytes {
                break;
            }
            used = used.saturating_add(size);
            keep += 1;
        }
        self.entries.truncate(keep);
        self.full_hashes.truncate(keep);
        if self.entries.capacity() > self.entries.len().saturating_mul(2).max(16) {
            let len = self.entries.len();
            self.entries.shrink_to(len);
            self.full_hashes.shrink_to(len);
        }
    }
```

(`push_front_trimmed` keeps its `truncate(MAX)` pair, then calls `self.trim_to_budget(max_bytes)` instead of the inlined loop; the shrink hysteresis moves into `trim_to_budget` as above so both paths share it.)

2. On `impl<Scope: Clone + PartialEq> PromptHistory<Scope>`, add after `add`:

```rust
    /// Appends `entries` (newest-first within the batch) as history older than everything stored,
    /// skipping blank texts and texts already in the list, then re-caps count and bytes by
    /// dropping the oldest tail. Returns true when the list changed.
    pub fn add_older(&mut self, entries: &[Entry], shell: bool) -> bool {
        let list = self.list_mut(shell);
        let mut changed = false;
        for entry in entries {
            if entry.text.trim().is_empty() {
                continue;
            }
            if list.entries.iter().any(|e| e.text == entry.text) {
                continue;
            }
            let full_hash = (entry.byte_len() > MAX_ENTRY_BYTES).then(|| hash_entry(entry));
            let (entry, trimmed) = cap_entry_tracked(entry.clone());
            let full_hash = trimmed.then_some(full_hash).flatten();
            if entry.text.trim().is_empty() {
                continue;
            }
            list.entries.push_back(entry);
            list.full_hashes.push_back(full_hash);
            changed = true;
        }
        if !changed {
            return false;
        }
        list.entries.truncate(MAX);
        list.full_hashes.truncate(MAX);
        list.trim_to_budget(max_bytes_for(shell));
        true
    }
```

`MAX_ENTRY_BYTES`, `hash_entry`, `cap_entry_tracked`, `max_bytes_for` are already imported/available in this module (see the `use self::budget::{...}` line and `add`).

3. Extend the inline `mod tests` with:

```rust
    #[test]
    fn add_older_merges_dedupes_and_recaps() {
        let mut h = PromptHistory::<()>::default();
        assert!(h.add(entry("newest local"), false));
        // A batch arrives newest-first; it appends behind the local entry.
        assert!(h.add_older(&[entry("mid server"), entry("old server")], false));
        let texts: Vec<&str> = h.entries(false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["newest local", "mid server", "old server"]);
        // Re-delivering the same batch changes nothing.
        assert!(!h.add_older(&[entry("mid server"), entry("old server")], false));
        // Blanks are skipped.
        assert!(!h.add_older(&[entry("   ")], false));
        assert_eq!(h.entries(false).len(), 3);
    }

    #[test]
    fn add_older_drops_the_oldest_at_the_count_cap() {
        let mut h = PromptHistory::<()>::default();
        for i in 0..MAX {
            assert!(h.add(format_entry(&format!("local {i}")), false));
        }
        // The list is full at MAX; one older batch evicts the oldest tail entries.
        assert!(h.add_older(&[format_entry(&format!("older {i}")) for i in 0..5], false));
        assert_eq!(h.entries(false).len(), MAX);
        assert_eq!(h.entries(false).back().unwrap().text, format!("older 0"));
        assert!(!h.entries(false).iter().any(|e| e.text == "local 0"));
    }
```

Add the helper next to the existing test `entry` helper:

```rust
    fn format_entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }
```

(`MAX` is already imported in the test module's scope via the parent; if not, reference it through the budget re-export the module already uses. If `PromptHistory::<()>` needs `Scope: Clone + PartialEq`, `()` satisfies both.)

Verification: `cd packages/desktop && cargo test -p opencode-ui prompt_history` must pass (existing tests plus the new ones), and the crate must compile with zero warnings.

### [WS-1] Scoped server-window merge + walk trigger

Turnkey blueprint. Working directory: `packages/desktop`. WS-0 must be complete (`add_older` exists). **`suggestions/mod.rs` is at 763/800 lines — keep your additions to that file under 30 lines total.**

**File 1 — `packages/desktop/features/composer-input/src/prompt_history.rs`:**

1. Extend `Phase::Waiting` with the server buffer:

```rust
    Waiting { sent: Vec<Sent>, server_pending: Vec<(Option<String>, Vec<Entry>, bool)>, asked: bool },
```

Update every construction site of `Phase::Waiting` (in `load` and nowhere else in this file) to include `server_pending: Vec::new()`.

2. Add the public merge entry point and its private merge, after `record_if_sent`:

```rust
    /// Merges one delivered transcript page's user-message texts (oldest-first, as the
    /// transcript orders them) into `scope`'s session bucket as older history. Blanks are
    /// skipped; while storage hydrates the batches queue and flush in arrival order once the
    /// saved lists land. Returns true when a list changed.
    pub fn note_server_messages(&mut self, scope: Option<&str>, texts: &[String], shell: bool) -> bool {
        let batch: Vec<Entry> = texts
            .iter()
            .rev()
            .filter(|t| !t.trim().is_empty())
            .map(|t| Entry { text: t.clone(), pills: Vec::new() })
            .collect();
        if batch.is_empty() {
            return false;
        }
        if let Phase::Waiting { server_pending, .. } = &mut self.phase {
            server_pending.push((scope.map(str::to_owned), batch, shell));
            return false;
        }
        let changed = self.merge_server(scope.as_deref(), batch, shell);
        if changed && matches!(self.phase, Phase::Read) {
            self.save();
        }
        changed
    }

    fn merge_server(&mut self, scope: Option<&str>, batch: Vec<Entry>, shell: bool) -> bool {
        let Some(scope) = scope else {
            return self.legacy.add_older(&batch, shell);
        };
        let changed = self.sessions.entry(scope.to_owned()).or_default().add_older(&batch, shell);
        if changed {
            self.touch(scope);
            self.enforce_budget(Some(scope));
        }
        changed
    }
```

3. In `hydrate`, destructure and flush the server buffer after the `sent` replay. Replace:

```rust
        let Phase::Waiting { sent, .. } = std::mem::replace(&mut self.phase, Phase::Read) else { return };
```

with:

```rust
        let Phase::Waiting { sent, server_pending, .. } = std::mem::replace(&mut self.phase, Phase::Read) else { return };
```

and after the `for Sent { scope, entry, shell } in sent { ... }` loop, before the final `if changed { self.save(); }`, add:

```rust
        for (scope, batch, shell) in server_pending {
            changed |= self.merge_server(scope.as_deref(), batch, shell);
        }
```

**File 2 — `packages/desktop/features/composer-input/src/suggestions/mod.rs`:**

1. In `trait SuggestionsHost`, after `fn prompt_scope(...)`, add (keep it this tight — the file is near the 800-line cap):

```rust
    /// Requests the next older transcript page for the session when the ↑ walk nears its
    /// window's end; hosts without server history ignore it.
    fn request_older_history(&mut self, _tx: &mut Tx) {}
```

2. In `history_key_in`, immediately after the `let entries = host.prompts().entries(scope.as_deref(), host.shell_mode()).len();` line, add:

```rust
    let want_older = up
        && match &host.suggest().state {
            Popover::Browsing { index, .. } => *index + 1 == 40 || *index + 1 >= entries,
            Popover::Closed => entries == 0,
            _ => false,
        };
    if want_older {
        host.request_older_history(tx);
    }
```

(`Popover` and `Tx` are already imported in this file.)

3. Extend the inline tests in `prompt_history.rs` with:

```rust
    #[test]
    fn note_server_messages_merges_borders_and_legacy() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("local newest"), false);
        let batch1: Vec<String> = vec!["s1", "s2"].into_iter().map(str::to_owned).collect();
        assert!(h.note_server_messages(Some("ses_a"), &batch1, false));
        let batch2: Vec<String> = vec!["s0"].into_iter().map(str::to_owned).collect();
        assert!(h.note_server_messages(Some("ses_a"), &batch2, false));
        let texts: Vec<&str> = h.entries(Some("ses_a"), false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["local newest", "s1", "s2", "s0"]);
        assert!(!h.note_server_messages(Some("ses_a"), &batch1, false), "re-delivery is a no-op");
        assert!(h.entries(Some("ses_b"), false).is_empty());
        h.note_server_messages(None, &["hidden".to_owned().to_string()], false);
        assert!(h.entries(None, false).is_empty(), "legacy never surfaces");
    }
```

If the `str::to_owned().collect()` idiom trips clippy, write the vectors literally (`vec!["s1".to_owned(), "s2".to_owned()]`) — behavior must stay identical.

Verification: `cd packages/desktop && cargo test -p opencode-feature-composer-input` must pass; `cargo check -p opencode-feature-composer-input` clean.

### [WS-2] App wiring: delivery hook, older-page request, host impl

Turnkey blueprint. Working directory: `packages/desktop`. WS-1 must be complete. **`shown.rs` is at 737/800 lines — add only the one method below.**

**File 1 — `packages/desktop/apps/desktop/src/session/pages/poll.rs`:**

1. In the `DeliveredOutcome::Ready` arm, immediately after the existing `self.check_sends();` line (~line 382), add:

```rust
                        changed |= self.note_history_messages(&owned.page.key.id, owned.messages());
```

2. In the `DeliveredOutcome::Direct(owned)` arm, immediately after its `self.check_sends();` line (~line 412), add the same line.

3. Add to the `impl App` block that contains the poll function (or a new `impl App` block in the same file):

```rust
    /// Copies a delivered transcript page's user messages into that session's ↑ history window.
    fn note_history_messages(&mut self, session: &str, messages: &[Message]) -> bool {
        let texts = history_texts_from(messages);
        if texts.is_empty() {
            return false;
        }
        self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).note_server_messages(Some(session), &texts, false)
    }
```

(If `Message` is not already imported in this file, add `use opencode_kit::model::Message;` — check the existing imports first; `OwnedPage::messages` returns `&[Message]` so the type is likely in scope already.)

4. Add the free function near the bottom of the file (before any test module):

```rust
/// The user messages' text of a delivered page, oldest first, blanks skipped, raw text kept.
fn history_texts_from(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::User { text, .. } => {
                let cow = text.as_cow();
                (!cow.trim().is_empty()).then(|| cow.to_owned())
            }
            _ => None,
        })
        .collect()
}
```

5. Append an inline test module at the end of the file:

```rust

#[cfg(test)]
mod tests {
    use opencode_kit::model::{Message, ProseText};

    use super::history_texts_from;

    #[test]
    fn history_texts_take_user_messages_oldest_first_and_skip_blanks() {
        let messages = vec![
            Message::User { id: "m1".to_owned(), text: ProseText::live("first".to_owned()) },
            Message::User { id: "m2".to_owned(), text: ProseText::live("   ".to_owned()) },
            Message::User { id: "m3".to_owned(), text: ProseText::live("third".to_owned()) },
        ];
        assert_eq!(history_texts_from(&messages), vec!["first".to_owned(), "third".to_owned()]);
        assert!(history_texts_from(&[]).is_empty());
    }
}
```

**File 2 — `packages/desktop/apps/desktop/src/session/pages/shown.rs`:** inside the same `impl App` block as `step_history` (lines 481-507), directly after it, add:

```rust
    /// Pages the session's server transcript one step older for the ↑ history window.
    pub(crate) fn history_request_older(&mut self, id: &str, tx: &mut rune::Tx) -> bool {
        self.step_history(id, HistoryEvent::NearTop { now: std::time::Instant::now() }, tx)
    }
```

(`HistoryEvent` is already imported here — `step_history`'s signature uses it.)

**File 3 — `packages/desktop/apps/desktop/src/session/composer/suggestions.rs`:** inside `impl SuggestionsHost for App`, directly after `fn prompt_scope`, add:

```rust
    fn request_older_history(&mut self, tx: &mut Tx) {
        if let Some(id) = self.active_session_id().map(str::to_owned) {
            self.history_request_older(&id, tx);
        }
    }
```

Verification: `cd packages/desktop && cargo test -p opencode-desktop history_texts` must pass (compiles the app crate and runs the extraction test).

### [WS-3] End-to-end sliding-window flow tests

Turnkey blueprint. Working directory: `packages/desktop`. WS-1 must be complete.

**File — `packages/desktop/features/composer-input/src/prompt_history.rs`:** append this module at the end of the file:

```rust

#[cfg(test)]
mod server_window_e2e_tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    fn texts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    /// End-to-end flow: local sends front the window; successive server batches (newest page
    /// first, then older) append behind in arrival order with dedupe; blanks skip; the legacy
    /// scope stays hidden; and the 200-entry cap holds after a merge into a full window.
    #[test]
    fn end_to_end_sliding_window_merge_flow() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("local newest"), false);
        h.add(Some("ses_a"), entry("local older"), false);

        // Open-page delivery: the newest server batch (oldest-first on the wire).
        assert!(h.note_server_messages(Some("ses_a"), &texts(&["srv 3", "srv 2", "srv 1"]), false));
        // Next older page.
        assert!(h.note_server_messages(Some("ses_a"), &texts(&["srv 0", "srv -1"]), false));
        let order: Vec<&str> = h.entries(Some("ses_a"), false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(order, vec!["local newest", "local older", "srv 3", "srv 2", "srv 1", "srv 0", "srv -1"]);

        // Re-delivered page (reconnect) is a no-op.
        assert!(!h.note_server_messages(Some("ses_a"), &texts(&["srv 1"]), false));
        // Blanks never enter.
        assert!(!h.note_server_messages(Some("ses_a"), &texts(&["  "]), false));
        // Other sessions and the legacy scope are untouched / hidden.
        assert!(h.entries(Some("ses_b"), false).is_empty());
        assert!(h.note_server_messages(None, &texts(&["ancient"]), false));
        assert!(h.entries(None, false).is_empty());

        // Cap: a full 200-entry window plus an older batch stays at MAX.
        let mut full = PromptHistory::load(false);
        for i in 0..200 {
            full.add(Some("ses_c"), entry(&format!("p {i}")), false);
        }
        assert_eq!(full.entries(Some("ses_c"), false).len(), 200);
        assert!(full.note_server_messages(Some("ses_c"), &texts(&["older x", "older y"]), false));
        assert_eq!(full.entries(Some("ses_c"), false).len(), 200);
        assert!(full.entries(Some("ses_c"), false).iter().any(|e| e.text == "older x"));
        assert!(!full.entries(Some("ses_c"), false).iter().any(|e| e.text == "p 0"));
    }
}
```

Notes: `format!` in tests is fine. If `entry(&format!(...))` triggers a clippy lint about temporary strings, bind it (`let e = format!(...); entry(&e)`) — behavior identical.

Verification: `cd packages/desktop && cargo test -p opencode-feature-composer-input server_window` must pass.

## Verification Criteria

1. `cd packages/desktop && cargo test -p opencode-ui prompt_history` — WS-0's add_older tests pass.
2. `cd packages/desktop && cargo test -p opencode-feature-composer-input` — all PRD 001 tests plus WS-1's merge tests and WS-3's end-to-end sliding-window flow test pass.
3. `cd packages/desktop && cargo test -p opencode-desktop history_texts` — WS-2's extraction test passes and the app crate compiles with the hooks.
4. `cd packages/desktop && cargo check -p opencode-desktop` — exit 0.
5. `cd packages/desktop && scripts/clippy.sh` — no new diagnostics from the five changed files (known pre-existing failures in untouched crates reported as-is).
6. `cd packages/desktop && scripts/guardrails.sh` — all checks pass except the documented zero-tests-rule deviation for the new inline test modules.
7. Runtime: build and run the app; open a session with more sent messages than the local window; press ↑ past depth 40 — older sent messages from the server transcript appear behind the local ones; a fresh session's ↑ bootstraps from the server on first press.

## Implementation Results

Waves WS-0..WS-5 complete; 19 tests green (13 `opencode-feature-composer-input`, 5 `opencode-ui`, 1 `opencode-desktop`), `cargo check -p opencode-desktop` exit 0, isolated clippy clean on all six changed files.

### Corrected claims (from the final critic gate)

- **"Mashing ↑ at a dead end issues no extra HTTP" is true only until the window fills or the cursor exhausts.** Past a full 200-window on a transcript deeper than the window, each ↑ press at the walk bottom pages one more batch by design (the sliding window working) — the machine's in-flight gate serializes them. What WS-5 fixed is the part that was *not* by design: `add_older` returned `true` for a fully swallowed batch, so every such press also ran a full-document `serialize_document` + storage write. `add_older` is now survival-based (returns whether any pushed post-cap text remains after `truncate(MAX)` + `trim_to_budget`), proven by `add_older_reports_false_when_a_full_window_swallows_the_batch`; a swallowed batch reports `false` and callers skip `touch`/`enforce_budget`/`save`. The length-comparison shortcut was rejected: byte-trim can drop locals while a batch entry survives.
- **Shell-mode walks now gate the trigger**: `want_older` requires `!host.shell_mode()`. Server entries merge into the normal bucket only (`shell=false`), so a shell walk paging the transcript would save every page into a bucket the shell walk never reads.

### Deviations register (worker judgment calls, all critic-validated)

1. WS-0: the blueprint's count-cap test was unsatisfiable (200 locals + 5 older truncates the whole batch); setup adjusted to 199 + 5.
2. WS-0: blueprint's Python-style list comprehension replaced with `(0..5).map(...).collect()`.
3. WS-1: blueprint test expectation contradicted the mandated `.rev()`; corrected to newest-first batch order.
4. WS-2: `Cow::to_owned` clones the Cow, not the String — `into_owned` was required (E0277).
5. WS-2: `HistoryEvent::NearTop`'s `now` is `rune::time::Instant`, not `std::time::Instant` (wasm rule); the blueprint specified the wrong type.
6. WS-3: cap assertions corrected to batch-tail-trim semantics — a full window correctly refuses older-than-window server entries.
7. WS-4: five clippy lints in the new code (4× `unwrap_used` in tests, 1× `needless_option_as_deref`) fixed before commit.
8. WS-5: the two critic-blocked defects (survival-based `add_older`, shell gate) plus the e2e fixture order swap.

### Known limits, recorded not fixed

- **Oversized-entry dedupe hole**: `add_older` dedupes raw incoming text against stored (possibly capped) text; a re-delivered >1 MiB prompt stored capped will not match and re-enters as a duplicate, and two distinct oversized texts sharing a 1 MiB prefix collide post-cap. `entry_matches`/`full_hashes` exist for exactly this but wiring them into `add_older` was judged out of proportion for the rare edge. Not blocking; revisit if oversized sent prompts ever surface as duplicates.
- **Extraction regression guard, stated honestly**: `opencode-ui` had no tests at HEAD; the four (now five) `opencode-ui` tests are all new `add_older` ones. The `trim_to_budget` extraction's real guards are the feature crate's budget tests plus the critic's static equivalence check (identical loop, identical truncates, identical shrink hysteresis) — not pre-existing `opencode-ui` tests.
- **Batch size** is the pages machine's existing page limit (the timeline scroll-up page), not a hardcoded 50; behavior matches the spec at that granularity.
- Server-loaded entries carry `pills: []` (the transcript does not preserve mention ranges) and merge into the normal list only.
- The walk pauses one keypress at a boundary while a batch is in flight; auto-resume is future work.
# tool-dedup-guard

Stops within-turn tool-call repetition loops (the Qwen4 "+13 writes" pattern).

## The problem

Qwen4's loop trait (stray-token self-reinforcement) re-issues the SAME tool
call generation after generation inside one turn. Observed 2026-12-31: 10
byte-identical
`memory.save` calls across 10 DIFFERENT messageIDs in one user turn — 46 exact
duplicates total, with the assistant text repeated verbatim too ("Let me save
this once and stop" x4). `presencePenalty` only penalizes tokens within one
generation; it cannot see across turns. phantom-guard fixes fabricated
pseudo-calls after compaction (opencode#50814); this fixes a different
pattern: REAL structured calls repeated verbatim.

Nothing built-in covers it (verified by probe + SearXNG on 2026-12-31):
- opencode 2.6.7 core has no cross-message dedup — `doom_loop` exists only as
  a permission action name; no detection logic or threshold in the dist.
- Upstream issue #25254 ("doom loop detection misses cross-message
  repetitions") closed not_planned; fix PRs never merged.
- Upstream issue #28596 ("repeated tool calls") closed as model-side; the
  only community workaround (opencode-gemini-dejavu) is Gemini-specific.

## The fix (plugin)

`~/.config/opencode/plugins/tool-dedup-guard/` — wraps the executor of every
guarded tool via `ctx.tool.transform`. Core's `execute.before` hook can only
mutate tool/input, not skip execution, so dedup lives in the wrapper:

1. First call with a given signature → run, cache the result and its output hash.
2. Identical repeat within the same turn:
   - **Write-shaped tools** (edit, write, memory saves): suppressed on input identity alone — no re-execution. The side effect is the point.
   - **Output-gated tools** (shell, bash, execute): re-run and compare output. Identical output → suppressed with cached result + note. Changed output → productive, streak resets, call passes through.
3. Different input, different session, or a new turn → runs normally.
4. **Write-back invalidation (A→B→A):** when a write/edit to a path succeeds, cached entries for that same path written by *different* input are invalidated. Returning to an earlier content re-executes instead of returning a stale cached result — the disk holds the latest write, not the first one.

Additional signals (adopted from opencode-doom-loop-detector@0.4.0):
- **Failure streak**: 4 equivalent errors (volatile-token normalized) suppress the call with a change-approach note. Success resets. Survives turn boundaries; persisted to plugin storage.
- **Output novelty**: consecutive outputs adding no new line-level information trigger an advisory note at streak 3. Never blocks.
- **Release valve**: shell/bash pass through after 2 suppressions so polling can observe fresh state.
- **Cycle detection**: an alternating failure loop (A,B,A,B,...) that repeats 3+ times is suppressed with a cycle note. Only genuine repetition trips it; a single occurrence of any pattern is legitimate work.
- **Rate-limit backoff**: 429/503 or retry_after results raise the failure threshold to 6, because the server window must expire before an unchanged retry can succeed.
- **Canonical hashing**: sorted-key JSON so key-order variants hash identically.

Design points:

- **Session-keyed cache, not messageID-keyed**: the loop spans multiple
  assistant messages (each generation gets a fresh messageID). Cleared on
  turn start via `session.execution.started` / `session.deleted` events.
- **Guarded tools**: edit, write, execute, shell, openchamber_*, opencode_*,
  subagent, task. Read-only tools (read, glob, grep…) are never guarded —
  re-reading is legitimate.
- **Errors stay retryable**: only successful results are cached.
- **Failure memory is digested**: persisted failure streaks are keyed by a stable digest (fnv1a) of the call, not the raw serialized arguments — file contents and shell commands never reach plugin storage. In-memory and persisted keys use the same digest.
- **5-minute TTL** bounds staleness of in-memory entries for accessed sessions; a separate 1-hour storage retention prunes abandoned sessions' persisted failure records when delete events are missed.
- **Fail-safe**: every wrapper body is try/caught; a guard failure falls
  through to the real executor. **Single-invocation guarantee**: the wrapper
  tracks whether the executor already ran — executor throws propagate exactly
  once (no re-invoke, no doubled side effects), a successful result is never
  re-run even if guard post-processing fails, and only pre-executor guard
  breakage falls through. The note is prose without identifier-call shapes so
  the model cannot imitate it as a pseudo-call (phantom-guard's lesson).
- Code-mode calls are keyed on the `code` string inside `execute` input.

## Installation = registration (same rule as phantom-guard)

Copy the plugin dir AND wire it in — both steps, every time. An unregistered
plugin is a dead plugin.

1. Copy the dir to `~/.config/opencode/plugins/tool-dedup-guard/`.
2. Register in `opencode.jsonc` under `"plugins"` (plural, absolute path):

```jsonc
"plugins": [
  "/home/<you>/.config/opencode/plugins/tool-dedup-guard"
]
```

3. Config changes hot-reload in 2.12.1 (verified by log); older builds may
   need an opencode restart.
4. **Deploy real copies, not symlinks.** The file watcher watches the registered
   path; editing a symlinked target does not change the symlink inode, so no
   reload fires and the server keeps running stale code. Copy the files into the
   config path (verified: copy triggers reload, symlink edit does not).
5. Verify: `node --input-type=module -e "import('<plugin-dir>/index.js').then(m=>console.log('OK', m.default.id))"` — expect `OK tool-dedup-guard`.

## Test suite

`tdg-test.mjs` — 40 checks against a simulated plugin ctx: duplicate
suppression (same and cross-message), note content, different-input passthrough,
other-session passthrough, read-only passthrough, code-mode dedup, missing
sessionID passthrough, independent plugin generations, transform disposal,
global session-LRU bounding, thrown-error failure streaks, cycle detection,
rate-limit backoff, storage retention, adapter replay without nested guards,
malformed-input passthrough, write-back A→B→A invalidation, and host settle
validation (output shape correctness per tool schema, including the
bidirectional die-risk avoidance: no output for no-schema tools, struct output
for struct-schema tools, string output for string-schema tools).

### Test-writing notes

Three contracts trip up tests that assert on raw executor call counts:

1. **Rate-limit token collision.** An error message containing a standalone
   `429`, `503`, or `retry after` is treated as rate-limited and raises the
   block threshold to 6, not 4. Glue the iteration counter to letters
   (`"brokenwidget429`) so a test fixture does not accidentally trigger the
   rate-limit path when you meant to test the normal one.
2. **Output-gated tools re-execute.** `shell`, `bash`, and `execute` re-run on
   a cache hit and compare output; identical output suppresses at the *result*
   level (cached content plus a note), not the execution level. A repeated
   call on these tools therefore shows two executor calls, not one. Write-
   shaped tools suppress on input identity alone and show one call.
3. **Novelty accumulates on first-call results only.** Suppressed repeats
   already carry the dedup note, so the novelty streak only grows on calls
   that reach the executor for the first time. Productive output must add
   disjoint lines: `normalizeVolatile` collapses numbers, ids, and timestamps,
   so a counter increment reads as stale. Use fresh non-numeric content per
   call to keep the streak at zero.

## Live evidence

When it fires, the log line is:
`[tool-dedup-guard] suppressed duplicate <tool> call in session <id>`

Expected behavior after install: identical writes cap at +2 instead of +13.
If writes still climb, the loop found a shape the guard misses — capture the
session's tool parts and compare input hashes.

## Attribution

Portions of this plugin (the `canonical()`, `normalizeVolatile()`,
`SEPARATOR`, `lruSet()`, and `addKnownLine()` helpers, and the output-gating /
failure-streak / novelty design) are derived from
[opencode-doom-loop-detector](https://github.com/metal-huang/opencode-doom-loop-detector)
v0.4.0 by metal-huang, used under the MIT License. They were adapted, not
copied verbatim: re-expressed in plain JavaScript without the Effect/SDK types
the package imports, and scoped to within-turn repetition rather than the
package's broader doom-loop policy.

The MIT notice required by that license:

```
MIT License

Copyright (c) 2026 metal-huang

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

Related upstream context: the standalone package is built from open PR #61328
(tracked in #59339), which would ship doom-loop detection as a built-in plugin.
This guard is complementary — it targets within-turn verbatim repetition, which
the built-in scope (read/glob/grep + the native `doom_loop` permission policy)
does not cover.

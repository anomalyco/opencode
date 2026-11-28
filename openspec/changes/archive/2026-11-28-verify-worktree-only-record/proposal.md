# Proposal: verify-worktree-only-record

## Why

Follow-up to #142 (`fix(opencode): make fork:verify read HEAD for unregistered drift, and fix
--worktree-only`, merged as `76318abcad1`). #142 made `--worktree-only` compare accepted pins against
the working copy, but left two consequences of that change unfinished, both found by review
(`ses_de3feb839ffeq9iywh17XZt0n6`) and reproduced here.

**1. Under `--worktree-only` the printed remedy cannot clear the failure.** `--record-divergence` and
`--accept-divergence` pin from `head` — HEAD content — while the comparison under the flag is the
working copy. So the run prints a failure, tells you to re-pin, and re-pinning reports success
without changing anything. Reproduced in a throwaway detached worktree at `76318abcad1`:

```
append one line to packages/core/src/global.ts, leave it uncommitted

1. bun run fork:verify --worktree-only
     exit 1 — 93 accepted pinned, 1 drifted
     ✗ ACCEPTED DIVERGENCE CHANGED (an accepted exemption no longer describes HEAD)
2. bun run fork:verify --worktree-only --record-divergence
     exit 0 — "re-pinned 93 accepted entries to their current HEAD content"
3. bun run fork:verify --worktree-only
     still exit 1, 1 drifted          ← the remedy was a no-op that reported success
```

A full run is green at that point, correctly, because HEAD matches the pins — so the agent is told
the loop is closed when the flag's own failure is still standing. Two ways out: make recording read
the working copy under the flag, or refuse. Refusing is correct, because an accepted pin *is* HEAD
content — every other mode compares the manifest against HEAD — so writing working-copy bytes into
the manifest would create an exemption the full gate fails on. The failure mode is a green gate
hiding a red one, which is what this whole line of changes exists to prevent.

**2. The header named HEAD while the comparison was the working copy.** #142 changed what
`--worktree-only` compares but not what it prints, so the same defect was readable as a manifest
problem. The header and the remedy line now say which source was used.

**3. Nothing runs the gate's own tests.** `.husky/pre-push` runs `bun typecheck` and
`bun run fork:verify`; no CI workflow and no `bun turbo test` task covers `script/`. The tests
that keep `fork:verify` honest — including the three added in #142, each of which only means
anything because someone watched it fail — run only when someone remembers to run them. The hook
now runs them.

## What Changes

- `--worktree-only` combined with `--record-divergence` or `--accept-divergence` exits `2` before
  anything is read or written: "Recording always pins HEAD content … drop `--worktree-only` to
  re-pin." Recording is not pointed at the working copy.
- The drifted header, its remedy line, and the per-entry lines name the source actually compared
  (`the working copy` under the flag, `HEAD` otherwise). `acceptedStatus` takes a `source` label, default
  `"HEAD"`, so a header cannot print "working copy" over entries that still say "HEAD content".
- `.husky/pre-push` runs `bun test ./script/fork-verify.test.ts` before `bun run fork:verify`.
- `gitEnv()` strips the `GIT_*` variables git exports into hooks, and every git spawn in the script and
  the tests uses it. Without it the suite passes outside the hook and fails inside it — see `tasks.md` 7,
  where the hook itself caught that.
- `.husky/pre-push` unsets that exported set before it runs anything, so a suite with no hygiene of its own
  cannot write into the repository being pushed either. `tasks.md` 9 names the three `packages/opencode`
  suites that are exposed today and are left for their own change.
- Tests: the union-vs-`stale` decision is asserted rather than just implemented (the worktree view
  reports a live exemption as `stale`, the union does not); the refusal is asserted for both
  rewriting flags, including that `fork/manifest.json` is byte-identical afterwards; the source label is
  asserted both ways; the git-heavy tests get 180s timeouts.
- Kept as-is on purpose: `stale` under `--worktree-only` stays computed from the union. Narrowing it
  to the worktree view reports a still-live, still-in-HEAD exemption as stale — and the manifest note
  tells the next agent to prune stale entries, so the narrowing would create a prune-then-fail trap
  (prune the exemption, next full run reports the file as unregistered). Union under-reports stale,
  the safe direction for a non-blocking warning.

## Impact

- `script/fork-verify.ts`: one early refusal, a `source` label on the drifted messages, and `gitEnv()`
  on every git spawn.
- `script/fork-verify.test.ts`: 15 → 18 tests; timeouts 60s → 180s on the five git-spawning tests,
  because a concurrent `bun install` made the same suite time out twice under 60s and a pre-push
  hook that depends on machine load is a hook people bypass.
- `.husky/pre-push`: one added command; every push now runs these tests (~5s on an idle machine,
  longer under load, capped by the 180s timeouts).
- Anyone mid-edit who hits `ACCEPTED DIVERGENCE CHANGED` under `--worktree-only` is now told to
  classify/revert, and is refused rather than falsely soothed if they try to re-pin.
- Not changed: `stale` remains non-blocking; untracked files remain invisible to `unregistered`; the
  pinned accepted entries are pinned, not classified; `openspec validate --all --strict` still fails
  on `loop-unattended-permission-asks`, pre-existing on the base from `aa9ed463619`.

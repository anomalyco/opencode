# Proposal: verify-head-diff

## Why

Follow-up to #141 (`fix(opencode): make accepted fork divergence a pinned content claim`, merged
as `c9ea9c60ab7`), which made every `divergence.accepted` entry a content pin. Reviewing that
change (peer session `ses_ddfd66b52ffeWnwgvyBlMgxNpx`, findings independently reproduced here)
turned up two places where `fork:verify` still reads state that is not the state being pushed,
plus one exemption that had nothing left to exempt. All three were reproduced on `c9ea9c60ab7`
before anything was edited; see `tasks.md` 1 and 2.

**1. `unregistered` was enumerated from the working tree, so committed drift could print OK.**
The divergence set came from a one-argument diff:

```ts
Bun.spawnSync(["git", "diff", "--name-only", manifest.baseline.upstreamRef], …)
```

`git diff <ref>` compares the ref against the **working tree** — not `HEAD`, and never untracked
files. The gate reads `HEAD` for `owned` and `patched` for a reason documented in the file itself:
what gets pushed is `HEAD`, and this fork's feature losses have historically been merges that
looked correct in the worktree. `unregistered` was the one check that broke that rule.

Reproduced in a scratch worktree: commit `packages/core/src/probe-head-drift.ts` (in scope,
unregistered), then delete it from the working tree so the tree matches the baseline again —

```
worktree-vs-baseline diff lists probe: ''           ← the gate's only source for `unregistered`
HEAD-vs-baseline diff lists probe: 'packages/core/src/probe-head-drift.ts'
bun run fork:verify → 0 unregistered … OK — no new regressions.   exit_code=0
```

An in-scope fork file that exists only in `HEAD` — the shape produced by a
`git checkout <ref> -- .`, a stash, an abandoned bisect, or a partially reverted merge — passes
the gate.

**2. `--worktree-only` failed every accepted pin and reported it as drift.** #141 compares pins
against `HEAD`; `--worktree-only` sets its reader to `() => undefined` (it exists to skip the HEAD
half of the `owned`/`patched` checks mid-edit) and that same reader was handed to
`acceptedStatus`:

```
bun run fork:verify --worktree-only
  divergence: 0 unregistered (105 accepted pinned, 104 drifted, 0 stale)
✗ ACCEPTED DIVERGENCE CHANGED (an accepted exemption no longer describes HEAD):
    packages/core/src/background-job.ts  (pinned, but missing from HEAD)      exit_code=1
```

A documented flag made unusable, with a message blaming the manifest for the flag's own reader.

**3. Twelve stale accepted entries exempted nothing.** They are not deleted files — all 12 exist
in `HEAD` and simply no longer differ from `baseline.upstreamRef`, because upstream now carries
identical content. A stale entry is a liability, not a no-op: if upstream later changes one of
those files, a pin of the old content keeps it exempt under a claim that no longer describes
anything real.

## What Changes

- `diffedFiles(root, base)` returns the **union** of `git diff --name-only base` (worktree and
  index) and `git diff --name-only base HEAD` (committed state), and `main()` uses it for
  `unregistered`, `stale` and the two rewriting flags.
- `--worktree-only` compares accepted pins with `worktreeReader(root)` and prints that it did;
  default and `--strict` modes keep comparing against `HEAD`. The dead `readHead` variable goes
  away.
- The 12 stale `accepted` entries are pruned from `fork/manifest.json` (105 → 93: 92 pinned + 1
  `absent`). The named files stay on disk — pruning an exemption is not deleting a file — and the
  `note` gets the real counts and the prune-instead-of-re-pin rule.
- Three new tests, one per fix, each verified to fail when its own fix is reverted.

## Impact

- `script/fork-verify.ts`: `diffedFiles` and `worktreeReader` exported, `main()` rewired.
- `script/fork-verify.test.ts`: 12 → 15 tests.
- `fork/manifest.json`: 12 accepted entries removed, `note` corrected.
- Anyone running `bun run fork:verify --worktree-only` mid-edit gets a usable flag again; anyone
  whose checkout has been reverted while `HEAD` carries fork drift now gets a failure instead of
  an `OK` — which is the point.
- Not changed: `stale` stays non-blocking in `acceptedStatus` (entries legitimately go stale during
  an upstream sync before the baseline bump, so failing there would break the documented sync
  flow — what is blocked instead is the fork's own manifest carrying one); untracked files remain
  invisible to `unregistered`; `--accept-divergence` can still widen the accepted set; the 92
  pinned entries are pinned, not classified.

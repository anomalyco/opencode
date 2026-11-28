# Tasks: verify-head-diff

Follow-up to #141. Every result below is an observation, with the command that produced it.
Working tree: `worktrees/opencode-skein/verify-head-diff`, branch `fix/verify-head-diff`, based on
`c9ea9c60ab7`.

- [x] 1. Reproduce the `unregistered`-reads-the-worktree hole before touching anything.
    **Result (2026-11-28):** scratch worktree at `c9ea9c60ab7`; committed `packages/core/src/probe-head-drift.ts` (in scope, unregistered), then deleted it from the working tree so the tree matched the baseline again.
    ```
    worktree-vs-baseline diff lists probe: ''                                    ← gate's only source
    HEAD-vs-baseline diff lists probe:    'packages/core/src/probe-head-drift.ts'
    bun run fork:verify → 0 unregistered (105 accepted pinned, 0 drifted, 12 stale)
                          OK — no new regressions.   exit_code=0
    ```
    The probe commit was discarded afterwards (`git reset --hard HEAD~1`, own scratch worktree) and the tree was confirmed clean.
- [x] 2. Reproduce the `--worktree-only` breakage on the same base.
    **Result (2026-11-28):** `bun run fork:verify --worktree-only` on a clean tree:
    ```
    divergence: 0 unregistered (105 accepted pinned, 104 drifted, 0 stale)
    ✗ ACCEPTED DIVERGENCE CHANGED (an accepted exemption no longer describes HEAD):
        packages/core/src/background-job.ts  (pinned, but missing from HEAD)   … exit_code=1
    ```
    Every pin read as "missing from HEAD" because `--worktree-only` supplied `() => undefined` to `acceptedStatus`.
- [x] 3. `diffedFiles(root, base)` = union of ref-vs-worktree and ref-vs-HEAD; `main()` uses it for `unregistered`, `stale` and the two rewriting flags.
    **Result (2026-11-28):** `script/fork-verify.ts:154`. New test `divergence counts drift committed in HEAD even after the worktree is reverted to the baseline` builds a throwaway git repo under `$TMPDIR`, commits a baseline, commits an in-scope file, deletes it from the worktree, and asserts the premise (`git diff --name-only <base>` does NOT contain the file) before asserting `diffedFiles` does. **Reverted-fix check:** restoring `diffedFiles` to the one-argument form turns that test `(fail)` — `0 pass, 1 fail`. Restored.
- [x] 4. `--worktree-only` reads accepted pins from the working tree and says so; default and `--strict` keep reading `HEAD`.
    **Result (2026-11-28):** `worktreeReader(root)` (`script/fork-verify.ts:140`) and `acceptedReader` (`:259`). New test `--worktree-only reads accepted pins from the working tree…` spawns the real `bun run script/fork-verify.ts --worktree-only` against this repo and asserts no `ACCEPTED DIVERGENCE CHANGED`, `0 drifted`, exit 0. **Reverted-fix check:** setting `acceptedReader` back to `worktreeOnly ? (() => undefined) : head` turns it `(fail)` — `0 pass, 1 fail`. Restored. `bun run fork:verify --worktree-only` now prints `0 unregistered (93 accepted pinned, 0 drifted, 0 stale)`.
    The now-unused `readHead` variable was deleted rather than left dangling.
- [x] 5. Prune the 12 stale accepted entries; keep the files; make the manifest self-check for staleness.
    **Result (2026-11-28):** confirmed first that all 12 files exist in `HEAD` and merely match the baseline, so pruning the exemption — not deleting the files — is the correct action. Pruned through the module's own `replaceAccepted` so formatting matches what the tool writes: `105 → 93 accepted` (92 sha256-pinned + 1 `absent`), 12 entries dropped (`packages/ui/src/assets/icons/file-types/*.svg` × 11, `packages/ui/src/components/file-icons/sprite.svg`). New test `the fork's own manifest carries no stale accepted entry` asserts `status.stale` is empty against the real manifest. The `note` was rewritten with the real counts and the rule that a stale entry is pruned rather than re-pinned.
- [x] 6. Gates.
    **Result (2026-11-28):**
    ```
    bun test ./script/fork-verify.test.ts        → 15 pass, 0 fail
    bun run fork:verify                          → 290/290 owned present, 118/118 patched intact,
                                                   0 unregistered (93 accepted pinned, 0 drifted, 0 stale)
                                                   OK — no new regressions.
    bun run fork:verify --strict                 → OK — no new regressions.
    bun run fork:verify --worktree-only          → 0 drifted, exit 0
    openspec validate verify-head-diff           → valid
    packages/opencode tsgo --noEmit              → clean
    ```
    The two git-spawning tests carry explicit 60s timeouts: under load (a concurrent `bun install`, four local models) they ran 30–65s and tripped bun's 5s default, which would make a green suite depend on machine load.

## Not covered

- **Untracked files are still invisible.** `git diff` omits untracked files at any arity, so a new in-scope fork file that has never been staged does not appear in `unregistered` until it is added or committed. The union closes the committed-state half; the never-staged half remains open, and closing it means reading `git ls-files --others --exclude-standard`, which risks failing the gate on unrelated scratch files.
- **`stale` is still a warning, not a failure,** in `acceptedStatus` — deliberately, because entries legitimately go stale during an upstream sync before the baseline is bumped and failing there would block the documented sync flow. What is now blocked instead is the fork's own manifest carrying one.
- No test asserts the `--worktree-only` message *names* the reader it used; the test asserts behaviour (0 drifted, exit 0), not the wording.
- The 92 remaining pinned entries are pinned, not classified — unchanged from #141, and unchanged in size by this change (93 accepted = 92 pinned + 1 `absent`).
- No CI: `bun turbo test` does not cover `script/` and no workflow runs `fork:verify`, so all of the above is local + pre-push evidence.

# Tasks: verify-worktree-only-record

Follow-up to #142. Working tree: `worktrees/opencode-skein/verify-worktree-only-record`, branch
`fix/verify-worktree-only-record`, based on `76318abcad1` (dev tip after #142). Findings came from
review by `ses_de3feb839ffeq9iywh17XZt0n6`; each was reproduced here before being fixed.

- [x] 1. Reproduce the remedy loop the review reported.
    **Result (2026-11-28):** throwaway detached worktree at `76318abcad1`, one line appended to `packages/core/src/global.ts`, left uncommitted:
    ```
    bun run fork:verify --worktree-only                     → exit 1, "93 accepted pinned, 1 drifted",
                                                              header "(… no longer describes HEAD)"
    bun run fork:verify --worktree-only --record-divergence  → exit 0,
                                                              "re-pinned 93 accepted entries to their current HEAD content"
    bun run fork:verify --worktree-only                     → still exit 1, 1 drifted
    ```
    Same shape the reviewer reported: the prescribed remedy succeeds and changes nothing, because
    recording pins `head` (`script/fork-verify.ts:344`, `:351`) while the comparison under the flag is
    the working copy.
- [x] 2. Refuse the combination instead of pointing recording at the working copy.
    **Result (2026-11-28):** early `process.exit(2)` before `validateAccepted`, before any write
    (`script/fork-verify.ts:290`-ish, just after the header line). Deliberate choice, recorded in the
    proposal: making recording use `acceptedReader` would write working-copy bytes into a manifest that
    every other mode compares against HEAD — a green flag creating a red gate.
    **Reverted-fix check:** disabling the guard (`if (false && worktreeOnly && rewriting)`) turns the new
    test `(fail)` — `0 pass, 1 fail` — and the manifest was restored from a `/tmp` copy afterwards, with
    `git status --porcelain fork/manifest.json` empty afterwards. The test itself also asserts the file is
    byte-identical after the refused run, so "refused" cannot quietly become "wrote something and said no".
- [x] 3. Make the failure message name the state it compared.
    **Result (2026-11-28):** header and remedy line are mode-aware: `… no longer matches the working copy)`
    under `--worktree-only`, `… no longer describes HEAD)` otherwise; the remedy line under the flag says the
    re-pin must be run without `--worktree-only`. The per-entry lines were fixed too, after the first run showed
    a header saying *working copy* over entries still saying *HEAD content*: `acceptedStatus` takes a `source`
    label (default `"HEAD"`) and interpolates it into all three drifted messages. Checked end to end by appending
    one line to `packages/core/src/global.ts` and leaving it uncommitted:
    ```
    bun run fork:verify --worktree-only   → exit 1
      ✗ ACCEPTED DIVERGENCE CHANGED (an accepted exemption no longer matches the working copy):
          packages/core/src/global.ts  (pinned content no longer matches the working copy)
        → … re-pin with: bun run fork:verify --record-divergence   (without --worktree-only: a pin is HEAD content)
    bun run fork:verify                   → exit 0        (HEAD genuinely unchanged — correctly green)
    ```
    The scratch line was removed from a `/tmp` copy and the tree confirmed clean afterwards.
- [x] 4. Assert the union-vs-`stale` decision that #142 made but did not protect.
    **Result (2026-11-28):** extended the tmp-repo test in `script/fork-verify.test.ts`. With an accepted entry
    pinned to content committed in HEAD and the worktree reverted to the baseline:
    ```
    acceptedStatus(probe, head, worktreeView).stale    → [drift.ts]
    acceptedStatus(probe, head, worktreeView).drifted  → []
    acceptedStatus(probe, head, diffedFiles).stale     → []
    acceptedStatus(probe, head, diffedFiles).drifted   → []
    ```
    **Reverted-fix checks:** narrowing `diffedFiles` to the one-argument form → `(fail)`; substituting the
    worktree view into the union assertion → `(fail)` on `toEqual([])`. Without either, a later
    "simplification" back to one arity would pass the whole suite. Narrowing `stale` was rejected: it reports
    a live, still-in-HEAD exemption as stale, and the manifest note tells the next agent to prune stale
    entries — prune it and the next full run reports that file as UNREGISTERED. Union under-reports `stale`,
    the safe direction for a non-blocking warning.
- [x] 5. Run the gate's own tests from `.husky/pre-push`.
    **Result (2026-11-28):** `bun test ./script/fork-verify.test.ts` added immediately before
    `bun run fork:verify`, with the reason in the adjacent comment. `bun typecheck` and `fork:verify` were
    already there; neither CI nor `bun turbo test` covers `script/`, so the tests guarding this gate were
    running only on someone's initiative. `.husky/` is outside the manifest's divergence scope and carries no
    pin or marker, so editing it needs no re-pin.
- [x] 6. Timeouts, because the hook now depends on them.
    **Result (2026-11-28):** the five git-spawning tests were timed out at 60s while a concurrent
    `bun install` was running (`80.7s` for one real-manifest test, plus a dangling-process kill). Same suite
    ran in 4-5s with the install finished. Raised to 180s: a pre-push hook whose green depends on machine
    load is a hook people route around.
- [x] 7. Adding the hook line to `.husky/pre-push` broke the suite — and the hook caught it.
    **Result (2026-11-28):** the first push after task 5 was refused by the hook:
    ```
    (fail) … divergence counts drift committed in HEAD … [49.55ms]
      Expected to contain: "packages/core/src/drift.ts"   Received: ""
    husky - pre-push script failed (code 1)
    ```
    Cause: git exports `GIT_DIR` (and friends) into hooks. The suite spawns git against throwaway
    repositories under `$TMPDIR`; with `GIT_DIR` pointing back at the repository being pushed, those
    commands answered about the outer repo and returned nothing. Every test that used the inherited
    environment was affected; `diffedFiles` and `gitHeadReader` included. So the tests passed outside
    the hook and failed inside it — a check that only works when the check is running.
    **Fix:** `gitEnv()` strips every `GIT_` variable and is passed to each git spawn in
    `script/fork-verify.ts` and to each spawn in the test file, so a command aimed at another repository
    answers about that repository. Verified both ways:
    ```
    GIT_DIR="$(git rev-parse --absolute-git-dir)" bun test ./script/fork-verify.test.ts → 18 pass, exit 0
    same command with the strip removed from `diffedFiles`                            → 1 fail, exit 1
    ```
    **A Bun behaviour worth recording:** a `Bun.spawnSync` call with no `env` option inherits the
    environment as it was when the process started, *not* later mutations of `process.env` — confirmed
    directly (`process.env.PROBE_VAR = …` reached the child only when `env: process.env` was passed
    explicitly). The first version of the new test set `process.env.GIT_DIR` and so passed with the bug
    present, asserting nothing. It now spawns a child process with the leak in its environment block,
    which is `(fail)` when the strip is removed. That is also why the defect never appeared in a normal
    run: outside a hook there is no `GIT_DIR` in the starting environment to inherit.
    **What the broken run left behind, and the repair.** The failing hook run was not harmless: the
    commands in the test ran with `GIT_DIR` pointing at the real repository, so `git init` and
    `git config user.email gate@test` wrote into it. Two things broke, and both were found only after the
    push was refused:
    ```
    .git/config                core.bare = true          ← `git status` failed in the main checkout AND
                                                            in every worktree: "must be run in a work tree"
    .git/config                [user] email/name = gate@test ← every later commit from ANY session in this
                                                            repository would have been authored gate@test
    ```
    Repaired from the main checkout: `git config --file .git/config core.bare false`, then
    `git config --file .git/config --remove-section user`; the damaged file was copied to
    `/tmp/opencode-skein-git-config-before-repair` first. Verified after: `git var GIT_AUTHOR_IDENT` →
    the operator's own identity, resolved from `~/.gitconfig` — removing the injected section restores the
    real identity rather than leaving none, so no `[user]` value needs to be quoted here, `git status` and
    `git worktree list` normal in the main checkout and
    in both worktrees, and `git log -1 --format="%an <%ae>"` on `62404924a34` still shows the correct author —
    the injection happened after that commit, so no commit was ever authored by the test. The owner's other
    session working in that checkout was told what happened and what was reverted.
    **The lesson, which is the reason `gitEnv()` is not optional here:** a test that shells out to git must
    own its environment. Inheriting it does not merely read the wrong repository — `git init` and
    `git config` *write* to it. A unit test had no business editing a developer's `.git/config`, and it only
    needed a hook to do it.
- [x] 8. Gates.

    **Result (2026-11-28):**
    ```
    bun test ./script/fork-verify.test.ts   → 18 pass, 0 fail, 53 expect() calls
    GIT_DIR=$(git rev-parse --absolute-git-dir) bun test ./script/fork-verify.test.ts → 18 pass, exit 0
    bun run fork:verify                     → 290/290 owned, 118/118 patched intact,
                                              0 unregistered (93 accepted pinned, 0 drifted, 0 stale)
    bun run fork:verify --strict            → OK
    bun run fork:verify --worktree-only     → 0 drifted, exit 0
    bun run fork:verify --worktree-only --record-divergence → exit 2, manifest byte-identical
    openspec validate verify-worktree-only-record --strict  → valid
    bun run typecheck                       → 30/30 tasks
    ```
    `bun run typecheck` reported `FULL TURBO` — `script/` is not a typecheck input, so that line is a
    pass-through for the pre-push gate, not evidence about these edits. The tests are the evidence.
    Every exit code above was taken from the command itself (`> file 2>&1; echo $?`), not from a pipeline —
    `… | tail` reports the tail's status, and `bun run` prints its own `exited with code N` line that reads like
    the harness's status rather than the gate's.

- [x] 9. The guard belongs in the hook, not only in the one file that got bitten.
    `gitEnv()` fixes `script/fork-verify.ts`. The leak is wider than that file, and the hook is where git
    creates the leak, so `.husky/pre-push` now unsets the exported set before it runs anything. Verified two
    ways, neither of them against the shared checkout.
    **Mechanism, on a scratch repository** (`$S/ambient` is the victim, commands run from `$S/work`):
    ```
    GIT_DIR=$S/ambient/.git  git config user.email gate@test      → ambient user becomes gate@test
    same, after the hook's unset                                    → "not in a git directory", ambient unchanged
    GIT_DIR=$S/ambient/.git  git init -q --bare $S/rem             → ambient unchanged (path beats GIT_DIR)
    ```
    So the two operations that matter are the ones that take no path: bare `git init` and `git config`.
    That is the whole incident in one line — `git config` honours `GIT_DIR` over the working directory, and
    `git init <path>` honours the path.
    **Which suites are exposed**, run by the reviewer against a throwaway bare repo (`GIT_DIR=/tmp/gp bun test
    <file>`, then diff `/tmp/gp/config`) — the method matters: pointing them at the real `.git` is exactly the
    damage being measured:
    | suite | result | exported config |
    |---|---|---|
    | `test/policy/push-run.test.ts` | 8 pass | unchanged |
    | `test/policy/publish-policy.test.ts` | 53 pass | unchanged |
    | `test/policy/merge-run.test.ts` | 31 fail | **changed** |
    | `test/util/git-branch-repo.test.ts` | 3 fail | **changed** |
    | `test/loop/branch-read.test.ts` | 3 fail | **changed** |
    | `script/fork-verify.test.ts` (this change) | 18 pass | unchanged |
    The three leakers append `[user] email = t@example.com, name = t` to whatever repository the leak points
    at, and they fail anyway — but the write lands before the failure. That is quieter and worse than
    `core.bare = true`: it silently re-authors every later commit from every session on that repository.
    `Process.spawn` (`packages/opencode/src/util/process.ts:61`) passes `env: undefined` when no `env` option
    is given, so every one of those suites inherits the ambient environment; they are not sanitised, they just
    mostly take a path argument.
    **End-to-end proof of the hook guard**, run in this worktree with the worst-case leak pointed at the main
    checkout:
    ```
    GIT_DIR=$(git -C …/opencode-skein rev-parse --absolute-git-dir) \
      GIT_WORK_TREE=…/opencode-skein sh .husky/pre-push            → exit 0, 18 tests 0 fail,
                                                                     fork:verify 0 unregistered / 0 drifted / 0 stale
    main checkout after:  core.bare = false,  no [user] section
    ```
    `sh -n .husky/pre-push` passes, and the comment above the `unset` says why it is there, because an
    unexplained `unset` is the kind of line a tidy-up deletes.

## Incident worth recording

During a red-proof run for task 4 I ran `git checkout -- script/fork-verify.test.ts` in this worktree to
undo the temporary break, which discarded the follow-up test additions along with it (they were uncommitted).
Reconstructed from the edits that had been applied, then re-verified: `16 pass, 0 fail, 46 expect() calls` —
identical to the counts before the loss, and the five `60_000` markers are gone, all `180_000`. Both files
were copied to `/tmp` before any subsequent break experiment, which is the order these steps should have been
in. Lesson: restore from a `/tmp` copy, not from HEAD, when the thing being broken is uncommitted.

## Not covered

- **Untracked files remain invisible** to `unregistered`, confirmed by the reviewer: `git diff` omits them at
  any arity. The reviewer counted 0 in-scope untracked files in both checkouts today, so a `--strict`-only
  warning from `git ls-files --others --exclude-standard` would be free right now, but making it fail the gate
  would fire on ordinary mid-edit scratch files in `packages/*/src` and train people to skip the gate. Left as
  a warning-free gap, documented.
- The `source` label is asserted at unit level (`acceptedStatus` with and without it), not end to end through
  `main` — an end-to-end assertion would have to dirty and restore a real accepted file. The wiring was checked
  by hand instead, output quoted in task 3.
- No test asserts the exact wording of the refusal beyond the two substrings it must contain.
- The hook now runs these tests on every push, but nothing runs them when a push is made with `--no-verify`.
  Not fixable from inside the hook; CI would be the place, and CI does not cover `script/`.
- `stale` stays a warning in `acceptedStatus`, and the 92 pinned entries remain pinned rather than classified.
- The three suites that leak under an exported `GIT_DIR` (`test/policy/merge-run.test.ts`,
  `test/util/git-branch-repo.test.ts`, `test/loop/branch-read.test.ts`) are **not fixed here**. The hook's
  `unset` covers them when they run inside the hook; a run from any other git-spawned context — a
  `rebase --exec`, a formatter, a plain `bun test` under a hook — still reaches the developer's `.git/config`
  through `Process.spawn`'s inherited environment. Fixing that means either sanitising in
  `packages/opencode/src/util/process.ts` or per-suite, and it is a separate change touching suites this one
  has no business editing.
- Nothing asserts that the hook's `unset` list stays complete. It is checked by running the hook under a leak
  (task 9), not by a unit test, because the assertion is about a shell file no test imports.

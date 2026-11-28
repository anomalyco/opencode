# Spec delta: fork-integrity (verify-worktree-only-record)

## ADDED Requirements

### Requirement: Recording divergence is refused under `--worktree-only`

A command that rewrites `divergence.accepted` MUST refuse to run together with `--worktree-only`,
because a recorded pin is HEAD content while that flag compares the working copy. The refusal exits
non-zero before any file is read or written, and points at the command that can actually succeed.

#### Scenario: The flag combination is refused and writes nothing
- **WHEN** `bun run fork:verify --worktree-only --record-divergence` runs, or the same with `--accept-divergence`
- **THEN** the run exits 2 and prints that the flags cannot be combined and to drop `--worktree-only` to re-pin
- **AND** it prints neither `re-pinned` nor `re-baselined`
- **AND** `fork/manifest.json` is byte-identical to the bytes read before the run

#### Scenario: Recording still works without the flag
- **WHEN** `bun run fork:verify --record-divergence` runs without `--worktree-only`
- **THEN** the accepted entries are re-pinned from HEAD content

### Requirement: A failure names the state it compared against

Each `fork:verify` failure section MUST state the source the comparison used: `HEAD` in default and
`--strict` mode, the working copy under `--worktree-only`. A message that blames `HEAD` for a
mismatch found in the working copy sends the reader to fix a state that is already correct.

#### Scenario: The drifted header says working copy under the flag
- **WHEN** an accepted entry's working copy no longer matches its pin and the run uses `--worktree-only`
- **THEN** the section header reads `ACCEPTED DIVERGENCE CHANGED (an accepted exemption no longer matches the working copy)`
- **AND** the remedy line says the re-pin command must be run without `--worktree-only`

#### Scenario: Default mode still names HEAD
- **WHEN** the same mismatch is detected in a default run
- **THEN** the section header reads `ACCEPTED DIVERGENCE CHANGED (an accepted exemption no longer describes HEAD)`

### Requirement: The integrity gate's own tests run on push

Because no CI workflow and no `bun turbo test` task covers `script/`, `.husky/pre-push` MUST run
`bun test ./script/fork-verify.test.ts` before `bun run fork:verify`. A gate guarded only by tests
that nobody is obliged to run is a gate that regresses silently.

#### Scenario: The hook runs the gate's tests
- **WHEN** `.husky/pre-push` is read
- **THEN** it contains `bun test ./script/fork-verify.test.ts` before `bun run fork:verify`

#### Scenario: The union-vs-stale decision is protected by an assertion
- **WHEN** an accepted entry is pinned to content committed in HEAD while the worktree has been reverted to the baseline
- **THEN** `acceptedStatus` with the worktree-only view of `diffed` reports that file as `stale`
- **AND** `acceptedStatus` with `diffedFiles` reports `stale: []`
- **AND** neither view reports it as `drifted`

### Requirement: A git command aimed at another repository owns its environment

A test or gate that spawns git against a throwaway repository MUST NOT inherit `GIT_DIR` and its
companions, because git honours those variables over the working directory and `git config` writes
through them: an inherited value makes the command read, and write, the developer's own repository.
`.husky/pre-push` unsets the exported set before it runs anything, and every git spawn in
`script/fork-verify.ts` and its tests is passed the stripped environment.

#### Scenario: A leaked hook environment cannot reach a throwaway repository
- **WHEN** the suite runs with `GIT_DIR` set to the repository being pushed
- **THEN** all 18 tests pass and `diffedFiles` still reports files from the throwaway repository
- **AND** with the strip removed from `diffedFiles` that test fails

#### Scenario: The hook passes with the leak present and leaves the repository alone
- **WHEN** `.husky/pre-push` runs with `GIT_DIR` and `GIT_WORK_TREE` exported to point at another checkout
- **THEN** the hook exits 0
- **AND** that repository's local config keeps `core.bare = false` and gains no `[user]` section

#### Scenario: A bare `git config` under a leak is refused rather than redirected
- **WHEN** `git config user.email <address>` runs from an unrelated directory with `GIT_DIR` exported, after the hook's unset
- **THEN** the command fails with "not in a git directory" instead of writing that address into the exported repository


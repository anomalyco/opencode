# fork-integrity Specification

## Purpose
Keep the fork's own tree honest: every file this fork owns, patches, or exempts is checked against the
state that actually gets pushed, so a merge that drops an owned file, reverts a patch marker, or strands
an accepted exemption fails a gate instead of surfacing weeks later as a type error in an unrelated file.
Created by archiving changes verify-head-diff and verify-worktree-only-record.
## Requirements
### Requirement: Divergence is enumerated over the committed state, not only the working tree

The set of files that differ from `baseline.upstreamRef` MUST include files that differ in `HEAD`,
whether or not the working tree still shows the difference. A gate that reads `HEAD` for `owned`
and `patched` must not enumerate divergence from the working tree alone, because a checkout can be
reverted while the committed state — the thing that gets pushed — is not.

- `diffedFiles(root, base)` MUST be the union of `git diff --name-only base` (worktree and index)
  and `git diff --name-only base HEAD` (committed state).

#### Scenario: Committed in-scope drift survives a reverted worktree
- **WHEN** an in-scope file is added in a commit and then deleted from the working tree, so `git diff --name-only <base>` does not list it but `git diff --name-only <base> HEAD` does
- **THEN** `diffedFiles` contains that file
- **AND** if the file is neither `owned`, `patched` nor `accepted`, the run reports it as unregistered divergence and exits non-zero

#### Scenario: An in-progress edit is still seen
- **WHEN** an in-scope file differs from the baseline only in the working tree or index and is not registered
- **THEN** it is still reported as unregistered divergence

### Requirement: `--worktree-only` compares accepted pins against the working tree

`--worktree-only` skips the `HEAD` half of the `owned` and `patched` checks. It MUST NOT compare
accepted content pins against `HEAD` while supplying a reader that returns nothing, because that
reports every pin as drifted and blames the manifest for the flag's own reader. In
`--worktree-only` the pins are read from the working tree and the run says which source it used.
Default mode and `--strict` still compare pins against `HEAD`.

#### Scenario: A clean checkout passes in worktree-only mode
- **WHEN** `bun run fork:verify --worktree-only` runs on a checkout whose working tree matches the accepted pins
- **THEN** the run prints `0 drifted` and no `ACCEPTED DIVERGENCE CHANGED` section
- **AND** it exits 0

#### Scenario: A reverted accepted file is still caught in the default mode
- **WHEN** an accepted file's content in `HEAD` no longer matches its pin
- **THEN** the default run reports `ACCEPTED DIVERGENCE CHANGED` naming that file and exits non-zero

### Requirement: The fork's own manifest carries no stale accepted entry

An accepted entry whose file no longer differs from `baseline.upstreamRef` MUST be pruned from the
fork's own `fork/manifest.json`, because such an entry exempts nothing and is reported as stale on
every run. Pruning removes the entry from `divergence.accepted`; the file it names stays on disk —
pruning an exemption is not deleting a file.

#### Scenario: Stale entries are pruned, files are kept
- **WHEN** 12 accepted entries no longer differ from the baseline and the files themselves are present in `HEAD`
- **THEN** those 12 entries are removed from `divergence.accepted`
- **AND** the files are untouched
- **AND** `acceptedStatus` against the real manifest reports `stale: []`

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

### Requirement: Accepted divergence is a pinned content claim, not a path exemption
An entry in `fork/manifest.json` `divergence.accepted` SHALL carry the SHA-256 of that file's
content in `HEAD` (or the sentinel `absent` for a file the fork deliberately does not have),
and the gate SHALL fail when the committed content no longer matches the recorded hash.

#### Scenario: A fork edit inside an accepted file is reverted by a merge
- **WHEN** a file listed in `divergence.accepted` differs in `HEAD` from its recorded hash
- **THEN** `fork:verify` reports `ACCEPTED DIVERGENCE CHANGED` naming that file and exits non-zero

#### Scenario: A pinned file is unchanged
- **WHEN** an accepted file's `HEAD` content hashes to its recorded value
- **THEN** the gate reports it as accepted and exits zero

#### Scenario: A deliberately absent file reappears
- **WHEN** an accepted entry pinned as `absent` exists in `HEAD`
- **THEN** the gate fails rather than passing, because the pin no longer describes the tree

### Requirement: The divergence config asserts its own shape when parsed
`fork:verify` SHALL validate `divergence.accepted` at parse time, before reading the tree, and
fail on an entry that is a bare path, on a hash that is neither 64 hex characters nor
`absent`, on an accepted path that is also listed in `owned` or `patched`, and on an accepted
path that does not match `divergence.scope`.

#### Scenario: An entry quietly stops being a rule
- **WHEN** an accepted entry is a plain string with no hash
- **THEN** `fork:verify` fails with a message naming the entry, rather than treating the path as an exemption

#### Scenario: A file is both registered and accepted
- **WHEN** a path appears in `owned` or `patched` and also in `divergence.accepted`
- **THEN** `fork:verify` fails, because the accepted entry would suppress the fingerprint check

#### Scenario: An accepted entry is outside the gate's scope
- **WHEN** an accepted path does not match any `divergence.scope` pattern
- **THEN** `fork:verify` fails, because the entry can never be evaluated and reads as a rule that does not exist

### Requirement: The size of the exemption is visible
Each `fork:verify` run SHALL report the number of fingerprinted accepted entries and how many
of them currently diverge from their pin.

#### Scenario: A clean manifest
- **WHEN** every accepted entry matches its pinned hash
- **THEN** the run prints the accepted count and zero drifted entries

### Requirement: Re-baselining writes claims, not paths
`--record-divergence` SHALL write the current `HEAD` fingerprints into
`divergence.accepted`, and `--accept-divergence` SHALL write fingerprinted entries, so the
manifest always satisfies the parse-time validation after either command.

#### Scenario: Recording after a legitimate edit
- **WHEN** an accepted file is legitimately changed and `--record-divergence` is run
- **THEN** the manifest's entry for that file carries the new hash and a later `fork:verify` passes


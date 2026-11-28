# Spec delta: fork-integrity (verify-head-diff)

## ADDED Requirements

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

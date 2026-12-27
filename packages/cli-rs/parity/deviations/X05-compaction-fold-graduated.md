# X05: completed compactions fold without the experiment

## TypeScript

A completed compaction with a summary folds under its line only with `experimental.compaction_fold`
(`useCompactionFoldExperiment()`, `packages/tui/src/config/index.tsx`; `canFold` and `CompactionMessage` in
`packages/tui/src/routes/session/index.tsx`), which the Experiments dialog lists as `Fold compactions`. Without it,
every summary shows in full.

## Rust

The Rust client always folds them (`crates/tui/src/routes/session/messages/compaction.rs`). The experiment is
graduated as X02-new-designs-graduated describes: its registry entry and gate are gone, and a `cli.json` that sets
`compaction_fold` is read and written unchanged; either value has no effect. Everything else follows TypeScript with
the experiment on: at Low and Medium a summary starts folded, at High open; a click on the line, "Toggle compaction
summary" in the palette, Find, and the session's tab keep the same state. Running, failed and cancelled compactions,
and completed ones without a summary, show as before.

## Reason

A compaction summary can run for several screens, and in a long session it pushes the conversation around it out of
reach. The native client keeps each finished summary on one line until the reader opens it. At High verbosity, where
the reader asked to see everything, summaries start open. The TypeScript TUI keeps the experiment, opt-in.
`parity/component/E.18a-settings.tsx` records the Experiments dialog with the same registry as Rust, without the
`compaction_fold` entry. The P-APP scenarios that show a completed compaction (`E.6b/messages`, `E.8/find`) are
recorded with the experiment on, and `parity/sim/run.ts` turns it on for both sides of a P-TUI scenario.

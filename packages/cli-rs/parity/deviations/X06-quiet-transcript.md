# X06: the `quiet-transcript` experiment

## TypeScript

The TS TUI has three verbosities (`packages/tui/src/routes/session/index.tsx`). Low folds each run of calls into
one activity row and keeps a footer under each reply's messages, Medium groups reads and thoughts, and High opens
the reads and instructions. No command shows or folds the work of a whole level. The prompt footer's pill reads
`⠋ 3 working` while subagents work. The Experiments dialog lists `TUI tools`, `Find in session` and `Rich media`
(`packages/tui/src/component/dialog-experiments.tsx`).

## Rust

Without the experiment, the three levels, the footer and the keys are as in TypeScript.

With `experimental["quiet-transcript"]` on in `cli.json` (the Experiments dialog's `Quiet transcript`, off by
default), each level moves one step (`crates/tui/src/routes/session/grouping.rs`):

- **Low is Quiet** (`crates/tui/src/routes/session/quiet.rs`). The transcript shows the prose: prompts, the user's
  own commands and skills, the replies' text, questions, calls that wait on a permission request, errors, retries,
  interruptions, compactions and model switches. The thoughts, calls, agent reports, instructions and per-message
  footers between them are hidden. The newest reply ends in one row. While the session or its background work runs,
  the row is a live line with a spinner: what the session does (`Thinking`, `Running command`, `Editing`,
  `Compacting`) and its most pressing background work (`Running command · 3 agents`, `Waiting for 2 agents`,
  `1 script running`). Once the reply rests, the row is a closing line, but only when the reply worked, was
  interrupted or shows its rate: `Worked 14s · 2 files edited · 1 agent · 1 failed`. The time counts only the spans
  of the reply's finished steps, so a wait for an agent does not count. The live line shows at once. It changes or
  goes only after the change held for 400 ms and the line showed for 400 ms, and at most 800 ms after the change
  began. A permission request or question in the session's subtree hides it at once. Nothing else in the
  transcript spins. A click on the line opens the session popup on the tab of the work it counts. While the rows
  are shorter than the view, older pages load until they fill it.
- **The footer in Quiet.** The pill counts the work as the live line does and says `3 agents`, not `3 working`.
  It shows only while the reader has scrolled the live line out of view. The pill fades in over 200 ms as the line
  leaves the view, and as the reader comes back the pill fades out and the line fades in. With animations off,
  both change at once.
- **Medium folds as TypeScript's Low, and High as its Medium.** Compactions still open by default at High.
- **`session.details`** (`<leader>d`, the palette's `Toggle details`) works at every level. In Quiet it shows the
  hidden work: each run is one open activity group, with its reads and instructions open and its thoughts folded
  unless thinking shows. At Medium and High it opens every fold except the thoughts. Pressed again, it folds them.
  Each press drops the reader's own folds, except those of thoughts and compactions. A view at the bottom stays
  there. Otherwise Quiet keeps the first paragraph in view on its line, and the other levels, or Quiet with no
  paragraph in view, keep the row at the top of the view. Another verbosity, or turning the experiment off, folds the
  work again. Without the experiment, nothing is bound to `<leader>d`.

`parity/component/E.18a-settings.tsx` records TypeScript's Experiments dialog with the `quiet-transcript` entry
added after `session-find`, as the Rust registry lists it (`crates/tui/src/dialogs/experiments.rs`).

## Reason

At Low, a reply that ran many calls, or that its agents woke more than once, used about half its height for count
rows, launch and completion rows, and a footer per message. Quiet keeps the conversation readable and leaves the
work one key away. It is a native-only experiment until it has been in use for some time, so the default levels stay
as in TypeScript.
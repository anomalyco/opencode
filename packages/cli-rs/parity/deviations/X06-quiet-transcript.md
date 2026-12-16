# X06: the `quiet-transcript` experiment

## TypeScript

The TS TUI has three verbosities (`packages/tui/src/routes/session/index.tsx`). Low folds each run of calls into
one activity row and keeps a footer under each reply's messages, Medium groups reads and thoughts, and High opens
the reads and instructions. No command shows or folds the work of a whole level. The prompt footer's pill reads
`⠋ 3 working` while subagents work. The Experiments dialog lists `TUI tools`, `Find in session` and `Rich media`
(`packages/tui/src/component/dialog-experiments.tsx`).

## Rust

Without the experiment, the three levels and the keys are as in TypeScript (the footer pill uses `N agents` in all
modes per X04-subagents-view).

With `experimental["quiet-transcript"]` on in `cli.json` (the Experiments dialog's `Quiet transcript`, off by
default), each level moves one step (`crates/tui/src/routes/session/grouping.rs`):

- **Low is Quiet** (`crates/tui/src/routes/session/quiet.rs`). The transcript shows the prose: prompts, the user's own
  commands and skills, the replies' text, questions, calls that wait on a permission request, errors, retries,
  interruptions, compactions and model switches. The thoughts, calls, agent reports and instructions between them are
  hidden, and so are the footers, except that an error or a retry keeps its notice and an interruption keeps an
  `Interrupted` row. While the session or its background work runs, the newest reply ends in a live line driven by the
  trimmed `Living 3×3 + Quiet Ink` indicator (`crates/ui/src/motion/{activity,kitty_sprite,oklab}.rs`, `Balanced`
  18–78% neutral ink, −20% label wave with a 4.5:1 WCAG contrast floor at full opacity (dots modulate 18–78% alpha over that floored ink), amber warning ink only for `Retry` and
  `NeedsYou`, `0.67×` loop periods, and 300 ms cross-blending between settled states): what the session does
  (`Thinking`, `Running command`, `Editing`, `Compacting`) and its most pressing background work
  (`Running command · 3 agents`, `Waiting for 2 agents`, `1 script running`). On terminals that pass `frame::ring`'s
  Kitty `U=1` Unicode placeholder rule (Ghostty, kitty `>= 0.28`, and tmux directly around them with
  `allow-passthrough` and `RGB`, including when OSC 66 `EXPLICIT_WIDTH` is advertised since OpenTUI 0.9.14 /
  `opentui#2268` leaves single-cell `U+10EEEE` placeholders unwrapped) and while no translucent backdrop dims the screen, the mark renders as a
  4×4 SSAA 3×3 pixel grid in a single cell (swap mode, image IDs `0x80_0000..=0xff_ffff` disjoint from the context ring's
  `0x40_0000..=0x7f_ffff`, deleted with `a=d,d=I` on hide, theme/cell change, foreground release, drop, and TUI exit).
  Everywhere else (and while dimmed under a dialog or floating sidebar), it falls back to standard 80 ms Braille for the
  five working states, amber `↻` for retry, and amber `!` for pending questions. With `animations: false`, it renders a
  static deterministic frame with no tick timer. Once the reply rests, nothing takes the line's place. The live line
  shows at once. It changes or goes only after the change held for 400 ms and the line showed for 400 ms, and at most
  800 ms after the change began, so a short gap between steps does not make it blink; with animations on, a settled
  finish fades out softly over 280 ms before hiding the row. A permission request or question in the session's subtree
  hides it at once (cancelling any fade-out). Nothing else in the transcript spins. A
  click on the line opens the session popup on the tab of the work it counts. While the rows are shorter than the view,
  older pages load until they fill it.
- **The footer in Quiet.** The pill counts the work as the live line does and says `3 agents` (as in all modes,
  keeping the compact `SPINNER_FRAMES_LOW` spinner alongside the context ring).
  It shows only while the reader has scrolled the live line out of view. The pill fades in over 200 ms as the line
  leaves the view, and as the reader comes back the pill fades out and the line fades in. With animations off,
  both change at once.
- **Medium folds as TypeScript's Low, and High as its Medium.** Compactions still open by default at High.
- **`session.details`** (`<leader>d`, the palette's `Toggle details`) works at every level. In Quiet it shows the hidden
  work: each run is one open activity group, with its reads and instructions open and its thoughts folded unless
  thinking shows. It also shows each reply's footer in full, `Build · Model · 12s`, with `interrupted` and the rate
  where TypeScript shows them. At Medium and High it opens every fold except the thoughts. Pressed again, it folds them,
  and Quiet hides its footers again. Each press drops the reader's own folds, except those of thoughts and compactions.
  A view at the bottom stays there. Otherwise Quiet keeps the first paragraph in view on its line, and the other levels,
  or Quiet with no paragraph in view, keep the row at the top of the view. Another verbosity, or turning the experiment
  off, folds the work again. Without the experiment, nothing is bound to `<leader>d`.

`parity/component/E.18a-settings.tsx` records TypeScript's Experiments dialog with the `quiet-transcript` entry
added after `session-find`, as the Rust registry lists it (`crates/tui/src/dialogs/experiments.rs`).

## Reason

At Low, a reply that ran many calls, or that its agents woke more than once, used about half its height for count
rows, launch and completion rows, and a footer per message. Quiet keeps the conversation readable and leaves the
work one key away. It is a native-only experiment until it has been in use for some time, so the default levels stay
as in TypeScript.
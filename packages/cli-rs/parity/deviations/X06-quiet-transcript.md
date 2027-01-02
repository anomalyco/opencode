# X06: quiet transcript

## TypeScript

The TS TUI has three verbosities (`packages/tui/src/routes/session/index.tsx`). Low folds each run of calls into
one activity row and keeps a footer under each reply's messages, Medium groups reads and thoughts, and High opens
the reads and instructions. No command shows or folds the work of a whole level. The prompt footer's pill reads
`⠋ 3 working` while subagents work. The Experiments dialog lists `TUI tools`, `Find in session`,
`Terminal result badges` and `Rich media` (`packages/tui/src/component/dialog-experiments.tsx`).

## Rust

The Rust client uses Quiet transcript unconditionally; the `quiet-transcript` experiment that introduced it is
graduated (X02-new-designs-graduated). A `cli.json` that still names `experimental["quiet-transcript"]` is read and
written unchanged, and either value has no effect. Each verbosity level moves one step
(`crates/tui/src/routes/session/grouping.rs`):

- **Low is Quiet** (`crates/tui/src/routes/session/quiet.rs`). The transcript shows the prose: prompts, the user's own
  commands and skills, the replies' text, questions, calls that wait on a permission request, errors, retries,
  interruptions, compactions and model switches. The thoughts, calls, agent reports and instructions between them are
  hidden, and so are the footers, except that an error or a retry keeps its notice and an interruption keeps an
  `Interrupted` row. With rich media and `session.folded_media`, the images and videos of hidden calls still show, in
  a strip where the calls ran. While the session or its background work runs, the newest reply ends in a live line driven by the
  trimmed `Living 3×3 + Quiet Ink` indicator (`crates/ui/src/motion/{activity,kitty_sprite,oklab}.rs`, perceptual
  `0.11–0.88` dot mix solved to linear-light RGBA alpha (lifting to `0.98` on the 220 ms arrival impulse), −20% label
  wave with a 4.5:1 WCAG contrast floor at full opacity and a 190 ms left-to-right arrival sweep, amber warning ink only
  for `Retry` and `NeedsYou`, circular 4×4 SSAA micro-dots centered at `y_opt = 0.50`, and 200 ms cross-blending): what the session does
  (`Thinking`, `Running command`, `Editing`, `Compacting`) and its most pressing background work
  (`Running command · 3 agents`, `Waiting for 2 agents`, `1 script running`). On terminals that pass `frame::ring`'s
  Kitty `U=1` Unicode placeholder rule (Ghostty, kitty `>= 0.28`, and tmux directly around them with
  `allow-passthrough` and `RGB`, including when OSC 66 `EXPLICIT_WIDTH` is advertised since OpenTUI 0.9.14 /
  `opentui#2268` leaves single-cell `U+10EEEE` placeholders unwrapped), the mark renders as a
  4×4 SSAA 3×3 pixel grid in a single cell (swap mode, image IDs `0x80_0000..=0xff_ffff` disjoint from the context ring's
  `0x40_0000..=0x7f_ffff`, deleted with `a=d,d=I` on hide, theme/cell change, foreground release, drop, and TUI exit);
  under a translucent dimmed backdrop the sprite dims perceptually (`0.42×`) instead of flashing back to Braille, and
  running rows in the session popup, tab strip/rail, hooked `Spinner`s, and `ActivityLine` share a single 30 fps
  ticker and phase epoch on `ActivitySprites` so every indicator of the same state advances in lockstep with zero phase
  jump on scroll handoff.
  On terminals without Kitty placeholder support, it falls back to standard 80 ms Braille for the
  five working states, amber `↻` for retry, and amber `!` for pending questions. With `animations: false`, it renders a
  static deterministic frame with no tick timer. Once the reply rests, nothing takes the line's place. The live line
  shows at once. It changes or goes only after the change held for 400 ms and the line showed for 400 ms, and at most
  800 ms after the change began, so a short gap between steps does not make it blink; with animations on, a settled
  finish fades out softly over 240 ms before hiding the row. A permission request or question in the session's subtree
  hides it at once (cancelling any fade-out). Nothing else in the transcript spins. A
  click on the line opens the session popup on the tab of the work it counts. While the rows are shorter than the view,
  older pages load until they fill it.
- **The footer in Quiet.** The left-side prompt scanner spinner next to `esc interrupt` is omitted in Quiet because
  the live line above the prompt carries the active indicator. The scrolled-away pill shows whenever Quiet's live line is out of view (and no permission/question dock is open):
  background work (`3 agents`, `2 scripts`, `1 shell`, click opens the popup tab) or, when the session is running with
  no background work, its settled action label and state (`Thinking`, `Running code`, `Editing`, click jumps to the
  bottom via `session.last`). It is hosted natively in `prompt/editor.rs` (and in `subagents/chrome.rs` on child sessions, which likewise omit
  their left-side working spinner in Quiet and composite the pill over the strip's raised surface so only one spinner
  shows at a time) with the same shared `Living 3×3 + Quiet Ink`
  `ActivityLine` (reusing `Frame::activity` without waking the footer plugin on each frame, while `prompt_footer`
  reserves its width). It shows only while the reader has scrolled the live line out of view. The pill fades in over
  200 ms as the line leaves the view, and as the reader comes back the pill fades out and the line fades in. With
  animations off, both change at once.
- **Shared `Living 3×3 + Quiet Ink` spinners.** A per-`App` thread-local hook installed once in `mount_with` routes
  default Braille `Spinner` instances (dialogs, overlays, plugins, tool rows, and the child strip), plus the tab
  strip/rail and session popup rows, through the shared `Frame::activity` multi-color LRU cache at every verbosity,
  falling back to ANSI/Braille on terminals without Kitty placeholders. Users can opt out back to standard Braille
  everywhere via `terminal.spinner` (`"auto"` default, `"braille"` opt-out) in `cli.json` or Settings → Terminal →
  Spinner (`crates/tui/src/dialogs/settings.rs`; no palette command). In `"braille"` mode, spinners emit zero Kitty
  uploads/deletes and skip placeholder capability/tmux polling (the prompt footer's `context_ring` is unaffected);
  toggling `"auto"` ↔ `"braille"` live (from Settings or `cli.json` reload) clears or restarts placeholder sprites
  immediately. TypeScript has no such key and preserves/ignores it like `session.footer_cost`;
  `settings_table_matches_the_typescript_table` skips the row.
- **Folded tool media is opt-in.** TypeScript shows the media of a folded group's tools whenever the transcript shows
  images. Rust keeps it folded with the group unless `session.folded_media` is on (default off; `cli.json` or
  Settings → Session → Folded tool media). Media a reply names is not affected. TypeScript has no such key and
  preserves/ignores it like `session.footer_cost`; `settings_table_matches_the_typescript_table` skips the row.
- **Medium folds as TypeScript's Low, and High as its Medium.** Compactions still open by default at High.
- **`session.details`** (`<leader>d`, the palette's `Toggle details`) is always bound and works at every level. In
  Quiet it shows the hidden work: each run is one open activity group, with its reads and instructions open and its
  thoughts folded unless thinking shows. It also shows each reply's footer in full, `Build · Model · 12s`, with
  `interrupted` and the rate where TypeScript shows them. At Medium and High it opens every fold except the thoughts.
  Pressed again, it folds them, and Quiet hides its footers again. Each press drops the reader's own folds, except
  those of thoughts and compactions. A view at the bottom stays there. Otherwise Quiet keeps the first paragraph in
  view on its line, and the other levels, or Quiet with no paragraph in view, keep the row at the top of the view.
  Switching verbosity folds the work again.

Because the P-APP fixtures were recorded against TypeScript before this shift, `crates/tui/tests/all/app.rs` maps a
recording's `session.verbosity` up by one step (unset/`low` → `medium`, `medium` → `high`) when replaying, so
every transcript checkpoint still compares against TypeScript's cells.

## Reason

At Low, a reply that ran many calls, or that its agents woke more than once, used about half its height for count
rows, launch and completion rows, and a footer per message. Quiet keeps the conversation readable and leaves the
work one key away. Built behind `quiet-transcript` while the design settled, graduated since.

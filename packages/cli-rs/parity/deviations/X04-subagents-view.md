# X04: subagents in one session popup, and a subagent's own chrome

## TypeScript

- `↓` on an empty prompt, or a click on the footer's counts, opens the composer drawer under the transcript in place of
  the prompt (`packages/tui/src/routes/session/composer/`): Subagents, Shell, Scripts (tab id `jobs`, renamed `Jobs`
  in place when an image or video job runs, with `Script`/`Image`/`Video` kind prefix, inline muted model for images,
  and `Job.Progress` before elapsed time; hidden on child sessions) and Terminals tabs, `←`/`→` between them,
  `ctrl+a` for the inactive subagents, and `ctrl+d` interrupts a subagent, kills a shell or cancels a job at once;
  positive-cost Subagents rows show `$X.XX` (or `$X.XX · Running`) on the right. `↓` opens the first busy tab.
- A subagent's session shows the drawer in place of a prompt; `esc` goes to the parent.
- The prompt footer lists every kind of live work after its key:
  `↓ 2 scripts · 1 image · 2 videos · 1 subagent · 1 shell`.
- A subagent's permission prompt offers `Allow once`, `Always allow` and `Reject`, and a parent shows only its own and
  its direct children's requests.
- A finished subagent's notice reads `↳ Explore finished · title`, and the last reply's footer shows once the reply
  ends.

## Rust

- **The popup.** `↓` on the prompt or the transcript, a click on the footer's pill, or `<leader>down` opens one dialog
  over the dimmed session, laid out as `Select` is, with the tabs `Subagents  Shell  Scripts  Terminals` (tab id
  `jobs`, shown while the session itself runs a Code Mode script, image, or video job, and renamed `Jobs` in place
  with `Script`/`Image`/`Video` prefixes, inline muted image model, and `Job.Progress` before the clock while an image
  or video job runs; Terminals while the server offers them) (`crates/tui/src/subagents/popup.rs`). Rows keep the
  popup's `M:SS` / `H:MM:SS` clock (rather than TypeScript's `Ns` / `Locale.duration`) and cap progress at 28 cells while
  reserving at least 12 cells for the title (omitting progress that cannot fit). Unlike TypeScript, the viewed
  session's own jobs tab also appears on a child session so its footer pill click lands on it.
  `←`/`→` and `Tab`/`Shift+Tab` switch tabs on every tab, wrapping. Bare `↓` always opens Subagents; the pill and
  `<leader>down` open their own tab. The `Subagents` tab counts every agent working below the root (`Subagents 31`).
  Subagents lists the whole family as one indented tree (`subagents/tree.rs`, no fold triangles or badge spinners):
  running Code Mode scripts appear inline as open `Script` rows under their owning session (root or child) with
  `agent()` children nested beneath them via `codemodeAgent.runID`, and a running script keeps the popup opening in
  `Active` even with no active subagents. Open idle `agent.start()` workers stay visible in `Active` without counting
  toward `N agents`. What works or asks comes first, each row keeps its own clock or state, `space` folds a session or
  script branch (whose badge counts the agents it hides, `N agents`, or `N scripts` when only scripts sit beneath a
  folded session, and the footer switches to `space expand`), the model and variant show whenever the title still keeps
  up to 24 cells beside them, typing filters (matching running scripts too), `ctrl+f` lists the failed rows and
  `ctrl+a` every row (the same key again goes back). `Enter` on a script row (in `Subagents` or `Scripts`/`Jobs`)
  opens the `execute` code viewer with a `Running` header status, lazy-fetching the owning session's messages when not
  yet loaded; `esc` returns to the popup on the same tab. Positive-cost session rows show `$X.XX · ` (muted, or the
  focused foreground) before the row's status or clock badge, omitted when zero or while armed. `ctrl+d` arms the
  selected row and says what else works below it; a second `ctrl+d` stops it and everything below, deepest first. A
  shell is killed and a standalone job (including a script with no running agents below) cancelled on the first
  `ctrl+d`; a script with running agents below arms twice (`ctrl+d again to stop + N below`) and cancels the job on the
  second. `esc` clears a filter, then closes. The footer band reads `key label`: `ctrl+f failed  ctrl+a all` on the left, the selected row's
  `space fold  ctrl+d stop` on the right. A short list keeps room for six rows on a terminal of 20 rows or more. The
  queued dock stays under the popup.
- **A subagent's chrome.** A subagent's session has no prompt (`subagents/chrome.rs`). A one-row breadcrumb heads it
  (`Parent › Title` at depth 1, `… › Parent › Title` deeper; the parent clickable; `k/N` among its siblings), and a
  one-row strip stands in the prompt's place between the prompt box's half-cell caps, its bottom cap on the screen's
  last row: the state (a scanner while it works, omitted in Quiet per X06-quiet-transcript, `✓ done 0:12`, `✕ failed`, `■ stopped`, `! needs permission`), the
  model and provider, the root's own footer surface for this session, and `ctrl+d stop  esc back`. `esc` and `↑` go
  to the parent, `←` and `→` to its siblings, and `ctrl+d` twice stops it and what works below it. A dock that asks
  keeps `esc`, and the strip then says `esc reject`.
- **Keys.** The popup and the child strip use fixed keys: `ctrl+d`, `space`, `←`/`→` and `Tab`/`Shift+Tab`. The native
  client no longer reads the shared keymap's `composer.subagent.*`, `composer.shell.*`, `composer.script.*` and
  `composer.terminal.*` keybind names, so rebinding them changes nothing.
- **The footer.** One pill for the most pressing work and no key, counting every agent working below the session at
  any depth via `agents_below` / `working_below` (including unloaded subagents counted once through their jobs, while
  the session route discovers each working session's children across `family.subtree(id)` once via `discover_working`,
  bounded to 16 per call): `⠖ 3 agents` while subagents work (in all
  modes, matching Quiet's live line and the `Subagents` tab), else the session's own background jobs (`⠖ 2 scripts`,
  `⠖ 1 image`, `⠖ 2 videos`, or `⠖ 3 jobs` when mixed), else `⠖ 1 shell` (`plugins/prompt_footer.rs`). Because
  `GET /api/session/active` returns only bare `SessionID`s without `parentID` across all roots, `discover_working`
  intentionally avoids crawling settled historical children or unknown active sessions on unrelated roots; on a cold
  attach with `subagent_join=false` and depth ≥ 3 where every intermediate ancestor (`A`, `B`) already settled while
  a deeper descendant (`C`) still runs without a loaded job under the root, `C` is not counted until an ancestor is
  synced (note `subagent_join=true` is now the default in local/dev per `#71501`). A click opens the popup on its tab
  (`jobs` for scripts, images, and videos). Its spinner and the popup's use `Living 3×3 + Quiet Ink` on terminals with
  Kitty placeholder support (X06-quiet-transcript) and fall back to `SPINNER_FRAMES_LOW`, the usual ten steps one dot
  row lower, so the glyph sits on the line of the text beside it (`crates/ui/src/motion/spinner.rs`).
- **Asks.** The permission and form docks show the requests of the viewed session and of every session below it, at
  any depth, with `1 of N` and where a request came from (`Explore · Parent › Title`). A request from below adds a
  last choice, `View`, which opens the asker's session and leaves the request waiting (`routes/session/permission.rs`,
  `form.rs`).
- **The transcript.** A finished subagent's notice reads `✓ Explore: title` (`✕` when it failed, `■` when it stopped)
  (`messages/skill.rs`). The last reply's footer (`Build · model · 1.0s`) waits while the session's subagents still
  work and will report back (`messages/footer.rs`). At Medium verbosity (classic Low, X06-quiet-transcript), consecutive delegations fold into one
  `→ Launched 3 agents` or `→ Script: 50 agents, 40 llm` line (`grouping.rs`).

The P-APP recordings of the composer and a subagent allow this deviation's cells: `E.13b/*`, `P.1/composer-top` and
`E.7b/notices`. With the popup open, every cell can differ, since it dims the screen. `E.13b/composer` and
`E.13b/scripts` also allow their requests to differ: the first `ctrl+d` arms rather than stops, and the popup lists the
children of working sessions (their metadata only). `E.13b/shell-cut` and `E.13b/shell-pages` open the picker with a
click on the footer's `1 shell`, which opens Shell in both clients, so the shell output dialog still compares. The
popup's keys are tested in `crates/tui/tests/all/composer.rs`.

## Reason

A session that runs hundreds of subagents, Code Mode workers among them, did not fit a five-row drawer that took the
prompt's place, and a subagent's session read as one the user could type into. The popup has room for the whole
family, folds it, finds a row by typing, and stops a branch with what runs below it; the child's chrome says where it
sits in the family and what it is doing without a prompt. One pill keeps the footer quiet while the popup's tabs carry
the rest.

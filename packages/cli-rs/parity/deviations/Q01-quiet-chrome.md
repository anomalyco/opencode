# Q01: quiet chrome

The Rust client shows less around the prompt than TypeScript does and lets the side panels hide: the `quiet-chrome` and
`drawer-slide` experiments, graduated as X02-new-designs-graduated describes. A `cli.json` that still names them is
read and written unchanged, and either value has no effect. In a session only: the home screen keeps TypeScript's
footer, with the directory and branch.

The P-APP comparisons keep TypeScript's row under the footers blank under the route (below), except on a plugin route,
which fills the screen in TypeScript too, so a route lays out as TypeScript's does at the recorded height. In a session
they leave out the footer's row, which differs by design, and the row under it (`crates/tui/tests/all/app.rs`,
`footer_masked`). A few recordings that row does not fit run without it or allow the cells it moves (`fit`): the
terminal, whose PTY gets the whole height and whose session leaves out its prompt's rows of the session column, a
narrow home screen (under 44 columns, where TypeScript hides the home footer and its blank row too), a plugin's line under the home footer, and the fullscreen diff viewer. What those rows no longer compare in a session: the
footer's hints, usage, live items, goal and its slot plugins. The model picker and slash list differ too:
E16-model-picker and X03-automations-dialog.

## No row under the footer

- TypeScript: a blank row stays below the session's prompt footer (`packages/tui/src/routes/session/index.tsx:1674`),
  the sidebar (`packages/tui/src/routes/session/sidebar.tsx:27`), the docked diff viewer's footer, and the home
  footer (`packages/tui/src/feature-plugins/home/footer.tsx:86`).
- Rust: each footer is the screen's last row (`crates/tui/src/routes/session/mod.rs`, `routes/session/sidebar.rs`,
  `plugins/diffs/view.rs`, `plugins/home_footer.rs`); the transcript, the sidebar and the diff take the row.
- Reason: the row held nothing.

## No directory and branch in a session

- TypeScript: the prompt footer shows `directory:branch` while the session is idle
  (`packages/tui/src/component/prompt/index.tsx:1786-1807`).
- Rust: the label is empty in a session (`crates/tui/src/prompt/editor.rs`, `shows_location`). "Working directory" in
  the palette opens the menu a click on it opened. The spinner and
  `esc interrupt` still take its place while a reply runs.
- Reason: the directory and branch change rarely; the sidebar's footer shows them.

## Items parted by two spaces; `ctrl+p commands` keeps its place

- TypeScript: the footer parts its items by ` · `, progressively sheds lower-priority extras (`$X.XX sub`, then
  `X% cache`) before core context and cost, and tries keeping the palette hint while shedding extras before dropping
  the hint (`packages/tui/src/feature-plugins/prompt/footer.tsx:36-76, 174-195`).
- Rust: two spaces part the items, as the row's own gap does: `⠖ 6 agents  ◕ 694k  ctrl+p commands`
  (X04-subagents-view). The live work keeps its room, the palette hint takes what fits beside them, and the indicator gets the rest, so on
  a narrow screen the indicator's parts go before the hint (`crates/tui/src/plugins/prompt_footer.rs`, `view`).
  `shift+tab agents` shows while nothing else does and goes before the palette hint. With `prompt.hints` off, both
  hints go. A hint whose command has no key, such as `"agent.cycle": "none"`, goes too, where TypeScript shows its
  bare label, `agents`, on the home screen and in a session before its first reply.
- Reason: the palette key is the one a new user needs to find everything else.

## A context indicator: a ring and compact tokens, the percent only near full

- TypeScript: the footer shows `429.0K (43%) · $3,108.02 · 99.5% cache · $0.45 sub` (omitting cache on cold start and
  `sub` on child sessions or zero descendant spend) (`packages/tui/src/feature-plugins/prompt/footer.tsx:36-55`).
- Rust: `◑ 429k` (`indicator`, `ring`, `compact`), or `◑ 429k $3.1k` with `session.footer_cost` on at 60+ columns (only
  the single total session cost, below). The ring `○◔◑◕●` fills to the nearest quarter of the context. The percent
  follows it only from 80%, in the warning role, and from 95% in the error role: `◕ 86% 172k`. Both prompt cache hit
  rate and the subagent spend breakdown stay out of the inline footer; they show only in the indicator's hover tooltip
  (`99.5% cached` or `cold start · 0% cached`, and `$0.45 subagents`, below) and the sidebar's Context section. While
  the session's sidebar shows its Context section (`opencode.sidebar.context` active and mounted), the indicator shows
  the ring only. The footer learns this from a claim of its own in `sidebar.content` that draws nothing (`PROBE`); a
  plugin that lists the slot's claims sees it. In a short row the indicator drops cost, then tokens, then percent, then
  ring (`fitted_in`).
- Reason: a number shows in the footer only when it needs attention, and a fact is on screen once. The sidebar's
  Context section keeps the exact count, percent, cache hit / cold-start line, cost, and subagent spend.

## The ring is an image where the terminal is seen to show one

- TypeScript: no ring.
- Rust: a one-cell image of the exact percent (`crates/tui/src/frame/ring.rs`): as a kitty Unicode placeholder in
  Ghostty and, with `allow-passthrough` and `RGB`, in tmux around Ghostty or kitty; through OpenTUI's direct placement
  in kitty. Everywhere else, and under a dialog, the quarter glyph. A terminal that answers the kitty graphics query
  without being one of these gets the glyph: xterm.js (VS Code) answers it and shows no such image, so the cell
  would be empty. `session.context_ring` is gone; a `cli.json` that still sets it is read without error.
- Reason: a plain ring beats an empty one.

## The indicator tells its numbers on hover and floats the sidebar on a click

- TypeScript: the footer's usage is plain text.
- Rust: hovering the indicator shows a tooltip over the footer (clamped to the terminal width),
  `694k of 1.0M context (69%)`, the cache line (`99.5% cached` or `cold start · 0% cached`) when caching is
  supported, `$3,108.42 this session`, and `$0.45 subagents` for positive root descendant spend (`words`, `tip`); it
  takes `text.base` on hover. A click runs `session.sidebar.toggle`
  with the input `float`: a hidden sidebar floats over the transcript (see below), and a shown one hides.
- Reason: the sidebar holds every fact the prompt footer leaves out, one click away.

## The session's cost is a setting, rounded

- TypeScript: the footer always shows the session's exact cost after the context, plus the root session's exact
  descendant cost as `$X.XX sub`.
- Rust: in the indicator itself, only the single total session cost shows, and only with `session.footer_cost` on in
  `cli.json`, "Session cost" in the settings dialog's Session category (`crates/tui/src/dialogs/settings.rs`; no
  palette command). Both prompt cache hit rate and the subagent spend breakdown stay out of the inline footer, showing
  only with the exact total in the indicator's hover tooltip and the sidebar's Context section. When positive and the
  terminal is at least 60 columns wide, the total follows the tokens (`429k $3.1k`), rounded with `short_money`: cents
  under $100, whole dollars from $100, thousands with one decimal from $1,000 and without from $100,000 (`$4.31`,
  `$312`, `$3.1k`, `$120k`); below 60 columns it is omitted. Plugins read the
  setting as `session.footer_cost`, read-only. TypeScript has no such key; it decodes a `cli.json` that holds it
  and keeps it when it writes. `settings_table_matches_the_typescript_table` skips the row.
- Reason: a running total is not something a person acts on at a glance; those who want it can keep it.

## The vertical tabs can hide

- TypeScript: the vertical rail shows whenever tabs are on and one is open (`packages/tui/src/app.tsx:1492`); only
  turning tabs off or the horizontal strip removes it.
- Rust: `session.tabs.toggle`, on `<leader>v` and in the palette as "Hide tabs" or "Show tabs", hides the
  rail (`crates/tui/src/frame/mod.rs`, `toggle_rail`). Hidden, it takes no column; the tabs stay on and open, and
  the tab keys still switch sessions. The first hide ever shows a toast that names the key, with a "Show tabs"
  action. The key is the command's own default; the generated key table, which mirrors TypeScript's, does not list
  it, so `keybinds` cannot rebind it yet.
- Reason: the rail is navigation most turns do not need on screen.

## Each side panel has one bar: drag to resize or hide, click to hide or show

- TypeScript: the rail's handle resizes the tabs and a double click resets their width
  (`packages/tui/src/ui/pane-resize.ts`); the sidebar has a fixed width of 42 columns and no handle.
- Rust: the tabs and the sidebar each have one handle on their inner edge (`crates/tui/src/frame/resize.rs`,
  `Collapse`). A drag resizes the panel; past the collapse point, a rail under 3 columns or a sidebar under 18, the
  panel hides while the drag lasts, and the release keeps what shows. A click on a shown panel's handle hides it.
  A hidden panel's handle waits at the screen's edge, where a click or a drag out shows it. The double-click reset
  is gone. The sidebar is 36 to 72 columns wide and leaves the session its preferred 64 where the terminal allows
  (`layout::clamp_sidebar_width`). It docks while the session keeps as much room beside it as beside the default
  width at the usual threshold. The sidebar's handle does not show in a subagent's session, or while a plugin panel
  or a terminal takes the right side.
- Reason: hiding is part of sizing a panel, and a bar the pointer can find is easier than a key to remember.

## Hiding the tabs re-lays the sidebar out

- TypeScript: the sidebar's `auto` placement follows the room left beside the tabs.
- Rust: the sidebar lays itself out again when its row's width changes, not only when the terminal is
  resized, so hiding the tabs docks an `auto` sidebar as soon as there is room
  (`crates/tui/src/routes/session/sidebar.rs`, `mount`).
- Reason: the room the tabs leave is the room the sidebar's `auto` reads.

## Showing and hiding the sidebar is layout, not config

- TypeScript: when wide enough to dock, the sidebar toggle writes `session.sidebar` (`hide` or `auto`) to the user's
  config (`packages/tui/src/component/session-frame.tsx:125`), and the palette calls it "Toggle sidebar"
  (`packages/tui/src/config/keybind.ts:96`).
- Rust: when wide enough to dock, the toggle and the handle keep the same value in the TUI's `layout` storage
  (below), which the sidebar reads before the config (`crates/tui/src/routes/session/sidebar.rs`, `setting`). The
  config is left as it is. A later change of `session.sidebar`, from the settings dialog or the file, clears that
  value, so the setting takes effect until the next toggle (`frame::follow_sidebar_setting`). The palette says "Show
  sidebar" or "Hide sidebar".
- Reason: a quick hide is not a permanent, global preference edit, and a title should say what the command will do.

## The sidebar floats from the indicator

- TypeScript: the sidebar docks beside the transcript when the terminal is wide and overlays it otherwise
  (`packages/tui/src/component/session-frame.tsx:110,302`).
- Rust: a click on the footer's indicator floats the hidden sidebar over the transcript at any width (the
  overlay, which no layout state records). A click outside it, Escape, or a terminal or plugin panel that opens
  closes it and gives the prompt its input back. A click outside also closes a sidebar the key opened as an
  overlay. `<leader>b` docks or hides as before. A floating sidebar takes no column, so the transcript keeps its
  wrap width.
- Reason: a look should not re-wrap the transcript or change the saved layout.

## The floating sidebar slides in

- TypeScript: panels show and hide at once.
- Rust: the floating sidebar slides in from the right edge in 4 steps over
  96 ms, easing out, on the app's animation clock (`crates/tui/src/frame/slide.rs`). Closing slides it back out;
  Escape or a click during the slide out lands it at once, and a close during the slide in turns it back. The
  transcript does not move: the panel is translated, not laid out again. With `animations` off, and where the
  terminal does not show frames whole (no synchronized output, a remote link, or a multiplexer, as OpenTUI reports
  them), it appears and goes at once. Docking and hiding with the key or the handle never slide.
- Reason: a floating panel should be seen to arrive from its edge; it only slides where it cannot tear.

## Rust-only `layout` keys

TypeScript's `layout` storage holds `verticalTabsWidth` (`packages/tui/src/app.tsx:559`) and `paneWidth`
(`packages/tui/src/component/session-frame.tsx:42`). The Rust client also writes:

- `tabsHidden`: whether the vertical tabs are hidden.
- `tabsHiddenHinted`: set once the first hide has shown its toast.
- `sidebar`: `hide` or `auto`, the sidebar's shown state, read before `session.sidebar` in the config.
- `sidebarWidth`: the sidebar's width, 36 to 72 columns.

The TypeScript store keeps keys it does not know when it writes (`packages/tui/src/context/storage.tsx:72-80`), so
neither client loses the other's.
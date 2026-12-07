# Q01: quiet chrome

The `quiet-chrome` experiment, off by default, shows less around the prompt and lets the side panels hide. The
TypeScript TUI has no such experiment, and with it off the Rust client draws what TypeScript draws. It applies in a
session only: the home screen and the prompt box are as with it off. Delete this file with the experiment.

## The Experiments dialog lists `quiet-chrome` and `drawer-slide`

- TypeScript: `packages/tui/src/component/dialog-experiments.tsx:19-36` lists `new-designs`, `client-mcp` and
  `session-find`.
- Rust: `crates/tui/src/dialogs/experiments.rs` also lists "Quiet chrome" and "Sliding drawers". The
  `E.18a/experiments` fixtures are recorded with both entries added to the TypeScript registry
  (`parity/component/E.18a-settings.tsx`).
- Reason: the experiments are the Rust client's own. Plugins read them as the settings `experimental.quiet-chrome`
  and `experimental.drawer-slide` (`crates/tui/src/plugins/host.rs`), read-only, so the built-in footer can follow
  them.

## No directory and branch at rest

- TypeScript: the prompt footer shows `directory:branch` while the session is idle
  (`packages/tui/src/component/prompt/index.tsx:1786-1807`).
- Rust, quiet: the label is empty while idle (`crates/tui/src/prompt/editor.rs`, `refresh`). The spinner and
  `esc interrupt` still take its place while a reply runs.
- Reason: the directory and branch change rarely; the sidebar's footer shows them.

## No row under the footer

- TypeScript: the session column keeps a blank row below the prompt footer
  (`packages/tui/src/routes/session/index.tsx:1674`).
- Rust, quiet: the footer is the column's last row (`crates/tui/src/routes/session/mod.rs`).
- Reason: the row held nothing.

## Items parted by two spaces; `ctrl+p commands` keeps its place

- TypeScript: the footer parts its items by ` · `, and drops the palette hint before the usage when the row is short
  (`packages/tui/src/feature-plugins/prompt/footer.tsx:36-58`).
- Rust, quiet: two spaces part the items, as the row's own gap does: `↓ 6 subagents  ◕ 694k  ctrl+p commands`. The
  live items keep their room, the palette hint takes what fits beside them, and the indicator gets the rest, so on
  a narrow screen the indicator's parts go before the hint (`crates/tui/src/plugins/prompt_footer.rs`, `view`).
  `shift+tab agents` shows where it shows with the experiment off and goes before the palette hint. With
  `prompt.hints` off, both hints go, as without the experiment.
- Reason: the palette key is the one a new user needs to find everything else.

## A context indicator: a ring and compact tokens, the percent only near full

- TypeScript: the footer shows `429.0K (43%) · $3,108.02` (`packages/tui/src/feature-plugins/prompt/footer.tsx:36-43`).
- Rust, quiet: `◑ 429k` (`indicator`, `ring`, `compact`). The ring `○◔◑◕●` fills to the nearest quarter of the
  context. The percent follows it only from 80%, in the warning role, and from 95% in the error role: `◕ 86% 172k`.
  While the session's sidebar shows its Context section (`opencode.sidebar.context` active and mounted), the
  indicator shows the ring only. The footer learns this from a claim of its own in `sidebar.content` that draws
  nothing (`PROBE`); a plugin that lists the slot's claims sees it. In a short row the indicator drops the cost,
  then the tokens, then the percent, then the ring (`fitted_in`).
- Reason: a number shows when it needs attention, and a fact is on screen once. The sidebar's Context section keeps
  the exact count, percent and cost.

## The indicator tells its numbers on hover and floats the sidebar on a click

- TypeScript: the footer's usage is plain text.
- Rust, quiet: hovering the indicator shows a tooltip over the footer, `694k of 1M context (69%)` and
  `$3,108.42 this session` (`words`, `tip`); it takes `text.base` on hover. A click runs `session.sidebar.toggle`
  with the input `float`: a hidden sidebar floats over the transcript (see below), and a shown one hides.
- Reason: the sidebar holds every fact the quiet footer leaves out, one click away.

## The session's cost is a setting, rounded

- TypeScript: the footer always shows the session's exact cost after the context.
- Rust, quiet: the cost shows only with `session.footer_cost` on in `cli.json`, "Session cost" in the settings
  dialog's Session category (`crates/tui/src/dialogs/settings.rs`; no palette command). It follows the tokens,
  rounded: cents under $100, whole dollars from $100, thousands with one decimal from $1,000 and without from
  $100,000 (`$4.31`, `$312`, `$3.1k`, `$120k`; `short_money`). Below 60 columns it goes first. Plugins read the
  setting as `session.footer_cost`, read-only. TypeScript has no such key; it decodes a `cli.json` that holds it
  and keeps it when it writes. `settings_table_matches_the_typescript_table` skips the row.
- Reason: a running total is not something a person acts on at a glance; those who want it can keep it.

## The context ring can be drawn finer, by setting

- TypeScript: no ring.
- Rust, quiet: `session.context_ring` in `cli.json`, "Context ring" in the settings dialog's Session category, picks
  how the ring is drawn. `quarters`, the default, is the ring above. `slices` draws the nine Nerd Font
  `md-circle_slice` glyphs, nearest eighth; it needs a Nerd Font. `pixels` draws a one-cell image at the exact
  percent: a thick ring whose arc fills from 12 o'clock over a faint track, at the cell's pixel size, in the tokens'
  colour, lit on hover, and in the warning and error colours from 80 and 95 percent (`ring_arc`). Where no image
  shows, `pixels` draws the quarters. Plugins read the setting as `session.context_ring`, read-only;
  `settings_table_matches_the_typescript_table` skips the row, as for `session.footer_cost`.
- Where the image shows (`crates/tui/src/frame/ring.rs`, `decide`):
  - As a kitty graphics Unicode placeholder, text in the cell, in a terminal that answered the graphics query, named
    itself kitty (0.28 on) or Ghostty in XTVERSION, takes 24-bit colour, and gets no explicit-width text from
    OpenTUI: Ghostty. Also inside tmux when tmux names its client kitty or Ghostty (`client_termtype`), gives it
    `RGB`, and has `allow-passthrough` on; the host sends the images through tmux's passthrough. The host sends each
    image once, with a virtual placement, and the cell's foreground colour carries its id.
  - Through OpenTUI's direct placement in other terminals that answer the graphics query outside a multiplexer: kitty
    from 0.40, WezTerm, Konsole.
  - Nowhere else: tmux without passthrough, screen, Zellij, and terminals without kitty graphics draw the quarters.
- Known limits:
  - While a dialog, the lost connection's overlay or the sidebar over the transcript dims the footer, `pixels` draws
    the quarters (`dimmed`). An image does not dim with the text: OpenTUI keeps a placeholder's foreground, which is
    the image id, and cuts a directly placed image out of the cells such a layer covers.
  - With the direct placement the footer makes only the ring it shows and those a step of the percent by one or a
    hover would show next, which sit decoded in a hidden row. On a bigger jump the cell keeps the ring it showed
    until the new one has decoded: an image node of any plugin keeps its picture while a new one of the same size
    decodes (`crates/plugin/src/reconcile.rs`, `ImageNode`).
  - The quarters show for about 150 ms at start, until the terminal has answered; the host watches for the answers
    and the cell size after start and after each resize, which OpenTUI reports as no event.
  - kitty run directly gets the direct placement: OpenTUI writes every cell that is not ASCII inside an explicit
    width (OSC 66) where the terminal takes it, kitty from 0.40, and kitty draws no placeholder inside one. A request
    is with OpenTUI's maintainers.
  - The footer learns an image's id by reading the setting `session.context_ring.image.<percent>.<#rrggbbaa>`, and
    that read sends the image. The host answers it only to the built-in footer, which a call's scope names
    (`Host::read_by`); any other plugin, an external one of the footer's ID included, reads nothing. It is a stopgap:
    the plugin interface has no way for a one-cell image node to ask the host for a placeholder.
- Reason: the quarters can be 12 points off; slices halve that, and the image shows the percent as it is.

## The vertical tabs can hide

- TypeScript: the vertical rail shows whenever tabs are on and one is open (`packages/tui/src/app.tsx:1492`); only
  turning tabs off or the horizontal strip removes it.
- Rust, quiet: `session.tabs.toggle`, on `<leader>v` and in the palette as "Hide tabs" or "Show tabs", hides the
  rail (`crates/tui/src/frame/mod.rs`, `toggle_rail`). Hidden, it takes no column; the tabs stay on and open, and
  the tab keys still switch sessions. The first hide ever shows a toast that names the key, with a "Show tabs"
  action. The key is the command's own default; the generated key table, which mirrors TypeScript's, does not list
  it, so `keybinds` cannot rebind it yet.
- Reason: the rail is navigation most turns do not need on screen.

## Each side panel has one bar: drag to resize or hide, click to hide or show

- TypeScript: the rail's handle resizes the tabs and a double click resets their width
  (`packages/tui/src/ui/pane-resize.ts`); the sidebar has a fixed width of 42 columns and no handle.
- Rust, quiet: the tabs and the sidebar each have one handle on their inner edge (`crates/tui/src/frame/resize.rs`,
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
- Rust, quiet: the sidebar lays itself out again when its row's width changes, not only when the terminal is
  resized, so hiding the tabs docks an `auto` sidebar as soon as there is room
  (`crates/tui/src/routes/session/sidebar.rs`, `mount`).
- Reason: the room the tabs leave is the room the sidebar's `auto` reads.

## Showing and hiding the sidebar is layout, not config

- TypeScript: the sidebar toggle writes `session.sidebar` (`hide` or `auto`) to the user's config
  (`packages/tui/src/component/session-frame.tsx:123`), and the palette calls it "Toggle sidebar"
  (`packages/tui/src/config/keybind.ts:96`).
- Rust, quiet: the toggle, the handle and Escape on the overlay keep the same value in the TUI's `layout` storage
  (below), which the sidebar reads before the config (`crates/tui/src/routes/session/sidebar.rs`, `setting`). The
  config is left as it is. A later change of `session.sidebar`, from the settings dialog or the file, clears that
  value, so the setting takes effect until the next toggle (`frame::follow_sidebar_setting`). The palette says "Show
  sidebar" or "Hide sidebar".
- Reason: a quick hide is not a permanent, global preference edit, and a title should say what the command will do.

## The sidebar floats from the indicator

- TypeScript: the sidebar docks beside the transcript when the terminal is wide and overlays it otherwise
  (`packages/tui/src/component/session-frame.tsx:110,302`).
- Rust, quiet: a click on the footer's indicator floats the hidden sidebar over the transcript at any width (the
  overlay, which no layout state records). A click outside it, Escape, or a terminal or plugin panel that opens
  closes it and gives the prompt its input back. A click outside also closes a sidebar the key opened as an
  overlay. `<leader>b` docks or hides as before. A floating sidebar takes no column, so the transcript keeps its
  wrap width.
- Reason: a look should not re-wrap the transcript or change the saved layout.

## The floating sidebar slides in

- TypeScript: panels show and hide at once.
- Rust, with `quiet-chrome` and `drawer-slide`: the floating sidebar slides in from the right edge in 4 steps over
  96 ms, easing out, on the app's animation clock (`crates/tui/src/frame/slide.rs`). Closing slides it back out;
  Escape or a click during the slide out lands it at once, and a close during the slide in turns it back. The
  transcript does not move: the panel is translated, not laid out again. With `animations` off, and where the
  terminal does not show frames whole (no synchronized output, a remote link, or a multiplexer, as OpenTUI reports
  them), it appears and goes at once. Docking and hiding with the key or the handle never slide.
- Reason: an experiment in how a floating panel arrives; it only runs where it cannot tear.

## Rust-only `layout` keys

TypeScript's `layout` storage holds `verticalTabsWidth` (`packages/tui/src/app.tsx:559`) and `paneWidth`
(`packages/tui/src/component/session-frame.tsx:42`). Under `quiet-chrome` the Rust client also writes:

- `tabsHidden`: whether the vertical tabs are hidden.
- `tabsHiddenHinted`: set once the first hide has shown its toast.
- `sidebar`: `hide` or `auto`, the sidebar's shown state, read before `session.sidebar` in the config.
- `sidebarWidth`: the sidebar's width, 36 to 72 columns.

The TypeScript store keeps keys it does not know when it writes (`packages/tui/src/context/storage.tsx:72-80`), so
neither client loses the other's.
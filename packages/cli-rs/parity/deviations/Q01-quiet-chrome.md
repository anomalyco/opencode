# Q01: quiet chrome

The `quiet-chrome` experiment, off by default, shows less around the prompt. The TypeScript TUI has no such
experiment, and with it off the Rust client draws what TypeScript draws. Delete this file with the experiment.

## The Experiments dialog lists `quiet-chrome`

- TypeScript: `packages/tui/src/component/dialog-experiments.tsx:19-36` lists `new-designs`, `client-mcp` and
  `session-find`.
- Rust: `crates/tui/src/dialogs/experiments.rs` also lists "Quiet chrome". The `E.18a/experiments` fixtures
  are recorded with the entry added to the TypeScript registry (`parity/component/E.18a-settings.tsx`).
- Reason: the experiment is the Rust client's own. Plugins read it as the setting `experimental.quiet-chrome`
  (`crates/tui/src/plugins/host.rs`), read-only, so the built-in footer can follow it.

## No directory and branch at rest

- TypeScript: the prompt footer shows `directory:branch` while the session is idle
  (`packages/tui/src/component/prompt/index.tsx:1719-1720`).
- Rust, quiet: the label is empty while idle (`crates/tui/src/prompt/editor.rs`, `refresh`). The spinner and
  `esc interrupt` still take its place while a reply runs.
- Reason: the directory and branch change rarely; the sidebar's footer shows them.

## No `shift+tab agents` hint

- TypeScript: `packages/tui/src/feature-plugins/prompt/footer.tsx:102-111` shows the agent-cycle hint while the
  footer has no usage.
- Rust, quiet: the hint never shows (`crates/tui/src/plugins/prompt_footer.rs`, `view`).
- Reason: the border colour already shows the agent, and the key is in the palette.

## `ctrl+p commands` only before the first prompt

- TypeScript: the palette hint shows whenever it fits (`packages/tui/src/feature-plugins/prompt/footer.tsx:54-58`).
- Rust, quiet: it shows until the session has a user message (`Last::prompted`), and on the home prompt.
- Reason: the palette key never changes; once the user has sent a prompt the hint repeats what they know.

## Compact usage behind a context ring, the percent only near full

- TypeScript: the footer shows `429.0K (43%) · $3,108.02` (`packages/tui/src/feature-plugins/prompt/footer.tsx:36-43`).
- Rust, quiet: `◑ 429k · $3,108.02` (`indicator`, `ring`, `compact`). The ring `○◔◑◕●` fills to the nearest
  quarter of the context. The percent follows it only from 80%, in the warning role, and from 95% in the error
  role: `◕ 86% 172k · $3,140.10`.
- Reason: a number shows when it needs attention. The sidebar's Context section keeps the exact count and
  percent.

## The model row shows only when the next prompt changes

- TypeScript: the prompt box always holds a padding row and the agent, model, provider and variant row
  (`packages/tui/src/component/prompt/index.tsx:1938-1939`).
- Rust, quiet: the row and its padding are hidden while the selected agent, model (whose ID carries the speed)
  and variant are the ones the last reply used, and neither `auto` nor a limit shows (`metadata::settled`,
  `crates/tui/src/prompt/editor.rs`, `refresh`). The row shows before the first reply and after any switch,
  until the next reply ends.
- Reason: a choice the user has not changed is not news. The border colour still shows the agent.

## A box without its model row is balanced

- TypeScript: the prompt box has a blank row above its content and the model row with its spacer below it, then a
  half-height bottom edge (`packages/tui/src/component/prompt/index.tsx:1771,1938`).
- Rust, quiet: while the model row is hidden, the blank row above the content gives way to a half-height top edge
  that mirrors the bottom one, `╻` on the accent bar and then `▄` in the box's colour, so the content has half a
  row above and half a row below (`crates/tui/src/prompt/editor.rs`, `Chrome`). With the row shown, the box is
  today's.
- Reason: hiding the row under the text left the text sitting low in the box.

## No provider in the model row

- TypeScript: the row names the provider after the model (`packages/tui/src/component/prompt/metadata.tsx:79-84`).
- Rust, quiet: the provider is left out.
- Reason: it rarely tells two models apart; the model dialog shows it.

## The variant is not a warning

- TypeScript: the variant shows in the warning colour, bold (`packages/tui/src/component/prompt/metadata.tsx:92-98`).
- Rust, quiet: it shows in `text.base`, as the speed does (`metadata::Row::set`).
- Reason: the feedback roles are for outcomes and status (root `AGENTS.md`, "TUI Theme Tokens"); a variant is a
  choice.

## The usage opens the sidebar

- TypeScript: the footer's usage is plain text.
- Rust, quiet: a click on it runs `session.sidebar.toggle`, and it takes `text.base` on hover.
- Reason: the sidebar holds every fact the quiet footer leaves out, one click away.

## The ring alone while the sidebar shows the usage

- TypeScript: the footer and the sidebar's Context section both show tokens, percent and cost.
- Rust, quiet: while the session's sidebar sections are mounted and `opencode.sidebar.context` is active, the
  indicator shows the ring only. The built-in footer learns this from a claim of its own in `sidebar.content`
  that draws nothing (`crates/tui/src/plugins/prompt_footer.rs`, `PROBE`); a plugin that lists the slot's claims
  sees it.
- Reason: a fact is on screen once.

## Narrow terminals keep the ring

- TypeScript: below the room its layout leaves, the footer drops the whole usage
  (`packages/tui/src/feature-plugins/prompt/footer.tsx:54-58`).
- Rust, quiet: below 60 columns the cost goes, then the tokens once they do not fit; the ring and a percent near
  full stay (`fitted`).
- Reason: the ring is the cheapest sign of how full the context is, and a click on it still opens the rest.

## The vertical tabs can hide

- TypeScript: the vertical rail shows whenever tabs are on and one is open (`packages/tui/src/app.tsx:1492`); only
  turning tabs off or the horizontal strip removes it.
- Rust, quiet: `session.tabs.toggle`, on `<leader>v` and in the palette as "Hide tabs" or "Show tabs", hides the
  rail (`crates/tui/src/frame/mod.rs`, `toggle_rail`). Hidden, it takes no column; the tabs stay on and open, and
  the tab keys still switch sessions. `tabsHidden` in the TUI's `layout` storage keeps the state across sessions
  and restarts, not `cli.json`. The first hide ever shows a toast that names the key, with a "Show tabs" action
  (`tabsHiddenHinted`). The key is the command's own default; the generated key table, which mirrors
  TypeScript's, does not list it, so `keybinds` cannot rebind it yet.
- Reason: the rail is navigation most turns do not need on screen, and hiding it is a layout choice, not a
  setting.

## Showing and hiding the sidebar is layout, not config

- TypeScript: the sidebar toggle writes `session.sidebar` (`hide` or `auto`) to the user's config
  (`packages/tui/src/component/session-frame.tsx:123`), and the palette calls it "Toggle sidebar"
  (`packages/tui/src/config/keybind.ts:96`).
- Rust, quiet: the toggle and Escape on the overlay keep the same value under `sidebar` in the TUI's `layout`
  storage, which the sidebar reads before the config (`crates/tui/src/routes/session/sidebar.rs`, `setting`).
  The config is left as it is. The palette says "Show sidebar" or "Hide sidebar".
- Reason: a quick hide is not a permanent, global preference edit, and a title should say what the command will
  do.

## A mark for the hidden tabs that need the user

- TypeScript: the tabs always show, so their markers are the only sign that another session waits, failed or
  finished unread (`packages/tui/src/component/session-tabs-rail.tsx`).
- Rust, quiet: while the vertical tabs are hidden, the left end of the prompt footer leads with a mark when another
  open tab waits on a permission or a question, failed, or finished unread: the rail's glyph and colour for the most
  pressing of them (`!`, `?`, `•`) and how many need the user, `! 1`, `• 2` (`crates/tui/src/tabs/mod.rs`,
  `attention_mark`). A tab that only works shows nothing. A click on it shows the tabs.
- Reason: hiding the tabs must not hide the one thing they tell you that nothing else on screen does.

## A panel opened by a click floats

- TypeScript: the sidebar docks beside the transcript when the terminal is wide and overlays it otherwise
  (`packages/tui/src/component/session-frame.tsx:110,302`); the tabs rail always docks.
- Rust, quiet: a click on the footer's indicator floats the sidebar over the transcript at any width (today's
  overlay, which no layout state records), and a click on the attention mark floats the hidden rail in an absolute
  layer over the session (`crates/tui/src/frame/mod.rs`, `float_rail`). Escape, a click outside the panel, or
  picking a tab closes it and gives the prompt its input back. `<leader>b` and `<leader>v` dock or hide as
  before. A floating panel takes no column, so the transcript keeps its wrap width.
- Reason: a look should not re-wrap the transcript or change the saved layout.

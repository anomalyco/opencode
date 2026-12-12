# E13: composer rows truncate with a gap before status

**TypeScript.** `SubagentsTab` (`packages/tui/src/routes/session/composer/subagents-tab.tsx:219-257`) lays out each row
with no `gap`, no `truncate` on the title `<text>`, and no `flexShrink={0}` on the `"Running"` `<text>`, so long
subagent titles run straight into the status column and shrink `"Running"` (e.g. `...fiRunnin`). `ShellTab`
(`packages/tui/src/routes/session/composer/shell-tab.tsx:121-141`) also omits `truncate`, hard-clipping long commands
at the right edge. Only `ScriptsTab` (`packages/tui/src/routes/session/composer/scripts-tab.tsx:132-159`) and
`TerminalsTab` (`packages/tui/src/routes/session/composer/terminals-tab.tsx:102-103`) truncate cleanly (`gap={1}`,
`truncate`, `flexShrink={0}`).

**Rust.** Every row of the session popup (`crates/tui/src/subagents/popup.rs`, `draw`), on each of its tabs, cuts its
title or command at the end with `…` before it is set, keeps a 2-column `gap` before its badge, and sets `shrink(0.0)` on
the badge, so long titles never touch or shrink the badge, which keeps the row's right edge (X04-subagents-view).

**Reason.** Defects the TypeScript client shares are fixed in Rust and recorded as deviations; the TypeScript bug is
left alone for now. Rust follows the layout `ScriptsTab` and `TerminalsTab` intend so long subagent titles and shell
commands stay readable without colliding with the status column.

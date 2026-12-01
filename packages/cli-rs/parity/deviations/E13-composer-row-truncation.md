# E13: composer rows truncate with a gap before status

**TypeScript.** `SubagentsTab` (`packages/tui/src/routes/session/composer/subagents-tab.tsx:219-257`) lays out each row
with no `gap`, no `truncate` on the title `<text>`, and no `flexShrink={0}` on the `"Running"` `<text>`, so long
subagent titles run straight into the status column and shrink `"Running"` (e.g. `...fiRunnin`). `ShellTab`
(`packages/tui/src/routes/session/composer/shell-tab.tsx:121-141`) also omits `truncate`, hard-clipping long commands
at the right edge. Only `ScriptsTab` (`packages/tui/src/routes/session/composer/scripts-tab.tsx:132-159`) and
`TerminalsTab` (`packages/tui/src/routes/session/composer/terminals-tab.tsx:102-103`) truncate cleanly (`gap={1}`,
`truncate`, `flexShrink={0}`).

**Rust.** Every composer row (`crates/tui/src/composer/mod.rs:540-561`, shared by `subagents.rs`, `shell.rs`,
`scripts.rs`, and `terminals.rs`) truncates its label (`truncate(true)`, `min_width(0)`), reserves a 1-column `gap`
whenever a status label is present, and sets `shrink(0.0)` on the status text so long titles truncate with `...` and
never touch or shrink `"Running"`.

**Reason.** Defects the TypeScript client shares are fixed in Rust and recorded as deviations; the TypeScript bug is
left alone for now. Rust follows the layout `ScriptsTab` and `TerminalsTab` intend so long subagent titles and shell
commands stay readable without colliding with the status column.

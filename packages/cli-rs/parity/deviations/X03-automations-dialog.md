# X03: `/automations` lists the server's automations

## TypeScript

The TS TUI has no automations UI. The server's `/automation` command reaches the agent's automation tools, and the
seven `/api/experimental/automation` routes are unused (`grep -ri automation packages/tui` finds nothing). The
Experiments dialog lists `New designs`, `TUI tools` and `Find in session`
(`packages/tui/src/component/dialog-experiments.tsx`).

## Rust

`/automations` and the palette's `Automations` open a list of the current directory's project's automations (`crates/tui/src/dialogs/automations/`).
Each row has its name, schedule in words, last run (red when it failed, yellow when skipped) and next run (or
paused, done, expired) in columns that narrow with the terminal. Rows whose last run failed come first, then by next
run, then paused, then done; the order holds while the dialog is open. On a row, space pauses or resumes it, ctrl+r
runs it now, and ctrl+d pressed twice deletes it; a refusal shows on the row. Where the server has the `/automation`
command, ctrl+a opens home with `/automation ` in the prompt, unsent.

Enter opens the automation in the same frame: its last run, its schedule with the next run, and what it does and its
last output, each shortened to fit one screen. `v` shows them whole in the execute dialog, `o` opens the last run's
session, `f` starts a fix session for a failed run, and the row's actions work there too; escape goes back to the
list on that row.

The slash list holds `/automations`, so the P-APP checkpoints that show the list allow its cells (`E.3/complete`,
`E.11b/worktrees`, `E.11b/worktree-delete`, `P.8/select-search`): the name column is one cell wider, and the row
moves the ones below it.

## Reason

Port of automations to the terminal client ("We need to port automations to the terminal UI"), built behind an
experiment while its design settled, graduated since (X02-new-designs-graduated); a `cli.json` that still names it is
read and written unchanged.
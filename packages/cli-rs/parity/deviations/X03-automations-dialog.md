# X03: the `automations` experiment lists the server's automations

## TypeScript

The TS TUI has no automations UI. The server's `/automation` command reaches the agent's automation tools, and the
seven `/api/experimental/automation` routes are unused (`grep -ri automation packages/tui` finds nothing). The
Experiments dialog lists `New designs`, `TUI tools` and `Find in session`
(`packages/tui/src/component/dialog-experiments.tsx`).

## Rust

The Experiments dialog also lists `Automations`, off by default. With it on, `/automations` and the palette's
`Automations` open a list of the current directory's project's automations
(`crates/tui/src/plugins/automations/mod.rs`): sections Active, Paused and Done, each row with its schedule in words
and, on the right, its next run or its problem. On a row, space pauses or resumes it, ctrl+r runs it now, and ctrl+d
pressed twice deletes it. Enter opens its detail: the status, the schedule with the next run, the directory, what
it does and the last output, with keys to open the last run's session, start a fix session, and the row's actions;
escape goes back to the list. Where the server has the `/automation` command, ctrl+n in the list and the row an
empty list shows open home with `/automation ` in the prompt, unsent. With it off there is no command, no palette entry and no request.
`parity/component/E.18a-settings.tsx` records the Experiments dialog with the same registry as Rust, the
`automations` entry added.

## Reason

Port of automations to the terminal client ("We need to port automations to the terminal UI"), built behind an
experiment while its design settles. The TS TUI can take the same experiment id when it adds automations.

# N04: OSC 7577 program resume

A terminal that supports the Program Resume Protocol (OSC 7577) sets `OSC7577_TOKEN` in each pane. A program
signs the command that brings it back with that token, and the protocol forbids passing the token on to children.

TypeScript: `packages/cli/src/index.ts` deletes `OSC7577_TOKEN` at startup, so the service, the server's PTYs and
shell tool, and the session environment from `Env.session()` never get it. The TS TUI does not report a resume
command.

Rust: `env::take_resume_token` takes the token out of the environment in `main`, before any thread starts, so
nothing the client starts gets it: the service, the standalone server, delegated TypeScript commands, `$EDITOR`,
links, the pager, plugins and the session environment uploaded to the server. `main` keeps the value for the TUI,
which is to report `opencode-native --session <id>` (or the bare name on Home) and clear the record when the user
quits; until it does, neither client reports.

Accepted limit of the coming reports: the resumed command runs in a new shell, so a target chosen by an inline
`OPENCODE_CHANNEL`, `OPENCODE_TS_BIN` or XDG override (`OPENCODE_CHANNEL=x opencode-native`) comes back against the
default target, where the unknown `--session` id starts a new session. Values set in the shell's startup files come
back.

Reason: a token that reaches a child or an uploaded environment can end up in an agent's `env` output, the model's
context and stored sessions, and anyone holding it can make a report the pane accepts. Only the TUI that reports
needs it.
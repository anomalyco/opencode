# N04: OSC 7577 program resume

A terminal that supports the Program Resume Protocol (OSC 7577) sets `OSC7577_TOKEN` in each pane. A program
signs the command that brings it back with that token, and the protocol forbids passing the token on to children.

TypeScript: `packages/cli/src/env.ts` takes `OSC7577_TOKEN` out of the environment when `index.ts` loads it, so the
service, the server's PTYs and shell tool, and the session environment from `Env.session()` never get it. The TUI gets
the value from the default command and puts it back only while OpenTUI constructs the renderer, which reads it there
(`packages/tui/src/context/program-resume.ts`). It reports the same commands as Rust under the name the build installs
as (`opencode`, or `opencode2-node`): `opencode --session <id>`, or the bare name on Home, with `--standalone` when it
was given and the directory it started in. A plugin's route keeps the last report. `exit()` clears it; a signal or a
closed terminal keeps it. Nothing is reported with `--server`, from `mini` or `run`, or, unlike Rust, from a build run
from source (`OPENCODE_LOCAL`), whose bare name would resolve to an installed release on another channel.

Known gap in the TypeScript removal, under Bun (checked with 1.4.4): `Bun.spawn` and `Bun.spawnSync` called without an
`env` option give the child the environment the process started with, not `process.env`, so they still pass the token
on. No first-party code in the CLI, the TUI or the server calls them without `env`, and no direct dependency calls them
at all. Every first-party spawn (`node:child_process`, the Effect `ChildProcess` spawner in `cross-spawn-spawner.ts`,
the shell tool, PTYs, MCP servers, the service start, `$EDITOR`) and `Bun.$` see the removal. What remains is
plugin code that runs in the TypeScript server or TUI process and calls `Bun.spawn` or `Bun.spawnSync` without `env`.
This matters only when a terminal that sets the token starts the TypeScript CLI directly. Through the Rust client,
`main` has already removed the token before it execs the TypeScript binary.

Rust: `env::take_resume_token` takes the token out of the environment in `main`, before any thread starts, so
nothing the client starts gets it: the service, the standalone server, delegated TypeScript commands, `$EDITOR`,
links, the pager, plugins and the session environment uploaded to the server. `main` hands the value to the TUI
(`features/program_resume.rs`), which reports `opencode-native --session <id>`, or the bare name on Home, with
`--standalone` when it was given and the directory it started in. A plugin's route keeps the last report. `app.exit`
clears the record; a signal or a closed terminal keeps it. Nothing is reported with `--server`, from `mini` or `run`,
or from a TUI that `--wizard` started, as it runs the client again without the token.

Accepted limit: the resumed command runs in a new shell, so a target chosen by an inline
`OPENCODE_CHANNEL`, `OPENCODE_TS_BIN` or XDG override (`OPENCODE_CHANNEL=x opencode-native`) comes back against the
default target, where the unknown `--session` id starts a new session. Values set in the shell's startup files come
back.

Reason: a token that reaches a child or an uploaded environment can end up in an agent's `env` output, the model's
context and stored sessions, and anyone holding it can make a report the pane accepts. Only the TUI that reports
needs it.

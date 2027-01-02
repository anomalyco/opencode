# RM: pins follow `session.json`

**TypeScript.** `createSession` (`packages/tui/src/context/local.tsx`) reads `<state>/session.json` once at startup, so a
session pinned or unpinned in another terminal shows only after a restart.

**Rust.** The client watches the file (`session_list::pins`). Another client's change updates an open session list and the
quick switch slots, except while `OPENCODE_FILEWATCHER_DISABLE` turns watches off.

**Reason.** #78037: with several windows open, each kept its own outdated list.

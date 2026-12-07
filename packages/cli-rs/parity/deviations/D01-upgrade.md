# D01: `upgrade` upgrades nothing

TypeScript: `opencode upgrade` (alias `update`) updates the TypeScript CLI it is.

Rust: `opencode-native upgrade` never delegates and upgrades nothing (`crates/cli/src/commands/upgrade.rs`). Its
flags (`--method`, the version argument) parse as in TS, with TS's errors (P-CLI `D.1/upgrade-bad-method`). Past
them, it prints one message on stderr and exits 1. A release build says to download the newest `cli-rs-v` release
from GitHub and replace the whole folder, because `opencode-native` and the `opencode` beside it must be the same
version. A source build (version `local`) says to rebuild it. Both end by saying that `opencode upgrade` updates a
separate TypeScript install, not this one.

An `opencode` on `PATH` or named by `OPENCODE_TS_BIN` is a separate TypeScript install, and `upgrade` never runs it.
Those lookups only find the binary that starts a server and runs the other delegated commands (D.1).

After both binaries are replaced, the background service still runs the old version. The next `opencode-native` (TUI)
or `opencode-native mini` restarts it on the new bundled binary, as TS's client does after `opencode upgrade`
(`S03-never-replace`).

Reason: the user decided (native-upgrade, after U8 of dx-fresh) that `opencode-native upgrade` must not upgrade
something else. Delegating to an `opencode` on `PATH` or in `OPENCODE_TS_BIN` would update a separate install. The
bundled `opencode` cannot do it either: its updater does not recognise a folder unpacked from a release archive, and
it knows only OpenCode's own releases. The D.2 update flow replaces this.
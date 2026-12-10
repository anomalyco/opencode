# D01: `upgrade` updates from opencode-native's own releases

TypeScript: `opencode upgrade` (alias `update`) updates the TypeScript CLI it is, through the install method it detects
or `--method`.

Rust: `opencode-native upgrade [<version>]` replaces its own folder with a `cli-rs-v` release from GitHub
(`crates/cli/src/commands/upgrade.rs`). It never delegates: an `opencode` on `PATH` or named by `OPENCODE_TS_BIN` is a
separate TypeScript install, and `upgrade` never runs it.

- Its flags parse as in TS, with TS's errors (P-CLI `D.1/upgrade-bad-method`). A valid `--method` fails: a release
  folder has one way to update.
- Without a version it asks GitHub's API for the `cli-rs-v` tags, revalidated with the ETag of the last answer, and with
  `GITHUB_TOKEN` or `GH_TOKEN` when one is set. It takes the highest by SemVer whose `SHA256SUMS` is published, and
  says so and stops when that is not newer than itself. A version (`0.1.0-preview.5`, `v…`, `cli-rs-v…`) skips the API
  and installs that release, older or the same included.
- `--check` is opencode-native's own: it reports the release it would install and downloads nothing.
- Before downloading, it refuses a development build (`local`, `0.0.0-…`), a target without release archives, a
  folder a package manager owns (`/Cellar/`, `/nix/store/`), a folder it cannot write, and any folder but a release's,
  which has its own `opencode` (not a link) and `opencode.version` beside `opencode-native`: `~/.local/bin` with a
  lone `opencode-native` is refused. It updates the folder of its real path, so a link on `PATH` to a release's
  `opencode-native` updates that release. One upgrade runs at a time.
- It checks the archive's SHA-256 against the release's `SHA256SUMS` before opening it, unpacks only files and folders
  inside the archive's one folder, at most 1 GiB, syncs them to disk, and moves `opencode-native`, `opencode`,
  `opencode.version` and the notices in by renames inside the folder, putting the old ones back when a move fails.
  The old files go to `.opencode-native-old`, marked `.sweep` once the swap is done; then the upgrade deletes them,
  but on Windows the programs that still run, which a later start deletes while no upgrade runs. Old files it cannot
  put back stay unmarked, moved to an `opencode-native-backup-…` folder when they can be, and the error names where;
  a crash mid-swap leaves them unmarked too, and no sweep deletes an unmarked backup.
- Ctrl+C or SIGTERM stops a download or an unpack and removes the staging folder (`.opencode-upgrade-…`); a swap
  that has started finishes or is undone first. The next upgrade deletes the staging folder a killed one left.

After an upgrade the background service may still run the older `opencode`. The next `opencode-native` (TUI) or
`opencode-native mini` restarts it on the new one when it is older, as TS's client does after `opencode upgrade`
(`S03-never-replace`); on Linux the replaced file no longer counts as the binary it runs. A client that was already
open keeps the folder it started from, so it too starts the new `opencode`, never one on `PATH`.

Reason: the user decided (native-upgrade, after U8 of dx-fresh) that `opencode-native upgrade` must not upgrade
something else. Delegating to an `opencode` on `PATH` or in `OPENCODE_TS_BIN` would update a separate install, and the
bundled `opencode`'s updater neither recognises a folder unpacked from a release archive nor knows its releases. So
opencode-native updates the folder itself, from the releases that tested the two programs together.

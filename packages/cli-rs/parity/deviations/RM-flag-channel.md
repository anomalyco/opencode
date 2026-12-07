# RM: the `rich_media` flag's build default follows the run-time channel

TypeScript: the TUI resolves `rich_media` from its own settings (`packages/tui/src/config/flag.ts`): `OPENCODE_FLAGS`,
then `experimental.rich_media`, then `experimental.all_flags` in `cli.json`, then on in `local` and `dev` builds. The
channel is `OPENCODE_TUI_CHANNEL`, else the one embedded at build time (`packages/cli/src/version.ts`), so a TUI run from
source is `local` and has rich media on, and a release has it off.

Rust: the same rule (`crates/local/src/flag.rs`, with the opt-in-only and local-only lists generated from
`packages/schema/src/config/flag.ts` by `script/gen/flags.ts`), but the channel is read at run time:
`OPENCODE_TUI_CHANNEL`, else `OPENCODE_CHANNEL`, else `latest`, as for the DevTools bar
([`T08-devtools-channel.md`](T08-devtools-channel.md)). Without those variables Rust has rich media off, as a released
TypeScript client does; `OPENCODE_TUI_CHANNEL=dev` (what `bun run dev:live` sets), `OPENCODE_FLAGS=rich_media` or
`experimental.rich_media: true` turn it on.

Reason: the Rust client has no build channel, so it cannot tell a run from source from a release, and follows the
release. A P-PTY or P-TUI scenario that runs the TypeScript CLI from source and shows media sets the flag in its config.

# RM: the `rich_media` flag's build default follows the run-time channel

TypeScript: the TUI resolves `rich_media` from its own settings (`packages/tui/src/config/flag.ts`): `OPENCODE_FLAGS`,
then `experimental.rich_media`, then `experimental.all_flags` in `cli.json`, then on in `local` and `dev` builds. The
channel is `OPENCODE_TUI_CHANNEL`, else the one embedded at build time (`packages/cli/src/version.ts`), so a TUI run from
source is `local` and has rich media on, and a release has it off.

Rust: the same rule (`crates/local/src/flag.rs`, with the opt-in-only and local-only lists generated from
`packages/schema/src/config/flag.ts` by `script/gen/flags.ts`), using `OPENCODE_TUI_CHANNEL`, else runtime
`OPENCODE_CHANNEL`, else the compile-time `OPENCODE_CHANNEL`, else `latest`, as for the DevTools bar
([`T08-devtools-channel.md`](T08-devtools-channel.md)). A build compiled without `OPENCODE_CHANNEL` and run without
those variables has rich media off, as a released TypeScript client does; compiling with `OPENCODE_CHANNEL=dev` or
`local`, or setting `OPENCODE_TUI_CHANNEL=dev` (what `bun run dev:live` sets), `OPENCODE_FLAGS=rich_media` or
`experimental.rich_media: true`, turns it on.

Reason: builds compiled without `OPENCODE_CHANNEL` default to `latest` rather than `local`, so an unconfigured build
from source follows a release. A P-PTY or P-TUI scenario that runs the TypeScript CLI from source and shows media sets
the flag in its config.

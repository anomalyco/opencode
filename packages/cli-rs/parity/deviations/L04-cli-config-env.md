# L04: `{env:VAR}` in `cli.json`

TypeScript: string values in `cli.json` and `OPENCODE_CLI_CONFIG_CONTENT` expand `{env:VAR}`, and saving a setting
keeps the references in the file (`packages/cli/src/config/config.ts`, `expandEnv` and `restoreEnv`).

Rust: `{env:VAR}` is used literally (`crates/local/src/cli_config.rs`, `decode_text`). Saving keeps it as written.

Reason: not ported yet.

# Plugin Package Guide

- The server SDK has two versions: Effect and Promise. `src/tui/` is the TUI SDK.
- In the Effect version, every domain must extend the corresponding Effect API client interface from `@opencode/client/effect/api`.
- Do not redefine functions that already exist on the Effect API client interface.
- Plugin domains add only the additional functions that make sense in the plugin context.
- `gui-experimental/tsconfig.json` is committed here; the four generated Psychoscript desktop GUI authoring files (`opencode.d.ts`, `types/plugin.d.ts`, `types/ui.d.ts`, `plugin.schema.json`) are gitignored in this package and copied from `packages/desktop/plugins/` by `script/sync-gui-types.ts` during `bun run build` and `bun run pack`. Never edit those generated files by hand: regenerate the canonical copies from `packages/desktop` with `cargo run -p opencode-plugin-spec -- --write` (enforced by `packages/desktop/scripts/tables-check.sh`).
- Psychoscript plugin folders can place a scoped `tsconfig.json` extending `@opencode/plugin/gui-experimental/tsconfig.json` so `@opencode/plugin` and `@opencode/ui` resolve to Psychoscript declarations inside that folder without affecting ESM server/TUI imports (packages export `./gui-experimental` pointing directly to `plugin.toml` on OpenCode Desktop; a package that keeps a legacy CommonJS bundle there for Electron can also export `./gui-rune` pointing to `plugin.toml`).
- GUI authoring artifacts never load in the server or TUI runtime; `runtime-modules.ts` skips `gui/` and `gui-experimental/` so the CLI bundle does not grow.

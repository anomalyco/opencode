# E03: `@` always offers files

TypeScript: with `prompt.mentions` set to `"models"` in `cli.json`, typing `@` in the full TUI offers models and their
variants in place of files (`packages/tui/src/component/prompt/autocomplete.tsx`, `modelOptions`). A tag such as
`@fable5.1-xhigh` is sent as `[subagent model: cli-proxy/claude-fable-5-1#xhigh]`
(`packages/tui/src/prompt/model-tag.ts`).

Rust: the setting is read and written unchanged and has no effect. `@` offers files, and a tag is sent as typed.

Reason: model tags are not ported yet.

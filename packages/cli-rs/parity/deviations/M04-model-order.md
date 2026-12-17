# M04: mini's model list keeps the server's order inside a provider

**TypeScript.** `RunModelSelectBody` (`packages/tui/src/mini/footer.command.tsx`) lists opencode first, then the
providers by name, and inside a provider the models by title with `localeCompare`. Titles with version numbers sort
by character, so GPT-5.6 comes before GPT-6 and GPT-6.2.

**Rust.** Providers are grouped the same way. Inside a provider the models keep the order the server sends, newest
release first (`GET /api/model` sorts by `time.released`, `packages/core/src/model.ts`).

**Reason.** The name sort puts older models above newer ones ("5.6 shouldn't appear before newer models"). The
server already orders by release date, and the protocol promises it. The `M.4/models` scenario lists models whose
server order and title order agree, so its screens match.
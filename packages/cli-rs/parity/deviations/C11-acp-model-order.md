# C11: the ACP model list keeps the server's order inside a provider

**TypeScript.** The `model` config option (`packages/cli/src/acp/config-option.ts`) lists the models by provider ID,
and inside a provider by name with `localeCompare`. Names with version numbers sort by character, so GPT-5.6 comes
before GPT-6 and GPT-6.2.

**Rust.** The models are grouped by provider ID the same way. Inside a provider they keep the order the server sends,
newest release first (`GET /api/model` sorts by `time.released`, `packages/core/src/model.ts`).

**Reason.** The name sort puts older models above newer ones ("5.6 shouldn't appear before newer models"). The
server already orders by release date, and the protocol promises it. P-WIRE (`parity/acp/run.ts`) compares the
`model` option's list sorted by value on both sides, so the suites' transcripts still match.
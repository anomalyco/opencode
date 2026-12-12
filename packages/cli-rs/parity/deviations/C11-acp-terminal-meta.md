# C11: shell tool calls carry the `_meta` terminal protocol for terminal-capable clients

**TypeScript.** The ACP adapter never sends `_meta` terminal fields (`packages/cli/src/acp/translate.ts`): a
client that renders live terminal cards from `terminal_info`, `terminal_output`, and `terminal_exit` - Zed
since 1.32, following codex-acp's protocol - sees a plain tool call card with no spinner, output, or exit
code.

**Rust.** `opencode-native acp` reads the client's `terminal_output` capability from `initialize`
(`crates/acp/src/capabilities.rs`) and, only for a client that sets it, attaches the protocol to shell calls
(`crates/acp/src/translate.rs`, `crates/acp/src/replay.rs`): `terminal_info` on the pending call creates the
display terminal, `terminal_output` streams the result text - the handoff text while a backgrounded call
spins - and `terminal_exit` finishes the card with the exit code the result or notice metadata reports. A
held backgrounded call streams its output without an exit, because Zed marks the terminal exited at the
first `terminal_exit` and ignores the completion's code afterwards. Each shell update also carries a
`{"type": "terminal", "terminalId"}` content item: the `_meta` alone only registers the terminal entity,
while the item links it to the card, and a call's content replaces wholesale on every update, so each
shell update re-carries it.

**Reason.** The generic card a client renders without the protocol shows no running state: the card the
user watched read done-or-nothing while the command ran for minutes. The protocol is the client's own
rendering contract, gated on the capability so clients that do not know it see the plain fields only.

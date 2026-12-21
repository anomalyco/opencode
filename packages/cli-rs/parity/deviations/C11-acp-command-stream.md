# C11: a slash command's `session/prompt` stays open until its turn ends

**TypeScript.** The ACP adapter (`packages/cli/src/acp/turn.ts`) returns `succeeded` for a command prompt as soon as
`POST /api/session/:id/command` returns, before joining the turn's events. The prompt responds `end_turn` at once and
the command's reply, tools and asks are never sent to the client (#53914, #54371).

**Rust.** `opencode-native acp` waits for a command's turn like a plain prompt's (`Connection::execute` in
`crates/acp/src/turn.rs`). The server queues the command's expanded prompt under an inbox ID of its own, so a
`StartKind::Command` turn starts at any delivery to the session except a background shell's notice
(`translate::fold`). The reply streams before the `end_turn` response.

**Reason.** The TypeScript behaviour drops the command's whole reply (#74419). Its fix is tracked in #53914.
`translate::starts_a_command_turn_at_its_delivery_but_not_at_a_background_shell_notice` pins the start guard.

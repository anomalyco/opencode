# C11: a slash command's `session/prompt` stays open until its turn ends

**TypeScript.** The ACP adapter (`packages/cli/src/acp/turn.ts`) returns `succeeded` for a command prompt as soon as
`POST /api/session/:id/command` returns, before joining the turn's events. The prompt responds `end_turn` at once and
the command's reply, tools and asks are never sent to the client (#53914, #54371).

**Rust.** `opencode-native acp` waits for a command's turn like a plain prompt's (`Connection::execute` in
`crates/acp/src/turn.rs`). The server queues the command's expanded prompt under an inbox ID of its own, so a
`StartKind::Command` turn starts at any delivery to the session except a background shell's notice
(`translate::fold`). The reply streams before the `end_turn` response. A plugin command may only have side effects:
if nothing starts the turn within 500 ms of the command endpoint returning, no new child session appeared and
`GET /api/session/active` does not list the session, the prompt ends `end_turn` (`Turns::command_started`).

**Reason.** The TypeScript behaviour drops the command's whole reply (#74419). Its fix is tracked in #53914.
`translate::starts_a_command_turn_at_its_delivery_but_not_at_a_background_shell_notice` pins the start guard;
`prompt::ends_a_slash_command_that_never_prompts_the_session` pins the side-effect case.

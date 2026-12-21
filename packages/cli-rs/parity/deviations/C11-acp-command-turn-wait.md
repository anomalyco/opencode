# C11: a command prompt waits for the turn it started instead of resolving at admission

**TypeScript.** `execute` resolves a command prompt as soon as `session.command` is acknowledged:
`yield* submit(attached, prompt); if (prompt.command) return "succeeded" as const; return yield* Fiber.join(events)`
(`packages/cli/src/acp/turn.ts`). The turn the command starts keeps running after the response has gone out.

**Rust.** `opencode-native acp` joins the turn like a plain prompt: the admission-time return is gone and
`execute` waits on the fold's terminal event (`crates/acp/src/turn.rs`). `session_command` carries no
client-chosen inbox id, so the command turn starts on a `session.inbox.delivered` to its session
(`crates/acp/src/translate.rs`); a tracked background shell's notice is excluded, so a wake can neither start
nor resolve the turn, and a terminal that arrives before the command's own delivery does not resolve it.

**Reason.** The admission response answers the submission, not the work: a client that closes its turn state
on the response drops every update the turn streams after it, so the command's reply never renders. The Rust
client waits so the streamed turn arrives inside the client's turn state; the TypeScript client still resolves
early, so its command turns stream to a client that has already moved on.

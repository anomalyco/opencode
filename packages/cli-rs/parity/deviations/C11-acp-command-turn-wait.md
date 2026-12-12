# C11: a command prompt waits for the turn it started instead of resolving at admission

**TypeScript.** `execute` resolves a command prompt as soon as `session.command` is acknowledged:
`yield* submit(attached, prompt); if (prompt.command) return "succeeded" as const; return yield* Fiber.join(events)`
(`packages/cli/src/acp/turn.ts`). The turn the command starts keeps running after the response has gone out.

**Rust.** `opencode-native acp` joins the turn like a plain prompt: the admission-time return is gone and
`execute` waits on the fold's terminal event (`crates/acp/src/turn.rs`). Because `session_command` carries no
client-chosen inbox id, a command turn opens with `start: None` so any `session.inbox.delivered` starts the
fold (`crates/acp/src/turn.rs`, gate in `crates/acp/src/translate.rs`). A subagent report's delivery starts a
fold of its own that streams to the client but never resolves the turn: `consume` resets it and waits for the
command's own delivery (`crates/acp/src/turn.rs`).

**Reason.** The admission response answers the submission, not the work: a client that closes its turn state
on the response drops every update the turn streams after it. A 20-minute command run measured a 26 ms
prompt response and an empty client thread — no reply, no tool calls, no subagent cards. The Rust client
waits so the streamed turn arrives inside the client's turn state; the TypeScript client still resolves
early, so its command turns stream to a client that has already moved on.

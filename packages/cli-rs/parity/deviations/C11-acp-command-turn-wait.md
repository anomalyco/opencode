# C11: a command prompt waits for the turn it started instead of resolving at admission

**TypeScript.** `execute` resolves a command prompt as soon as `session.command` is acknowledged:
`yield* submit(attached, prompt); if (prompt.command) return "succeeded" as const; return yield* Fiber.join(events)`
(`packages/cli/src/acp/turn.ts`). The turn the command starts keeps running after the response has gone out.

**Rust.** `opencode-native acp` joins the turn like a plain prompt: the admission-time return is gone and
`execute` waits on the fold's terminal event (`crates/acp/src/turn.rs`). `session_command` carries no
client-chosen inbox id, so the command turn starts on a `session.inbox.delivered` whose enqueued item is a
user item — the command's expanded prompt runs as one under a server-generated id
(`crates/acp/src/translate.rs`) — or a synthetic admission such as a `/goal` kickoff without attachments,
which `session.synthetic` enqueues with `metadata.source: "goal"` instead of a user prompt. A tracked
background shell's notice and another subagent's report neither start nor resolve the turn; the report of
a child the command itself created does (a config command with `subagent: true` prompts only its child).
Events before the command's own delivery stay on the background turn, and a terminal that arrives before
it does not resolve the turn. Once `session.command` is acknowledged, a command that started no work — no
delivery or child seen, no inbox item that was not already pending at submission, no active run on the
server — resolves immediately instead of hanging until cancelled; the server is asked because the turn's
events can still be in flight over the event stream, and a status check that fails reads as work rather
than cutting off a slow command.

**Reason.** The admission response answers the submission, not the work: a client that closes its turn state
on the response drops every update the turn streams after it, so the command's reply never renders. The Rust
client waits so the streamed turn arrives inside the client's turn state; the TypeScript client still resolves
early, so its command turns stream to a client that has already moved on.

**Limits.** Another client's user prompt is indistinguishable from the command's expanded prompt and can
start the turn. So can a synthetic notice admitted during an open command turn, such as a `/goal`
continuation or a handoff: delivery mode does not discriminate, both clients send `steer`. A command whose whole turn completes within the acknowledgement round-trip resolves at the
acknowledgement check before its last events arrive, and one whose turn failed there resolves as succeeded.
A plugin command that schedules work only after returning looks like no work and resolves early. An active
run already running at submission (a background wake) is indistinguishable from the command's own — the
server exposes no command attribution — so a no-work command issued then waits until cancelled, and an
inbox item cancelled after the acknowledgement check leaves the turn waiting until cancelled. Likewise a
child created by a concurrently running wake is indistinguishable from one the command created, so its
report can start the command turn, and an unrelated item enqueued between the pre-submit inbox read and the
acknowledgement check is counted as the command's work. Wake output that arrives before the command's own
delivery streams on the background turn; with no parked background (the session's first prompt) the fold's
not-started gate drops it.

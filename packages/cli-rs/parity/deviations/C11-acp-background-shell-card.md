# C11: a backgrounded shell's tool call stays in progress until its notice arrives

**TypeScript.** The ACP adapter completes a backgrounded shell's tool call as soon as the tool returns the
"moved to the background" result (`packages/cli/src/acp/translate.ts`). The client's card reads done while the
command runs; the command's end arrives later as a synthetic notice message. `shellNoticed` tracks the notice
only to keep the session pending until its delivery.

**Rust.** `opencode-native acp` keeps the call in progress (`crates/acp/src/translate.rs`) and completes it -
or fails it on an `error` or `cancelled` notice - when the shell's notice is enqueued, on any later turn through
the background follower; the next turn inherits the held call, tool and notices, so a notice arriving while a
later prompt runs settles that prompt's turn. A notice that enqueues before its tool result completes the call
at once. Cancelling the turn errors the card with the rest. On replay, the call replays as in progress and the
stored notice completes it from history (`crates/acp/src/replay.rs`), carrying the notice's stored metadata the
same way the live settle does. A notice that arrives after the client reloaded - one not yet stored at replay
time - does not wake the reloaded connection: the replayed in-progress card spins until the next stored notice
replays. That boundary matches the delegation cards' - a reloaded connection follows no background work - and
closing it needs a reload-time follower, a separate feature.

**Reason.** A card that reads done while its command runs for minutes hides the session's real state from the
client, the same defect the delegation cards had. The notice is the command's end, so it is the completion
point; the delivered message still carries the output for the transcript. The TypeScript client still completes
at once, so its backgrounded shell cards do not spin.

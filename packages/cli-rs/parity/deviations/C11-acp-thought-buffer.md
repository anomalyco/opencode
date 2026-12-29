# C11: ACP holds reasoning that arrives after its message's text

**TypeScript.** `translate` (`packages/cli/src/acp/translate.ts`) forwards every `session.reasoning.delta` as an
`agent_thought_chunk` in stream order, so a model that alternates reasoning and text (GLM) interleaves thought
chunks between a response's text chunks. Clients that render each chunk as its own block (Zed) fragment the
response into one-line pieces between "Thinking" chips (anomalyco/opencode#66347).

**Rust.** `translate` (`crates/acp/src/translate.rs`) streams reasoning while a message's text part is not open, but
while it is open, further reasoning for that message is held per part, including any remainder an ended snapshot
adds beyond the streamed deltas. Held reasoning flushes as one chunk per part ahead of the session's next event
that reaches the fold outside that text's own stream (a text or reasoning delta or ended event), so a thought
keeps its arrival order against tool calls and step boundaries; permission asks, form events and inbox notices are
answered before any flush. The text's own lifecycle events own their ordering: `text.ended` sends the snapshot's
missing text tail first, then flushes the held thought, and a `reasoning.ended` that arrives while the text part is
open keeps its remainder held. Abandon releases everything. Within the text's own stream no thought lands between
its chunks; a thought released by an intervening event lands ahead of that event's updates, not after the text ends. This
matters at an OpenAI Chat finish, where `reasoning.ended` is published before the text's last batched delta and
`text.ended`.

**Reason.** A response's text renders as one growing block and the reasoning stays visible before it or after it,
never inside it. P-WIRE (`parity/acp/run.ts`) compares transcripts byte for byte, so only transcripts of models
that interleave reasoning with text differ: a held thought moves to its release point, ahead of an intervening
event's updates or after the text, and merges per part.

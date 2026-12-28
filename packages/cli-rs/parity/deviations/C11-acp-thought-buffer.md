# C11: ACP holds reasoning that arrives after its message's text

**TypeScript.** `translate` (`packages/cli/src/acp/translate.ts`) forwards every `session.reasoning.delta` as an
`agent_thought_chunk` in stream order, so a model that alternates reasoning and text (GLM) interleaves thought
chunks between a response's text chunks. Clients that render each chunk as its own block (Zed) fragment the
response into one-line pieces between "Thinking" chips (anomalyco/opencode#66347).

**Rust.** `translate` (`crates/acp/src/translate.rs`) streams reasoning while a message's text part is not open, but
while it is open, further reasoning for that message is held per part — including any remainder an ended snapshot
adds beyond the streamed deltas — and flushed as one chunk per part once the text part ends (its `text.ended`
sends the snapshot's missing text tail first, then the held thought) or ahead of the session's next non-delta
update after the step boundary closed the part, or at abandon. No thought chunk lands between two text chunks of
the same response. This matters at an OpenAI Chat finish, where `reasoning.ended` is published before the text's
last batched delta and `text.ended`.

**Reason.** A response's text renders as one growing block and the reasoning stays visible before it or after it,
never inside it. P-WIRE (`parity/acp/run.ts`) compares transcripts byte for byte, so only transcripts of models
that interleave reasoning with text differ: the thought chunks move after the text and merge per part.

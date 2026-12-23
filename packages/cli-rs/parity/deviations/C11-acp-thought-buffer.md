# C11: ACP holds reasoning that arrives after its message's text

**TypeScript.** `translate` (`packages/cli/src/acp/translate.ts`) forwards every `session.reasoning.delta` as an
`agent_thought_chunk` in stream order, so a model that alternates reasoning and text (GLM) interleaves thought
chunks between a response's text chunks. Clients that render each chunk as its own block (Zed) fragment the
response into one-line pieces between "Thinking" chips (anomalyco/opencode#66347).

**Rust.** `translate` (`crates/acp/src/translate.rs`) streams reasoning while a message's text has not started, but
once it has, further reasoning for that message is held per part and flushed as one chunk per part ahead of the
session's next non-delta update (a tool call, the step's end, the turn's terminal) or at abandon. No thought chunk
lands between two text chunks of the same response.

**Reason.** A response's text renders as one growing block and the reasoning stays visible before it or after it,
never inside it. P-WIRE (`parity/acp/run.ts`) compares transcripts byte for byte, so only transcripts of models
that interleave reasoning with text differ: the thought chunks move after the text and merge per part.

# blood-ai benchmarks

Self-contained benchmark harness emitting `blood.app-bench/1` JSONL rows for `ai.CodecState`.
Needs no network, no private cassettes, and no `pkg/*` checkout; `bench/run.sh` stages a temp workspace containing only `src/` and `bench/`.

## Workloads

- `openai_chat_payload_decode`: reasoning, text, chunked tool call, usage, and `[DONE]`.
- `openai_responses_payload_decode`: reasoning summary, text, chunked `function_call`, and `response.completed`.
- `anthropic_payload_decode`: thinking, signature, text, `tool_use` `input_json_delta`, `message_delta`, `message_stop`.
- `google_payload_decode`: thoughts, text, `functionCall` parts, and `usageMetadata`.

## Usage

```sh
./bench/run.sh --smoke
./bench/run.sh --blood /path/to/blood --std-store /path/to/std-store --reps 5 --out bench/latest.jsonl
./bench/run.sh --append bench/history.jsonl --wasm
```
Every rep (including single-rep `--smoke`) asserts `events_count`, `input_bytes`, and FNV-1a 64-bit `checksum_fnv1a64` against fixed expected values across all `StreamEvent` fields.

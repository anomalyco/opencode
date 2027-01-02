import { expect, test } from "bun:test"
import { Exit, Schema } from "effect"
import { AnthropicMessages } from "../src/protocols/anthropic-messages"
import { OpenResponses } from "../src/protocols/open-responses"

const anthropic = (delta: unknown, rest: object = {}) => ({ type: "content_block_delta", index: 0, delta, ...rest })
const responses = (rest: object) => ({ type: "response.output_text.delta", item_id: "msg_1", output_index: 0, ...rest })

// Each frame is decoded as is, then again with a field that forces the full schema, and both must agree.
const cases = [
  {
    name: "Anthropic Messages",
    event: AnthropicMessages.protocol.stream.event,
    force: { usage: {} },
    valid: [
      anthropic({ type: "text_delta", text: "hi" }),
      anthropic({ type: "thinking_delta", thinking: "hm" }),
      anthropic({ type: "input_json_delta", partial_json: '{"a":' }),
      anthropic({ type: "text_delta", text: "hi", extra: { kept: true } }, { extra: [1, null] }),
    ],
    invalid: [
      anthropic({ text: "hi" }, { index: "0" }),
      anthropic({ text: "hi" }, { incomplete: 1 }),
      anthropic({ text: "hi" }, { error: { message: 1 } }),
    ],
  },
  {
    name: "Open Responses",
    event: OpenResponses.protocol.stream.event,
    force: { response: {} },
    valid: [
      responses({ delta: "hi", content_index: 0, logprobs: [], obfuscation: "x" }),
      responses({ delta: null, content_index: null }),
      { type: "response.function_call_arguments.delta", item_id: "fc_1", delta: '{"a":' },
    ],
    invalid: [responses({ delta: 1 }), responses({ item_id: null }), responses({ output_index: "0" })],
  },
] as const

for (const item of cases) {
  const decode = Schema.decodeUnknownExit(item.event as Schema.Codec<unknown, string>)
  const encode = Schema.encodeUnknownSync(item.event as Schema.Codec<unknown, string>)

  test(`${item.name} decodes a plain delta as the full schema does`, () => {
    for (const frame of item.valid) {
      const full = decode(JSON.stringify({ ...frame, ...item.force }))
      const plain = decode(JSON.stringify(frame))
      if (Exit.isFailure(plain) || Exit.isFailure(full)) throw new Error(`rejected ${JSON.stringify(frame)}`)
      expect({ ...(plain.value as object), ...item.force }).toEqual(full.value as object)
      expect(JSON.parse(encode(plain.value))).toEqual(plain.value)
    }
  })

  test(`${item.name} still rejects malformed deltas and invalid JSON`, () => {
    for (const frame of item.invalid) expect(Exit.isFailure(decode(JSON.stringify(frame)))).toBe(true)
    for (const frame of ["{", "null", "[]", '"text"']) expect(Exit.isFailure(decode(frame))).toBe(true)
  })
}

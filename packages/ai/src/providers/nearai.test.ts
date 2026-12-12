import { describe, expect, it } from "bun:test"
import { completionID } from "./nearai.js"

const encoder = new TextEncoder()

describe("NEAR AI completion receipt IDs", () => {
  it("reads the ID from a Chat Completions SSE stream", () => {
    const body = encoder.encode(
      'data: {"id":"chatcmpl_test","choices":[{"delta":{"content":"hello"}}]}\n\n'
        + 'data: {"id":"chatcmpl_test","choices":[{"finish_reason":"stop"}]}\n\n'
        + "data: [DONE]\n\n",
    )
    expect(completionID(body)).toBe("chatcmpl_test")
  })

  it("rejects a response without a completion ID", () => {
    expect(() => completionID(encoder.encode("data: [DONE]\n\n"))).toThrow("without an ID")
  })

  it("rejects a stream whose completion ID changes", () => {
    const body = encoder.encode(
      'data: {"id":"chatcmpl_first"}\n\n' + 'data: {"id":"chatcmpl_second"}\n\n',
    )
    expect(() => completionID(body)).toThrow("changed the completion ID")
  })
})

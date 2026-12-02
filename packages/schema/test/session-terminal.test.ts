import { expect, test } from "bun:test"
import { Schema } from "effect"
import { SessionEvent } from "../src/session-event.js"
import { SessionMessage } from "../src/session-message.js"

const assistant = {
  id: "msg_terminal",
  type: "assistant" as const,
  agent: "build",
  model: { providerID: "openai", id: "gpt-test" },
  content: [],
  time: { created: 0 },
}

test("assistant terminal diagnostics remain optional and round trip", () => {
  const decode = Schema.decodeUnknownSync(SessionMessage.Assistant)
  const encode = Schema.encodeSync(SessionMessage.Assistant)

  expect(encode(decode(assistant))).toEqual(assistant)
  expect(
    encode(
      decode({
        ...assistant,
        finish: "content-filter",
        rawFinish: "SAFETY",
        native: { promptFeedback: { blockReason: "SAFETY" } },
      }),
    ),
  ).toMatchObject({
    finish: "content-filter",
    rawFinish: "SAFETY",
    native: { promptFeedback: { blockReason: "SAFETY" } },
  })
})

test("failed steps only override the assistant finish for content filters", () => {
  const decode = Schema.decodeUnknownSync(SessionEvent.Step.Failed.data)
  const input = {
    sessionID: "ses_terminal",
    assistantMessageID: "msg_terminal",
    error: { type: "provider.content-filter", message: "Blocked" },
  }

  expect(decode(input)).toMatchObject(input)
  expect(decode({ ...input, finish: "content-filter", rawFinish: "SAFETY" })).toMatchObject({
    finish: "content-filter",
    rawFinish: "SAFETY",
  })
  expect(() => decode({ ...input, finish: "stop" })).toThrow()
})

test("step events and assistant messages omit undefined contextTokens and round trip finite values", () => {
  const decodeAssistant = Schema.decodeUnknownSync(SessionMessage.Assistant)
  const encodeAssistant = Schema.encodeSync(SessionMessage.Assistant)
  const decodeEnded = Schema.decodeUnknownSync(SessionEvent.Step.Ended.data)
  const encodeEnded = Schema.encodeSync(SessionEvent.Step.Ended.data)
  const decodeFailed = Schema.decodeUnknownSync(SessionEvent.Step.Failed.data)
  const encodeFailed = Schema.encodeSync(SessionEvent.Step.Failed.data)

  expect(encodeAssistant({ ...decodeAssistant(assistant), contextTokens: undefined })).not.toHaveProperty(
    "contextTokens",
  )
  expect(encodeAssistant(decodeAssistant({ ...assistant, contextTokens: 90_050 }))).toMatchObject({
    contextTokens: 90_050,
  })

  const tokens = { input: 150, output: 220, reasoning: 0, cache: { read: 180_000, write: 500 } }
  const ended = {
    sessionID: "ses_terminal",
    assistantMessageID: "msg_terminal",
    finish: "stop" as const,
    cost: 0.1,
    tokens,
  }
  expect(encodeEnded({ ...decodeEnded(ended), contextTokens: undefined })).not.toHaveProperty("contextTokens")
  expect(encodeEnded(decodeEnded({ ...ended, contextTokens: 90_050 }))).toMatchObject({ contextTokens: 90_050 })

  const failed = {
    sessionID: "ses_terminal",
    assistantMessageID: "msg_terminal",
    error: { type: "provider.content-filter", message: "Blocked" },
    cost: 0.1,
    tokens,
  }
  expect(encodeFailed({ ...decodeFailed(failed), contextTokens: undefined })).not.toHaveProperty("contextTokens")
  expect(encodeFailed(decodeFailed({ ...failed, contextTokens: 90_050 }))).toMatchObject({ contextTokens: 90_050 })
})

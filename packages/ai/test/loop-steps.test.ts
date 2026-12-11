import { describe, expect, test } from "bun:test"
import { ai, StreamEvent, Message, Usage } from "../src/effect.js"
import { responseOf } from "./lib/response.js"
import { addUsage, nextRequest, pendingCalls } from "../src/loop.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({ id: "fictional-model", provider: "fixture", api: OpenAIChat.api })

const step = (...events: ReadonlyArray<StreamEvent>) =>
  responseOf([...events, StreamEvent.finish({ reason: "tool-calls" })])!
const cutOff = (...events: ReadonlyArray<StreamEvent>) =>
  responseOf([...events, StreamEvent.finish({ reason: "length" })])!

const read = StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } })
const hosted = StreamEvent.toolCall({ id: "call-2", name: "web_search", input: {}, providerExecuted: true })
const invalid = StreamEvent.toolInputError({ id: "call-4", name: "read_file", raw: '{"path": "a' })
const answer = StreamEvent.toolCall({ id: "call-3", name: "generate_object", input: { text: "hi" } })

describe("pendingCalls", () => {
  test("returns client calls and skips provider-executed ones", () => {
    expect(pendingCalls(step(read, hosted), []).map((item) => item.call.id)).toEqual(["call-1"])
  })

  test("answers input that is not valid JSON with an error and an empty replayed call", () => {
    expect(pendingCalls(step(invalid), [invalid])).toEqual([
      {
        call: expect.objectContaining({ type: "tool-call", id: "call-4", name: "read_file", input: {} }),
        error: 'Invalid tool arguments: the input is not valid JSON. Received: {"path": "a',
      },
    ])
  })

  test("returns nothing when the step hit the output token limit", () => {
    expect(pendingCalls(cutOff(read, invalid), [invalid])).toEqual([])
  })

})

describe("nextRequest", () => {
  test("appends the assistant message and one tool message per call", () => {
    const request = ai.request({ model, prompt: "Read the file." })
    const response = step(read)
    const results = [{ result: { type: "text", value: "hello" } as const, events: [] }]
    const next = nextRequest(request, response, [{ call: read }], results)

    expect(next.messages.map((message) => message.role)).toEqual(["user", "assistant", "tool"])
    expect(next.messages[1]).toBe(response.message)
    expect(next.messages[2]).toEqual(
      Message.tool({ id: "call-1", name: "read_file", result: { type: "text", value: "hello" } }),
    )
  })

  test("resets a forced toolChoice without answerTool, relaxes user toolChoice to required with answerTool, and adds replayed invalid calls", () => {
    const required = ai.request({ model, prompt: "Read the file.", toolChoice: "required" })
    const forced = ai.request({
      model,
      prompt: "Read the file.",
      toolChoice: { type: "tool", name: "read_file", disableParallelToolUse: true },
    })
    const response = step(invalid)
    const calls = pendingCalls(response, [invalid])
    const results = [{ result: { type: "error", value: "bad" } as const, events: [] }]

    expect(nextRequest(required, response, calls, results).toolChoice?.type).toBe("auto")
    expect(nextRequest(required, response, calls, results, "generate_object").toolChoice?.type).toBe("required")
    expect(nextRequest(forced, response, calls, results).toolChoice).toEqual({
      type: "auto",
      disableParallelToolUse: true,
    })
    expect(nextRequest(forced, response, calls, results, "generate_object").toolChoice).toEqual({
      type: "required",
      disableParallelToolUse: true,
    })
    expect(nextRequest(required, response, calls, results).messages[1].content).toEqual([calls[0].call])
  })

  test("keeps answer call untouched in history when no answerTool is active", () => {
    const request = ai.request({ model, prompt: "Read the file." })
    const response = step(read, answer)
    const calls = pendingCalls(response, [])
    const results = calls.map(() => ({ result: { type: "text", value: "ok" } as const, events: [] }))
    const next = nextRequest(request, response, calls, results)

    expect(next.messages[1]).toBe(response.message)
    expect(next.messages.slice(2).map((message) => message.content[0])).toEqual([
      expect.objectContaining({ type: "tool-result", id: "call-1" }),
      expect.objectContaining({ type: "tool-result", id: "call-3" }),
    ])
  })
})

describe("addUsage", () => {
  test("sums counts and keeps the latest context size", () => {
    const total = addUsage(
      new Usage({ inputTokens: 10, outputTokens: 2, contextTokens: 12 }),
      new Usage({ inputTokens: 20, contextTokens: 34 }),
    )
    expect(total).toEqual(new Usage({ inputTokens: 30, outputTokens: 2, contextTokens: 34 }))
  })

  test("sums media meters, web searches and experimental units key by key", () => {
    const total = addUsage(
      new Usage({
        webSearches: 1,
        image: { input: { tokens: 258 } },
        audio: { output: { seconds: 2 } },
        experimental: { inputCharacters: 20 },
      }),
      new Usage({
        webSearches: 2,
        image: { input: { tokens: 10, images: 1 }, output: { images: 2 } },
        video: { output: { seconds: 4 } },
        experimental: { inputCharacters: 5, planCredits: 3 },
      }),
    )
    expect(total).toEqual(
      new Usage({
        webSearches: 3,
        image: { input: { tokens: 268, images: 1 }, output: { images: 2 } },
        audio: { output: { seconds: 2 } },
        video: { output: { seconds: 4 } },
        experimental: { inputCharacters: 25, planCredits: 3 },
      }),
    )
  })
})

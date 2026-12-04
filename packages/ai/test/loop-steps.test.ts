import { describe, expect, test } from "bun:test"
import { ai, LanguageModel, StreamEvent, Message, Usage } from "../src/effect.js"
import { LLMResponse } from "../src/schema/index.js"
import { addUsage, nextRequest, pendingCalls } from "../src/loop.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"

const model = LanguageModel.make({ id: "fictional-model", provider: "fixture", api: OpenAIChat.api })

const step = (...events: ReadonlyArray<StreamEvent>) =>
  LLMResponse.fromEvents([...events, StreamEvent.finish({ reason: "tool-calls" })])!
const cutOff = (...events: ReadonlyArray<StreamEvent>) =>
  LLMResponse.fromEvents([...events, StreamEvent.finish({ reason: "length" })])!

const read = StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } })
const hosted = StreamEvent.toolCall({ id: "call-2", name: "web_search", input: {}, providerExecuted: true })
const invalid = StreamEvent.toolInputError({ id: "call-4", name: "read_file", raw: '{"path": "a' })
const answer = StreamEvent.toolCall({ id: "call-3", name: "generate_object", input: { text: "hi" } })

describe("pendingCalls", () => {
  test("returns client calls and skips provider-executed ones", () => {
    expect(pendingCalls(step(read, hosted)).map((item) => item.call.id)).toEqual(["call-1"])
  })

  test("answers input that is not valid JSON with an error and an empty replayed call", () => {
    expect(pendingCalls(step(invalid))).toEqual([
      {
        call: expect.objectContaining({ type: "tool-call", id: "call-4", name: "read_file", input: {} }),
        error: 'Invalid tool arguments: the input is not valid JSON. Received: {"path": "a',
      },
    ])
  })

  test("returns nothing when the step hit the output token limit", () => {
    expect(pendingCalls(cutOff(read, invalid))).toEqual([])
  })

  test("returns nothing when the answer tool is the step's only client call", () => {
    expect(pendingCalls(step(answer), "generate_object")).toEqual([])
    expect(pendingCalls(step(hosted, answer), "generate_object")).toEqual([])
    expect(pendingCalls(step(answer)).map((item) => item.call.id)).toEqual(["call-3"])
  })

  test("runs the other calls of a step that also answers, and asks for the answer again", () => {
    expect(pendingCalls(step(read, answer), "generate_object")).toEqual([
      { call: read },
      {
        call: answer,
        error:
          "Not accepted: generate_object was called alongside other tools. Call it again once you have their results.",
      },
    ])
    expect(pendingCalls(step(answer, invalid), "generate_object").map((item) => item.call.id)).toEqual([
      "call-3",
      "call-4",
    ])
  })
})

describe("nextRequest", () => {
  test("appends the assistant message and one tool message per call", () => {
    const request = ai.request({ model, prompt: "Read the file." })
    const response = step(read)
    const results = [{ result: { type: "text", value: "hello" } as const, events: [] }]
    const next = nextRequest(request, response, [{ call: read }], results, false)

    expect(next.messages.map((message) => message.role)).toEqual(["user", "assistant", "tool"])
    expect(next.messages[1]).toBe(response.message)
    expect(next.messages[2]).toEqual(
      Message.tool({ id: "call-1", name: "read_file", result: { type: "text", value: "hello" } }),
    )
  })

  test("resets a forced toolChoice unless it is kept, and adds the replayed call for invalid input", () => {
    const request = ai.request({ model, prompt: "Read the file.", toolChoice: "required" })
    const response = step(invalid)
    const calls = pendingCalls(response)
    const results = [{ result: { type: "error", value: "bad" } as const, events: [] }]

    expect(nextRequest(request, response, calls, results, false).toolChoice?.type).toBe("auto")
    expect(nextRequest(request, response, calls, results, true).toolChoice?.type).toBe("required")
    expect(nextRequest(request, response, calls, results, false).messages[1].content).toEqual([calls[0].call])
  })

  test("does not replay an answer call the assistant message already holds", () => {
    const request = ai.request({ model, prompt: "Read the file." })
    const response = step(read, answer)
    const calls = pendingCalls(response, "generate_object")
    const results = calls.map(() => ({ result: { type: "text", value: "ok" } as const, events: [] }))
    const next = nextRequest(request, response, calls, results, true)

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

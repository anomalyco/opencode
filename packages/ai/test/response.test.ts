import { describe, expect, test } from "bun:test"
import { StreamEvent, Message } from "../src/effect.js"
import { ResponseFold, LLMResponse } from "../src/schema/index.js"

const reduce = (events: ReadonlyArray<StreamEvent>) => events.reduce(ResponseFold.reduce, ResponseFold.empty())
const finishEvents = (events: ReadonlyArray<StreamEvent>) => events.filter((event) => event.type === "finish")

describe("LLMResponse reducer", () => {
  test("assembles interleaved reasoning and text with end metadata", () => {
    const events = [
      StreamEvent.reasoningStart({ id: "r1" }),
      StreamEvent.reasoningDelta({ id: "r1", text: "I should " }),
      StreamEvent.textStart({ id: "t1" }),
      StreamEvent.reasoningDelta({ id: "r1", text: "compare..." }),
      StreamEvent.reasoningEnd({ id: "r1", providerMetadata: { anthropic: { signature: "sig" } } }),
      StreamEvent.textDelta({ id: "t1", text: "Answer" }),
      StreamEvent.textEnd({ id: "t1" }),
      StreamEvent.finish({ reason: "stop", usage: { outputTokens: 5 } }),
    ]
    const response = LLMResponse.fromEvents(events)

    expect(response?.finish).toEqual({ reason: "stop" })
    expect(response?.usage).toMatchObject({ outputTokens: 5 })
    expect(response?.events).toEqual(events)
    expect(response?.events.map((event) => event.type)).toEqual([
      "reasoning-start",
      "reasoning-delta",
      "text-start",
      "reasoning-delta",
      "reasoning-end",
      "text-delta",
      "text-end",
      "finish",
    ])
    expect(finishEvents(response?.events ?? [])).toHaveLength(1)
    expect(response?.message.content).toEqual([
      {
        type: "reasoning",
        text: "I should compare...",
        providerMetadata: { anthropic: { signature: "sig" } },
      },
      { type: "text", text: "Answer" },
    ])
  })

  test("preserves partial content without completing a failed stream", () => {
    const state = reduce([StreamEvent.textStart({ id: "t1" }), StreamEvent.textDelta({ id: "t1", text: "partial" })])

    expect(ResponseFold.complete(state)).toBeUndefined()
    expect(state.message.content).toEqual([{ type: "text", text: "partial" }])
  })

  test("does not complete ended content without a terminal finish", () => {
    const state = reduce([
      StreamEvent.textStart({ id: "t1" }),
      StreamEvent.textDelta({ id: "t1", text: "partial" }),
      StreamEvent.textEnd({ id: "t1" }),
    ])

    expect(ResponseFold.complete(state)).toBeUndefined()
    expect(state.message.content).toEqual([{ type: "text", text: "partial" }])
  })

  test("assembles a long text stream", () => {
    const deltas = Array.from({ length: 50_000 }, (_, index) =>
      StreamEvent.textDelta({ id: "t1", text: `${index % 10}` }),
    )
    const response = LLMResponse.fromEvents([
      StreamEvent.textStart({ id: "t1" }),
      ...deltas,
      StreamEvent.finish({ reason: "stop" }),
    ])

    expect(response?.events).toHaveLength(50_002)
    expect(response?.text).toBe("0123456789".repeat(5_000))
  })

  test("completes a step without reading the partial input of its tool-input deltas", () => {
    let reads = 0
    // Like ToolStream's deltas, whose `input` parses every argument so far: reading each one is quadratic.
    const delta = {
      ...StreamEvent.toolInputDelta({ id: "call-1", name: "write", text: '{"path":' }),
      get input() {
        reads++
        return {}
      },
    }
    const response = LLMResponse.fromEvents([
      StreamEvent.toolInputStart({ id: "call-1", name: "write" }),
      delta,
      StreamEvent.toolCall({ id: "call-1", name: "write", input: { path: "a.txt" } }),
      StreamEvent.finish({ reason: "tool-calls" }),
    ])

    expect(reads).toBe(0)
    expect(response?.events[1]).toBe(delta)
  })

  test("keeps completed responses independent of later folding", () => {
    const state = reduce([
      StreamEvent.textStart({ id: "t1" }),
      StreamEvent.textDelta({ id: "t1", text: "a" }),
      StreamEvent.finish({ reason: "stop" }),
    ])
    const response = ResponseFold.complete(state)
    const partial = ResponseFold.partial(state)
    ResponseFold.reduce(state, StreamEvent.textDelta({ id: "t1", text: "b" }))

    expect(response?.events).toHaveLength(3)
    expect(partial?.message.content).toEqual([{ type: "text", text: "a" }])
    expect(ResponseFold.empty().events).not.toBe(ResponseFold.empty().events)
  })

  test("uses terminal usage when present and keeps prior usage when finish omits it", () => {
    const withFinishUsage = LLMResponse.fromEvents([
      StreamEvent.stepFinish({ index: 0, reason: "stop", usage: { inputTokens: 3 } }),
      StreamEvent.finish({ reason: "stop", usage: { outputTokens: 2 } }),
    ])
    const withoutFinishUsage = LLMResponse.fromEvents([
      StreamEvent.stepFinish({ index: 0, reason: "stop", usage: { inputTokens: 3 } }),
      StreamEvent.finish({ reason: "stop" }),
    ])

    expect(withFinishUsage?.usage).toMatchObject({ outputTokens: 2 })
    expect(withoutFinishUsage?.usage).toMatchObject({ inputTokens: 3 })
  })

  test("preserves the raw finish reason", () => {
    const response = LLMResponse.fromEvents([StreamEvent.finish({ reason: "unknown", raw: "provider_limit" })])

    expect(response?.finish).toEqual({ reason: "unknown", raw: "provider_limit" })
  })

  test("assembles tool-call content only after the completed tool call event", () => {
    const pending = reduce([
      StreamEvent.toolInputStart({ id: "call_1", name: "lookup" }),
      StreamEvent.toolInputDelta({ id: "call_1", name: "lookup", text: '{"query"' }),
    ])

    expect(pending.message.content).toEqual([])
    expect(pending.toolInputs.call_1?.text).toBe('{"query"')

    const response = LLMResponse.fromEvents([
      ...pending.events,
      StreamEvent.toolInputDelta({ id: "call_1", name: "lookup", text: ':"weather"}' }),
      StreamEvent.toolInputEnd({ id: "call_1", name: "lookup" }),
      StreamEvent.toolCall({ id: "call_1", name: "lookup", input: { query: "weather" } }),
      StreamEvent.finish({ reason: "tool-calls" }),
    ])

    expect(response?.message.content).toEqual([
      { type: "tool-call", id: "call_1", name: "lookup", input: { query: "weather" } },
    ])
  })

  test("authoritative text-end value replaces accumulated deltas", () => {
    const response = LLMResponse.fromEvents([
      StreamEvent.textStart({ id: "t1" }),
      StreamEvent.textDelta({ id: "t1", text: "Hel" }),
      StreamEvent.textEnd({ id: "t1", text: "Hello!" }),
      StreamEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([{ type: "text", text: "Hello!" }])
    expect(response?.text).toBe("Hello!")
  })

  test("text-end without value keeps joined deltas", () => {
    const response = LLMResponse.fromEvents([
      StreamEvent.textStart({ id: "t1" }),
      StreamEvent.textDelta({ id: "t1", text: "Hel" }),
      StreamEvent.textDelta({ id: "t1", text: "lo" }),
      StreamEvent.textEnd({ id: "t1" }),
      StreamEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([{ type: "text", text: "Hello" }])
    expect(response?.text).toBe("Hello")
  })

  test("authoritative reasoning-end value replaces only its own fragment", () => {
    const response = LLMResponse.fromEvents([
      StreamEvent.reasoningStart({ id: "r1:0" }),
      StreamEvent.reasoningDelta({ id: "r1:0", text: "First summ" }),
      StreamEvent.reasoningEnd({ id: "r1:0", text: "First summary." }),
      StreamEvent.reasoningStart({ id: "r1:1" }),
      StreamEvent.reasoningDelta({ id: "r1:1", text: "Second summary." }),
      StreamEvent.reasoningEnd({ id: "r1:1" }),
      StreamEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([
      { type: "reasoning", text: "First summary." },
      { type: "reasoning", text: "Second summary." },
    ])
    expect(response?.reasoning).toBe("First summary.Second summary.")
  })

  test("end value recovers a fragment that streamed no deltas", () => {
    const response = LLMResponse.fromEvents([
      StreamEvent.textStart({ id: "t1" }),
      StreamEvent.textEnd({ id: "t1", text: "Hello!" }),
      StreamEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([{ type: "text", text: "Hello!" }])
    expect(response?.text).toBe("Hello!")
  })

  test("message helpers read the same text, reasoning and tool calls as the events", () => {
    const response = LLMResponse.fromEvents([
      StreamEvent.reasoningDelta({ id: "r1", text: "Think" }),
      StreamEvent.reasoningEnd({ id: "r1", text: "Thought." }),
      StreamEvent.textDelta({ id: "t1", text: "Hel" }),
      StreamEvent.textEnd({ id: "t1", text: "Hello" }),
      StreamEvent.textEnd({ id: "t2", text: " there" }),
      StreamEvent.toolCall({ id: "call_1", name: "lookup", input: { query: "weather" } }),
      StreamEvent.toolCall({ id: "call_2", name: "web_search", input: {}, providerExecuted: true }),
      StreamEvent.textDelta({ id: "t1", text: "!" }),
      StreamEvent.finish({ reason: "tool-calls" }),
    ])
    if (!response) throw new Error("expected a completed response")

    expect(Message.text(response.message)).toBe("Hello! there")
    expect(Message.text(response.message)).toBe(response.text)
    expect(Message.reasoning(response.message)).toBe(response.reasoning)
    expect(Message.toolCalls(response.message)).toEqual(response.toolCalls)
  })

  test("Message.text reads any message role", () => {
    const messages = [Message.user("Hi"), Message.system("Be brief"), Message.assistant("Hello")]

    expect(messages.map(Message.text)).toEqual(["Hi", "Be brief", "Hello"])
  })

  test("clears malformed tool input without appending an executable call", () => {
    const state = reduce([
      StreamEvent.toolInputStart({ id: "call_1", name: "lookup" }),
      StreamEvent.toolInputDelta({ id: "call_1", name: "lookup", text: '{"query":"partial' }),
      StreamEvent.toolInputError({
        id: "call_1",
        name: "lookup",
        raw: '{"query":"partial',
      }),
    ])

    expect(state.toolInputs).toEqual({})
    expect(state.message.content).toEqual([])
  })
})

import { describe, expect, test } from "bun:test"
import { LLMEvent, Message } from "../src/effect.js"
import { ResponseFold, LLMResponse } from "../src/schema/index.js"

const reduce = (events: ReadonlyArray<LLMEvent>) => events.reduce(ResponseFold.reduce, ResponseFold.empty())
const finishEvents = (events: ReadonlyArray<LLMEvent>) => events.filter(LLMEvent.is.finish)

describe("LLMResponse reducer", () => {
  test("assembles interleaved reasoning and text with end metadata", () => {
    const events = [
      LLMEvent.reasoningStart({ id: "r1" }),
      LLMEvent.reasoningDelta({ id: "r1", text: "I should " }),
      LLMEvent.textStart({ id: "t1" }),
      LLMEvent.reasoningDelta({ id: "r1", text: "compare..." }),
      LLMEvent.reasoningEnd({ id: "r1", providerMetadata: { anthropic: { signature: "sig" } } }),
      LLMEvent.textDelta({ id: "t1", text: "Answer" }),
      LLMEvent.textEnd({ id: "t1" }),
      LLMEvent.finish({ reason: "stop", usage: { outputTokens: 5 } }),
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
    const state = reduce([LLMEvent.textStart({ id: "t1" }), LLMEvent.textDelta({ id: "t1", text: "partial" })])

    expect(ResponseFold.complete(state)).toBeUndefined()
    expect(state.message.content).toEqual([{ type: "text", text: "partial" }])
  })

  test("does not complete ended content without a terminal finish", () => {
    const state = reduce([
      LLMEvent.textStart({ id: "t1" }),
      LLMEvent.textDelta({ id: "t1", text: "partial" }),
      LLMEvent.textEnd({ id: "t1" }),
    ])

    expect(ResponseFold.complete(state)).toBeUndefined()
    expect(state.message.content).toEqual([{ type: "text", text: "partial" }])
  })

  test("assembles a long text stream", () => {
    const deltas = Array.from({ length: 50_000 }, (_, index) => LLMEvent.textDelta({ id: "t1", text: `${index % 10}` }))
    const response = LLMResponse.fromEvents([
      LLMEvent.textStart({ id: "t1" }),
      ...deltas,
      LLMEvent.finish({ reason: "stop" }),
    ])

    expect(response?.events).toHaveLength(50_002)
    expect(response?.text).toBe("0123456789".repeat(5_000))
  })

  test("keeps completed responses independent of later folding", () => {
    const state = reduce([
      LLMEvent.textStart({ id: "t1" }),
      LLMEvent.textDelta({ id: "t1", text: "a" }),
      LLMEvent.finish({ reason: "stop" }),
    ])
    const response = ResponseFold.complete(state)
    const partial = ResponseFold.partial(state)
    ResponseFold.reduce(state, LLMEvent.textDelta({ id: "t1", text: "b" }))

    expect(response?.events).toHaveLength(3)
    expect(partial?.message.content).toEqual([{ type: "text", text: "a" }])
    expect(ResponseFold.empty().events).not.toBe(ResponseFold.empty().events)
  })

  test("uses terminal usage when present and keeps prior usage when finish omits it", () => {
    const withFinishUsage = LLMResponse.fromEvents([
      LLMEvent.stepFinish({ index: 0, reason: "stop", usage: { inputTokens: 3 } }),
      LLMEvent.finish({ reason: "stop", usage: { outputTokens: 2 } }),
    ])
    const withoutFinishUsage = LLMResponse.fromEvents([
      LLMEvent.stepFinish({ index: 0, reason: "stop", usage: { inputTokens: 3 } }),
      LLMEvent.finish({ reason: "stop" }),
    ])

    expect(withFinishUsage?.usage).toMatchObject({ outputTokens: 2 })
    expect(withoutFinishUsage?.usage).toMatchObject({ inputTokens: 3 })
  })

  test("preserves the raw finish reason", () => {
    const response = LLMResponse.fromEvents([LLMEvent.finish({ reason: "unknown", raw: "provider_limit" })])

    expect(response?.finish).toEqual({ reason: "unknown", raw: "provider_limit" })
  })

  test("assembles tool-call content only after the completed tool call event", () => {
    const pending = reduce([
      LLMEvent.toolInputStart({ id: "call_1", name: "lookup" }),
      LLMEvent.toolInputDelta({ id: "call_1", name: "lookup", text: '{"query"' }),
    ])

    expect(pending.message.content).toEqual([])
    expect(pending.toolInputs.call_1?.text).toBe('{"query"')

    const response = LLMResponse.fromEvents([
      ...pending.events,
      LLMEvent.toolInputDelta({ id: "call_1", name: "lookup", text: ':"weather"}' }),
      LLMEvent.toolInputEnd({ id: "call_1", name: "lookup" }),
      LLMEvent.toolCall({ id: "call_1", name: "lookup", input: { query: "weather" } }),
      LLMEvent.finish({ reason: "tool-calls" }),
    ])

    expect(response?.message.content).toEqual([
      { type: "tool-call", id: "call_1", name: "lookup", input: { query: "weather" } },
    ])
  })

  test("retains tool input deltas without their partial input parse", () => {
    // Mirrors ToolStream's lazy getter; parsing it per retained delta grows with deltas × input length.
    let parses = 0
    const delta = (text: string): LLMEvent => ({
      ...LLMEvent.toolInputDelta({ id: "call_1", name: "lookup", text }),
      get input() {
        parses++
        return {}
      },
    })
    const response = LLMResponse.fromEvents([
      LLMEvent.toolInputStart({ id: "call_1", name: "lookup" }),
      delta('{"query"'),
      delta(':"weather"}'),
      LLMEvent.toolInputEnd({ id: "call_1", name: "lookup" }),
      LLMEvent.toolCall({ id: "call_1", name: "lookup", input: { query: "weather" } }),
      LLMEvent.finish({ reason: { normalized: "tool-calls" } }),
    ])

    expect(parses).toBe(0)
    expect(response?.events.filter(LLMEvent.is.toolInputDelta)).toEqual([
      { type: "tool-input-delta", id: "call_1", name: "lookup", text: '{"query"' },
      { type: "tool-input-delta", id: "call_1", name: "lookup", text: ':"weather"}' },
    ])
    expect(response?.message.content).toEqual([
      { type: "tool-call", id: "call_1", name: "lookup", input: { query: "weather" } },
    ])
  })

  test("authoritative text-end value replaces accumulated deltas", () => {
    const response = LLMResponse.fromEvents([
      LLMEvent.textStart({ id: "t1" }),
      LLMEvent.textDelta({ id: "t1", text: "Hel" }),
      LLMEvent.textEnd({ id: "t1", text: "Hello!" }),
      LLMEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([{ type: "text", text: "Hello!" }])
    expect(response?.text).toBe("Hello!")
  })

  test("text-end without value keeps joined deltas", () => {
    const response = LLMResponse.fromEvents([
      LLMEvent.textStart({ id: "t1" }),
      LLMEvent.textDelta({ id: "t1", text: "Hel" }),
      LLMEvent.textDelta({ id: "t1", text: "lo" }),
      LLMEvent.textEnd({ id: "t1" }),
      LLMEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([{ type: "text", text: "Hello" }])
    expect(response?.text).toBe("Hello")
  })

  test("authoritative reasoning-end value replaces only its own fragment", () => {
    const response = LLMResponse.fromEvents([
      LLMEvent.reasoningStart({ id: "r1:0" }),
      LLMEvent.reasoningDelta({ id: "r1:0", text: "First summ" }),
      LLMEvent.reasoningEnd({ id: "r1:0", text: "First summary." }),
      LLMEvent.reasoningStart({ id: "r1:1" }),
      LLMEvent.reasoningDelta({ id: "r1:1", text: "Second summary." }),
      LLMEvent.reasoningEnd({ id: "r1:1" }),
      LLMEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([
      { type: "reasoning", text: "First summary." },
      { type: "reasoning", text: "Second summary." },
    ])
    expect(response?.reasoning).toBe("First summary.Second summary.")
  })

  test("end value recovers a fragment that streamed no deltas", () => {
    const response = LLMResponse.fromEvents([
      LLMEvent.textStart({ id: "t1" }),
      LLMEvent.textEnd({ id: "t1", text: "Hello!" }),
      LLMEvent.finish({ reason: "stop" }),
    ])

    expect(response?.message.content).toEqual([{ type: "text", text: "Hello!" }])
    expect(response?.text).toBe("Hello!")
  })

  test("message helpers read the same text, reasoning and tool calls as the events", () => {
    const response = LLMResponse.fromEvents([
      LLMEvent.reasoningDelta({ id: "r1", text: "Think" }),
      LLMEvent.reasoningEnd({ id: "r1", text: "Thought." }),
      LLMEvent.textDelta({ id: "t1", text: "Hel" }),
      LLMEvent.textEnd({ id: "t1", text: "Hello" }),
      LLMEvent.textEnd({ id: "t2", text: " there" }),
      LLMEvent.toolCall({ id: "call_1", name: "lookup", input: { query: "weather" } }),
      LLMEvent.toolCall({ id: "call_2", name: "web_search", input: {}, providerExecuted: true }),
      LLMEvent.textDelta({ id: "t1", text: "!" }),
      LLMEvent.finish({ reason: "tool-calls" }),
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
      LLMEvent.toolInputStart({ id: "call_1", name: "lookup" }),
      LLMEvent.toolInputDelta({ id: "call_1", name: "lookup", text: '{"query":"partial' }),
      LLMEvent.toolInputError({
        id: "call_1",
        name: "lookup",
        raw: '{"query":"partial',
      }),
    ])

    expect(state.toolInputs).toEqual({})
    expect(state.message.content).toEqual([])
  })
})

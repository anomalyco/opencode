import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { ai, type TextRequest, Message, ToolCallPart, ToolDefinition } from "../src/effect.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Auth } from "../src/route/auth.js"
import { sanitizeSurrogates } from "../src/utils/sanitize.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({
  id: "gpt-4o-mini",
  provider: "openai",
  api: OpenAIChat.api.with({
    baseURL: "https://api.openai.test/v1/",
    auth: Auth.bearer("test"),
    metadataKey: "openai",
  }),
})

const tool = new ToolDefinition({
  name: "lookup",
  description: "Look something up",
  inputSchema: { type: "object", properties: { query: { type: "string" } } },
})

// Mirrors request preparation: sanitize everything but the model, then normalize the copies back into classes.
const sanitizeRequest = (request: TextRequest) =>
  ai.request({ ...request, ...sanitizeSurrogates({ ...request, model: undefined }), model: request.model })

describe("sanitizeSurrogates", () => {
  test("replaces lone surrogates in nested message text, tool input, and tool output", () => {
    const sanitized = sanitizeRequest(
      ai.request({
        model,
        system: "system \uD800",
        tools: [tool],
        messages: [
          Message.user("user \uDC00 \u{1F600}"),
          Message.assistant([
            ToolCallPart.make({ id: "call_1", name: "lookup", input: { "q\uD800": "input \uDC00" } }),
          ]),
          Message.tool({ id: "call_1", name: "lookup", result: { output: ["result \uD800", "valid"] } }),
        ],
      }),
    )

    expect(sanitized.messages.every((message) => Schema.is(Message)(message))).toBe(true)
    expect(sanitized.tools[0]).toBe(tool)
    expect(sanitized.system).toEqual([{ type: "text", text: "system \uFFFD" }])
    expect(sanitized.messages).toEqual([
      Message.user("user \uFFFD \u{1F600}"),
      Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { "q\uFFFD": "input \uFFFD" } })]),
      Message.tool({ id: "call_1", name: "lookup", result: { output: ["result \uFFFD", "valid"] } }),
    ])
  })

  test("drops NUL bytes in message text, tool input, tool output, and keys", () => {
    const messages = [
      Message.user("HEAD\u0000multi_ack thin-pack"),
      Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { "q\u0000k": "in\u0000put" } })]),
      Message.tool({ id: "call_1", name: "lookup", result: { output: ["\u0000\u0000", "result \u0000"] } }),
    ]
    const sanitized = sanitizeRequest(
      ai.request({ model, system: "system \u0000prompt", tools: [tool], messages, maxTokens: 10 }),
    )

    expect(sanitized.messages.every((message) => Schema.is(Message)(message))).toBe(true)
    expect(sanitized.system).toEqual([{ type: "text", text: "system prompt" }])
    expect(sanitized.messages).toEqual([
      Message.user("HEADmulti_ack thin-pack"),
      Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { qk: "input" } })]),
      Message.tool({ id: "call_1", name: "lookup", result: { output: ["", "result "] } }),
    ])
    expect(sanitized.tools[0]).toBe(tool)
    expect(sanitized.maxTokens).toBe(10)
  })

  test("shares NUL-free messages and repairs only the ones that need it", () => {
    const clean = Message.user("hello")
    const poisoned = Message.user("abc\u0000def")
    const output = sanitizeSurrogates({ messages: [clean, poisoned] })

    expect(output.messages[0]).toBe(clean)
    expect(output.messages[1]).not.toBe(poisoned)
    expect(output.messages[1]).toEqual(Message.user("abcdef"))
    expect(sanitizeSurrogates({ text: "no nul" }).text).toBe("no nul")
  })

  test("keeps clean requests equal and shares unchanged nested values", () => {
    const messages = [Message.user("hello \u{1F600}"), Message.assistant("hi")]
    const request = ai.request({
      model,
      system: "system",
      tools: [tool],
      messages: [...messages, Message.user("bad \uD800")],
      maxTokens: 10,
      native: { nested: { list: ["a", "b"] } },
    })
    const sanitized = sanitizeRequest(request)

    expect(sanitized.messages.slice(0, 2)).toEqual(request.messages.slice(0, 2))
    expect(sanitized.messages[0]).toBe(request.messages[0])
    expect(sanitized.messages[1]).toBe(request.messages[1])
    expect(sanitized.messages[2]).not.toBe(request.messages[2])
    expect(sanitized.messages[2]).toEqual(Message.user("bad \uFFFD"))
    expect(sanitized.tools[0]).toBe(request.tools[0])
    expect(sanitized.maxTokens).toBe(10)

    const input = request
    const output = sanitizeSurrogates(input)
    expect(output.system).toBe(input.system)
    expect(output.tools).toBe(input.tools)
    expect(output.native).toBe(input.native)
    expect(output.messages).not.toBe(input.messages)

    const clean = ai.request({ model, system: "system", tools: [tool], messages })
    expect(sanitizeRequest(clean)).toEqual(clean)
    expect(sanitizeSurrogates(clean).messages).toBe(clean.messages)
  })

  test("preserves prototype, __proto__, and own-enumerable semantics", () => {
    const withProto = Object.defineProperty({ ok: "a\uD800" }, "__proto__", {
      value: { nested: "b\uDC00" },
      enumerable: true,
      configurable: true,
      writable: true,
    })
    const sanitizedProto = sanitizeSurrogates(withProto)
    expect(Object.getPrototypeOf(sanitizedProto)).toBe(Object.prototype)
    expect(Object.getOwnPropertyDescriptor(sanitizedProto, "__proto__")?.value).toEqual({ nested: "b\uFFFD" })
    expect(sanitizedProto.ok).toBe("a\uFFFD")

    const nullProto = Object.assign(Object.create(null), { a: "ok" })
    const sanitizedNullProto = sanitizeSurrogates(nullProto)
    expect(Object.getPrototypeOf(sanitizedNullProto)).toBe(Object.prototype)
    expect(sanitizedNullProto).toEqual({ a: "ok" })

    class SubArray extends Array<string> {}
    const sub = new SubArray("a", "b")
    const sanitizedSub = sanitizeSurrogates(sub)
    expect(sanitizedSub).not.toBe(sub)
    expect(sanitizedSub).toBeInstanceOf(SubArray)

    const sym = Symbol("hidden")
    const withExtra: Record<PropertyKey, unknown> = { a: "ok", b: "bad\uD800", [sym]: "skip" }
    Object.defineProperty(withExtra, "nonEnum", { value: "skip", enumerable: false })
    const sanitizedExtra = sanitizeSurrogates(withExtra)
    expect(Object.getOwnPropertyNames(sanitizedExtra)).toEqual(["a", "b"])
    expect(Object.getOwnPropertySymbols(sanitizedExtra)).toEqual([])
  })
})

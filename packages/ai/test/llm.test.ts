import { internal } from "../src/api-internal.js"
import { describe, expect, test } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import {
  ai,
  CacheHint,
  GenerationOptions,
  type TextRequestInput,
  Message,
  StreamEvent,
  ToolEntry,
  ToolMessage,
  ToolNamespace,
  ToolResultPart,
  ToolResultValue,
} from "../src/effect.js"
import { OpenAI } from "../src/providers/openai.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import * as OpenAIResponses from "../src/protocols/openai-responses.js"
import {
  type LanguageModel,
  SystemMessage,
  ToolCallPart,
  ToolDefinition,
  UserMessage,
} from "../src/schema/index.js"
import { fixedResponse } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"
import { languageModel } from "./lib/model.js"

const chatApi = OpenAIChat.api
const responsesApi = OpenAIResponses.api

describe("llm constructors", () => {
  test("normalizes recursive tool namespaces", () => {
    const request = ai.request({
      model: languageModel({ id: "fake-model", provider: "fake", api: responsesApi }),
      prompt: "Hello",
      tools: [
        {
          type: "namespace",
          name: "crm",
          description: "Customer management",
          tools: [
            { name: "lookup", description: "Look up a customer", inputSchema: { type: "object" } },
            {
              type: "namespace",
              name: "orders",
              tools: [{ name: "list", description: "List orders", inputSchema: { type: "object" } }],
            },
          ],
        },
      ],
    })

    expect(request.tools[0]).toEqual({
      type: "namespace",
      name: "crm",
      description: "Customer management",
      tools: [
        expect.objectContaining({ type: "tool", name: "lookup" }),
        {
          type: "namespace",
          name: "orders",
          description: undefined,
          tools: [expect.objectContaining({ type: "tool", name: "list" })],
        },
      ],
    })
    expect(request.tools[0]).toEqual(
      ToolNamespace.make({
        name: "crm",
        description: "Customer management",
        tools: request.tools[0]!.type === "namespace" ? request.tools[0].tools : [],
      }),
    )
    expect(Schema.decodeUnknownSync(ToolEntry)(Schema.encodeUnknownSync(ToolEntry)(request.tools[0]))).toEqual(
      request.tools[0],
    )
  })

  test("normalizes ergonomic input into a plain request", () => {
    const request = ai.request({
      model: languageModel({ id: "fake-model", provider: "fake", api: chatApi }),
      system: "You are concise.",
      prompt: "Say hello.",
    })

    expect(Object.getPrototypeOf(request)).toBe(Object.prototype)
    expect(request.model.kind).toBe("language")
    expect(request.messages[0]).toBeInstanceOf(UserMessage)
    expect(request.system).toEqual([{ type: "text", text: "You are concise." }])
    expect(request.messages[0]?.content).toEqual([{ type: "text", text: "Say hello." }])
    expect(request.maxTokens).toBeUndefined()
    expect(request.tools).toEqual([])
  })

  test("edits requests with a spread or by passing them back to ai.request", () => {
    const base = ai.request({
      model: languageModel({ id: "fake-model", provider: "fake", api: chatApi }),
      prompt: "Say hello.",
    })
    const updated = {
      ...base,
      maxTokens: 20,
      messages: [...base.messages, Message.assistant("Hi.")],
    }

    expect(updated.model).toBe(base.model)
    expect(updated.maxTokens).toBe(20)
    expect(updated.messages.map((message) => message.role)).toEqual(["user", "assistant"])
    expect(ai.request(updated)).toEqual(updated)
    expect(ai.request(updated).messages[1]).toBe(updated.messages[1])

    const prompted = ai.request({
      ...updated,
      system: "Be brief.",
      messages: [...updated.messages, Message.user("Again.")],
    })
    expect(prompted.system).toEqual([{ type: "text", text: "Be brief." }])
    expect(prompted.messages.map((message) => message.role)).toEqual(["user", "assistant", "user"])
  })

  test("lists the portable knobs", () => {
    expect(Object.keys(GenerationOptions.fields)).toEqual([
      "maxTokens",
      "temperature",
      "topP",
      "topK",
      "frequencyPenalty",
      "presencePenalty",
      "seed",
      "stop",
    ])
  })

  test("keeps request options separate from route defaults", () => {
    const request = ai.request({
      model: languageModel({
        id: "fake-model",
        provider: "fake",
        api: chatApi.with({
          options: {
            maxTokens: 100,
            temperature: 1,
            native: { store: false, metadata: { model: true } },
            http: { body: { metadata: { model: true } }, headers: { "x-shared": "model" }, query: { model: "1" } },
          },
        }),
      }),
      prompt: "Say hello.",
      temperature: 0,
      native: { store: true, metadata: { request: true } },
      http: { headers: { "x-shared": "request" }, body: { metadata: { request: true } }, query: { request: "1" } },
    })

    expect(request.temperature).toBe(0)
    expect(request.maxTokens).toBeUndefined()
    expect(request.native).toEqual({ store: true, metadata: { request: true } })
    expect(request.http).toEqual({
      headers: { "x-shared": "request" },
      body: { metadata: { request: true } },
      query: { request: "1" },
    })
  })

  test("carries model defaults and compatibility through route model selection", () => {
    const model = languageModel({
      id: "kimi-k2",
      provider: "openai",
      api: chatApi,
      options: {
        maxTokens: 1_024,
        stop: ["END"],
        native: { parallelToolCalls: false },
        http: { body: { extra_body: true } },
      },
      compatibility: { sanitizer: "moonshot" },
    })
    const request = ai.request({ model, prompt: "Say hello." })

    expect(request.model.options).toMatchObject({ maxTokens: 1_024, stop: ["END"] })
    expect(request.model.options?.native).toEqual({ parallelToolCalls: false })
    expect(request.model.options?.http).toEqual({ body: { extra_body: true } })
    expect(request.model.compatibility).toEqual({ sanitizer: "moonshot" })
    expect(request.maxTokens).toBeUndefined()
    expect(request.native).toBeUndefined()
    expect(request.http).toBeUndefined()
  })

  test("reads tool choice strings only as modes", () => {
    const model = languageModel({ id: "fake-model", provider: "fake", api: chatApi })
    const choose = (toolChoice: TextRequestInput["toolChoice"]) =>
      ai.request({ model, prompt: "Use tools if needed.", toolChoice }).toolChoice

    expect(choose("auto")).toEqual({ type: "auto" })
    expect(choose("none")).toEqual({ type: "none" })
    expect(choose("required")).toEqual({ type: "required" })
    expect(choose({ type: "tool", name: "required" })).toEqual({ type: "tool", name: "required" })
    // @ts-expect-error a string is always a mode
    expect(() => choose("lookup")).toThrow('force a tool with { type: "tool", name: "lookup" }')
  })

  test("builds assistant tool calls and tool result messages", () => {
    const call = ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })
    const objectResult = ToolResultPart.make({ id: "call_1", name: "lookup", result: { temperature: 72 } })
    const textResult = ToolResultPart.make({ id: "call_2", name: "lookup", result: "22°C and clear" })
    const jsonStringResult = ToolResultPart.make({
      id: "call_3",
      name: "lookup",
      result: "22°C and clear",
      resultType: "json",
    })

    expect(Message.assistant([call]).content).toEqual([call])
    expect(ToolResultValue.make("22°C and clear")).toEqual({ type: "text", value: "22°C and clear" })
    expect(ToolResultValue.make({ temperature: 72 })).toEqual({ type: "json", value: { temperature: 72 } })
    expect(ToolResultValue.make("22°C and clear", "json")).toEqual({ type: "json", value: "22°C and clear" })
    expect(Message.tool(objectResult).content).toEqual([
      { type: "tool-result", id: "call_1", name: "lookup", result: { type: "json", value: { temperature: 72 } } },
    ])
    expect(Message.tool({ id: "call_2", name: "lookup", result: "22°C and clear" }).content).toEqual([textResult])
    expect(
      Message.tool({ id: "call_3", name: "lookup", result: "22°C and clear", resultType: "json" }).content,
    ).toEqual([jsonStringResult])

    const grouped = Message.tool([
      { id: "call_2", name: "lookup", result: "22°C and clear" },
      objectResult,
      { id: "call_3", name: "lookup", result: "22°C and clear", resultType: "json" },
    ])
    expect(grouped).toBeInstanceOf(ToolMessage)
    expect(grouped.content).toEqual([textResult, objectResult, jsonStringResult])
  })

  test("builds chronological text-only system updates separately from the initial system prompt", () => {
    const update = Message.system([
      { type: "text", text: "Use parameterized SQL.", cache: new CacheHint({ type: "ephemeral" }) },
    ])
    const request = ai.request({
      model: languageModel({ id: "fake-model", provider: "fake", api: chatApi }),
      system: "Initial operator prompt.",
      messages: [Message.user("Review this."), update],
    })

    expect(update).toBeInstanceOf(SystemMessage)
    expect(update).toEqual({
      role: "system",
      content: [{ type: "text", text: "Use parameterized SQL.", cache: { type: "ephemeral" } }],
    })
    expect(request.system).toEqual([{ type: "text", text: "Initial operator prompt." }])
    expect(request.messages.map((message) => message.role)).toEqual(["user", "system"])
  })

  test("generates and streams from input or a prebuilt request", async () => {
    const model = OpenAI.openai({ apiKey: "test", baseURL: "https://openai.test/v1" }).model("gpt-4o-mini", {
      api: "chat-completions",
    })
    const layer = fixedResponse(
      sseEvents({ choices: [{ delta: { content: "Hello" } }] }, { choices: [{ delta: {}, finish_reason: "stop" }] }),
    )
    const input = { model, prompt: "Say hello." }
    const request = ai.request(input)
    const generated = await Effect.runPromise(ai.generate(input).pipe(Effect.provide(layer)))
    const generatedFromRequest = await Effect.runPromise(ai.generate(request).pipe(Effect.provide(layer)))
    expect(Message.text(generated.message)).toBe("Hello")
    expect(Message.text(generatedFromRequest.message)).toBe(Message.text(generated.message))

    const streamed = await Effect.runPromise(ai.stream(input).pipe(Stream.runCollect, Effect.provide(layer)))
    const streamedFromRequest = await Effect.runPromise(
      ai.stream(request).pipe(Stream.runCollect, Effect.provide(layer)),
    )
    expect(Array.from(streamed).some((event) => event.type === "text-delta")).toBe(true)
    expect(streamedFromRequest).toEqual(streamed)
  })
})

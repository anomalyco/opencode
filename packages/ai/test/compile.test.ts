import { describe, expect, test } from "bun:test"
import { Effect, Ref, Schema } from "effect"
import { HttpClientRequest, HttpClientResponse } from "effect/http"
import { ai, AIError, Message, ToolCallPart, ToolDefinition, ToolNamespace, ToolResultPart, TextPart } from "../src/effect.js"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import { BedrockConverse } from "../src/protocols/bedrock-converse.js"
import { CohereChat } from "../src/protocols/cohere-chat.js"
import { Gemini } from "../src/protocols/gemini.js"
import { GoogleInteractions } from "../src/protocols/google-interactions.js"
import { MistralChat } from "../src/protocols/mistral-chat.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenResponses } from "../src/protocols/open-responses.js"
import { OpenResponsesContinuation } from "../src/protocols/open-responses-continuation.js"
import { OpenAIResponses } from "../src/protocols/openai-responses.js"
import { Auth } from "../src/route/auth.js"
import { compileRequest } from "../src/route/client.js"
import { mergeNativeOptions } from "../src/schema/index.js"
import { it } from "./lib/effect.js"
import { dynamicResponse } from "./lib/http.js"
import { deltaChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"
import { languageModel } from "./lib/model.js"

const TargetJson = Schema.fromJsonString(Schema.Unknown)
const decodeJson = Schema.decodeUnknownSync(TargetJson)
const openaiChat = OpenAIChat.api.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" })

describe("request option precedence", () => {
  test("deep-merges provider option records and replaces arrays, primitives, and null", () => {
    const merged = mergeNativeOptions(
      {
        include: ["route"],
        metadata: { route: true, shared: "route" },
        nullable: "route",
        primitive: "route",
      },
      {
        include: ["model"],
        metadata: { model: true, shared: "model" },
        nullable: null,
        primitive: "model",
      },
      { metadata: { request: true }, primitive: false },
    )

    expect(merged).toEqual({
      include: ["model"],
      metadata: { route: true, model: true, request: true, shared: "model" },
      nullable: null,
      primitive: false,
    })
  })

  it.effect("compiles bodies with route defaults, model defaults, and call options in order", () =>
    Effect.gen(function* () {
      const api = OpenAIChat.api.with({
        baseURL: "https://api.openai.test/v1/",
        auth: Auth.bearer("test"),
        options: {
          maxTokens: 10,
          temperature: 1,
          stop: ["route"],
          native: { store: false, reasoningEffort: "low" },
        },
      })
      const model = languageModel({
        id: "gpt-4o-mini",
        provider: "openai",
        api,
        options: {
          maxTokens: 20,
          temperature: 0.5,
          frequencyPenalty: 0.25,
          stop: ["model"],
          native: { reasoningEffort: "medium" },
        },
      })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Say hello.",
          maxTokens: 30,
          topP: 0.9,
          stop: ["request"],
          native: { store: true },
        }),
      )

      expect(prepared.body).toMatchObject({
        model: "gpt-4o-mini",
        stream: true,
        max_completion_tokens: 30,
        temperature: 0.5,
        top_p: 0.9,
        frequency_penalty: 0.25,
        store: true,
        reasoning_effort: "medium",
      })
      expect(prepared.body.stop).toEqual(["request"])
    }),
  )

  it.effect("drops sampling options the model marks unsupported", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({
            id: "gpt-5.5",
            provider: "openai",
            api: openaiChat,
            capabilities: { temperature: false, topP: false },
            options: { temperature: 0.5 },
          }),
          prompt: "Say hello.",
          topP: 0.9,
          maxTokens: 30,
        }),
      )

      expect(prepared.body.temperature).toBeUndefined()
      expect(prepared.body.top_p).toBeUndefined()
      expect(prepared.body.max_completion_tokens).toBe(30)
    }),
  )

  it.effect("keeps the last tool definition for duplicate names", () =>
    Effect.gen(function* () {
      const request = ai.request({
        model: languageModel({ id: "gpt-4o-mini", provider: "openai", api: openaiChat }),
        prompt: "Use a tool.",
      })
      const prepared = yield* compileRequest({
        ...request,
        tools: [
          ToolDefinition.make({ name: "lookup", description: "old", inputSchema: { type: "object" } }),
          ToolDefinition.make({ name: "search", description: "search", inputSchema: { type: "object" } }),
          ToolDefinition.make({ name: "lookup", description: "new", inputSchema: { type: "object" } }),
        ],
      })

      expect(prepared.body.tools).toEqual([
        {
          type: "function",
          function: { name: "lookup", description: "new", parameters: { type: "object" }, strict: false },
        },
        {
          type: "function",
          function: { name: "search", description: "search", parameters: { type: "object" }, strict: false },
        },
      ])
    }),
  )

  it.effect("deduplicates tools within each namespace", () =>
    Effect.gen(function* () {
      const request = ai.request({
        model: languageModel({
          id: "gpt-5.4",
          provider: "openai",
          api: OpenAIResponses.api.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
        }),
        prompt: "Hello",
      })
      const prepared = yield* compileRequest({
        ...request,
        tools: [
          ToolDefinition.make({ name: "crm", description: "Top-level CRM tool", inputSchema: {} }),
          ToolNamespace.make({
            name: "crm",
            description: "CRM tools",
            tools: [
              ToolDefinition.make({ name: "lookup", description: "old", inputSchema: {} }),
              ToolDefinition.make({ name: "search", description: "search", inputSchema: {} }),
              ToolDefinition.make({ name: "lookup", description: "new", inputSchema: {} }),
            ],
          }),
          ToolNamespace.make({
            name: "support",
            description: "Support tools",
            tools: [ToolDefinition.make({ name: "lookup", description: "support", inputSchema: {} })],
          }),
        ],
      })

      expect(prepared.body.tools).toEqual([
        {
          type: "function",
          name: "crm",
          description: "Top-level CRM tool",
          parameters: { type: "object" },
          strict: false,
        },
        {
          type: "namespace",
          name: "crm",
          description: "CRM tools",
          tools: [
            { type: "function", name: "lookup", description: "new", parameters: { type: "object" }, strict: false },
            { type: "function", name: "search", description: "search", parameters: { type: "object" }, strict: false },
          ],
        },
        {
          type: "namespace",
          name: "support",
          description: "Support tools",
          tools: [
            { type: "function", name: "lookup", description: "support", parameters: { type: "object" }, strict: false },
          ],
        },
      ])
    }),
  )

  it.effect("forces a namespaced tool under its flattened name on flat protocols", () =>
    Effect.forEach(
      [
        AnthropicMessages,
        BedrockConverse,
        CohereChat,
        Gemini,
        GoogleInteractions,
        MistralChat,
        OpenAIChat,
        OpenResponses,
      ],
      (protocol) =>
        Effect.gen(function* () {
          const prepared = yield* compileRequest(
            ai.request({
              model: languageModel({
                id: "test-model",
                provider: "custom",
                api: protocol.api.with({ baseURL: "https://example.invalid/v1", auth: Auth.bearer("unused") }),
              }),
              prompt: "Look up a customer",
              tools: [
                ToolNamespace.make({
                  name: "crm",
                  description: "CRM tools",
                  tools: [ToolDefinition.make({ name: "lookup", description: "Look up", inputSchema: {} })],
                }),
              ],
              toolChoice: { type: "tool", name: "crm.lookup" },
            }),
          )
          const body = JSON.stringify(prepared.body)
          expect(body).toContain("crm_lookup")
          expect(body).not.toContain("crm.lookup")
        }),
      { discard: true },
    ),
  )

  it.effect("sends unknown native options as written, and typed ones keep their mapping", () =>
    Effect.forEach(
      [
        [AnthropicMessages, { future: 1 }, { future: 1 }],
        [BedrockConverse, { future: 1 }, { additionalModelRequestFields: { future: 1 } }],
        [CohereChat, { future: 1 }, { future: 1 }],
        [Gemini, { future: 1 }, { generationConfig: { future: 1 } }],
        [GoogleInteractions, { future: 1 }, { future: 1 }],
        [MistralChat, { future: 1 }, { future: 1 }],
        [OpenAIChat, { future: 1 }, { future: 1 }],
        [OpenResponses, { future: 1 }, { future: 1 }],
        [OpenAIResponses, { future: 1 }, { future: 1 }],
        // A mapped field wins a collision, and a typed option the API doesn't map is still dropped.
        [
          OpenAIChat,
          { reasoningEffort: "high", reasoning_effort: "low", reasoningSummary: "auto" },
          { reasoning_effort: "high" },
        ],
      ] as const,
      ([protocol, native, expected]) =>
        Effect.gen(function* () {
          const prepared = yield* compileRequest(
            ai.request({
              model: languageModel({
                id: "test-model",
                provider: "custom",
                api: protocol.api.with({ baseURL: "https://example.invalid/v1", auth: Auth.bearer("unused") }),
              }),
              prompt: "Hi",
              native,
            }),
          )
          expect(prepared.body).toMatchObject(expected)
          expect(prepared.body).not.toHaveProperty("reasoningSummary")
        }),
      { discard: true },
    ),
  )

  it.effect("flattens a forced choice only when it names a namespaced tool", () =>
    Effect.gen(function* () {
      const choose = (name: string) =>
        compileRequest(
          ai.request({
            model: languageModel({ id: "gpt-4o-mini", provider: "openai", api: openaiChat }),
            prompt: "Hi",
            tools: [
              ToolDefinition.make({ name: "foo_bar", description: "Top level", inputSchema: {} }),
              ToolNamespace.make({
                name: "crm",
                description: "CRM tools",
                tools: [ToolDefinition.make({ name: "customer.lookup", description: "Look up", inputSchema: {} })],
              }),
            ],
            toolChoice: { type: "tool", name: name },
          }),
        ).pipe(Effect.map((prepared) => prepared.body.tool_choice))
      // A dotted leaf flattens as flattenTools names it.
      expect(yield* choose("crm.customer.lookup")).toEqual({
        type: "function",
        function: { name: "crm_customer.lookup" },
      })
      // A dotted name that isn't a namespaced tool fails before sending, not matched to foo_bar.
      const error = yield* choose("foo.bar").pipe(Effect.flip)
      expect(error.reason).toMatchObject({
        _tag: "InvalidRequest",
        message: 'Tool choice names "foo.bar", which is not one of the request\'s tools',
      })
    }),
  )

  it.effect("flattens a forced choice for a namespace a tool update adds", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({
            id: "claude-opus-5",
            provider: "anthropic",
            api: AnthropicMessages.api.with({ baseURL: "https://api.anthropic.test/v1/", auth: Auth.bearer("unused") }),
            capabilities: { tools: { updates: ["add", "remove", "replace"] } },
          }),
          messages: [
            Message.user("Hi"),
            Message.tools({
              add: [
                ToolNamespace.make({
                  name: "crm",
                  description: "CRM tools",
                  tools: [ToolDefinition.make({ name: "lookup", description: "Look up", inputSchema: {} })],
                }),
              ],
            }),
            Message.user("Look up a customer"),
          ],
          toolChoice: { type: "tool", name: "crm.lookup" },
        }),
      )
      expect(prepared.body.tool_choice).toMatchObject({ type: "tool", name: "crm_lookup" })
    }),
  )

  it.effect("flattens namespaces when a flat protocol's body is built directly", () =>
    Effect.gen(function* () {
      const body = yield* OpenAIChat.protocol.body.from(
        ai.request({
          model: languageModel({ id: "gpt-4o-mini", provider: "openai", api: openaiChat }),
          tools: [
            ToolNamespace.make({
              name: "crm",
              description: "CRM tools",
              tools: [ToolDefinition.make({ name: "lookup", description: "Look up", inputSchema: {} })],
            }),
          ],
          messages: [
            Message.user("Look up a customer"),
            Message.assistant(ToolCallPart.make({ id: "call_1", name: "lookup", namespace: "crm", input: {} })),
          ],
          toolChoice: { type: "tool", name: "crm.lookup" },
        }),
      )
      const json = JSON.stringify(body)
      expect(json).toContain("crm_lookup")
      expect(json).not.toContain("crm.lookup")
      expect(body.messages).toMatchObject([
        { role: "user" },
        { role: "assistant", tool_calls: [{ function: { name: "crm_lookup" } }] },
      ])
    }),
  )

  it.effect("normalizes tool history before protocol lowering", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({ id: "gpt-4o-mini", provider: "openai", api: openaiChat }),
          messages: [
            Message.assistant(ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })),
            Message.user("Continue."),
          ],
        }),
      )

      expect(prepared.body.messages).toMatchObject([
        { role: "assistant", tool_calls: [{ id: "call_1", function: { name: "lookup" } }] },
        { role: "tool", tool_call_id: "call_1", content: "Tool result missing" },
        { role: "user", content: "Continue." },
      ])
    }),
  )

  it.effect("applies model HTTP defaults before request HTTP overlays", () =>
    ai
      .generate(
        ai.request({
          model: languageModel({
            id: "gpt-4o-mini",
            provider: "openai",
            api: OpenAIChat.api.with({
              baseURL: "https://api.openai.test/v1/",
              auth: Auth.bearer("fresh-key"),
              options: {
                http: {
                  headers: { "x-route": "route", "x-shared": "route" },
                  body: { metadata: { route: true, shared: "route" }, value: "route" },
                  query: { route: "1", shared: "route" },
                },
              },
            }),
            options: {
              http: {
                headers: { "x-model": "model", "x-shared": "model" },
                body: { metadata: { model: true, shared: "model" }, value: "model" },
                query: { model: "1", shared: "model" },
              },
            },
          }),
          prompt: "Say hello.",
          http: {
            headers: { "x-request": "request" },
            body: { metadata: { request: true }, value: null },
            query: { request: "1" },
          },
        }),
      )
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(web.url).toBe("https://api.openai.test/v1/chat/completions?route=1&shared=model&model=1&request=1")
              expect(web.headers.get("authorization")).toBe("Bearer fresh-key")
              expect(web.headers.get("x-route")).toBe("route")
              expect(web.headers.get("x-model")).toBe("model")
              expect(web.headers.get("x-request")).toBe("request")
              expect(web.headers.get("x-shared")).toBe("model")
              expect(decodeJson(input.text)).toMatchObject({
                metadata: { route: true, model: true, request: true, shared: "model" },
                value: null,
              })
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("transforms the final HTTP request after serialization and authentication", () =>
    ai
      .generate(
        ai.request({
          model: languageModel({
            id: "gpt-4o-mini",
            provider: "openai",
            api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("fresh-key") }),
          }),
          prompt: "Say hello.",
        }),
        {
          http: (request, handler) =>
            Effect.gen(function* () {
              return yield* handler(
                request.pipe(
                  HttpClientRequest.setUrl("https://proxy.test/v1/chat/completions"),
                  HttpClientRequest.setMethod("PUT"),
                  HttpClientRequest.setHeader("x-plugin", "transformed"),
                  HttpClientRequest.bodyText(JSON.stringify({ transformed: true }), "application/custom+json"),
                ),
              )
            }),
        },
      )
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(web.url).toBe("https://proxy.test/v1/chat/completions")
              expect(web.method).toBe("PUT")
              expect(web.headers.get("x-plugin")).toBe("transformed")
              expect(web.headers.get("content-type")).toBe("application/custom+json")
              expect(decodeJson(input.text)).toEqual({ transformed: true })
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("transforms the HTTP response before protocol decoding", () =>
    Effect.gen(function* () {
      const response = yield* ai
        .generate(
          ai.request({
            model: languageModel({
              id: "gpt-4o-mini",
              provider: "openai",
              api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("test") }),
            }),
            prompt: "Say hello.",
          }),
          {
            http: (request, handler) =>
              Effect.gen(function* () {
                const response = yield* handler(request)
                return HttpClientResponse.fromWeb(
                  response.request,
                  new Response((yield* response.text).replace("network", "hooked"), {
                    status: response.status,
                    headers: response.headers,
                  }),
                )
              }),
          },
        )
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.succeed(
                input.respond(sseEvents(deltaChunk({ content: "network" }, "stop")), {
                  headers: { "content-type": "text/event-stream" },
                }),
              ),
            ),
          ),
        )

      expect(Message.text(response.message)).toBe("hooked")
    }),
  )

  it.effect("can inspect an error response and retry the native request", () =>
    Effect.gen(function* () {
      const attempts = yield* Ref.make(0)
      const response = yield* ai
        .generate(
          ai.request({
            model: languageModel({
              id: "gpt-4o-mini",
              provider: "openai",
              api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("stale") }),
            }),
            prompt: "Say hello.",
          }),
          {
            http: (request, handler) =>
              Effect.gen(function* () {
                const response = yield* handler(request)
                expect(response.status).toBe(401)
                return yield* handler(HttpClientRequest.setHeader(request, "authorization", "Bearer refreshed"))
              }),
          },
        )
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                yield* Ref.update(attempts, (value) => value + 1)
                if (input.request.headers.authorization !== "Bearer refreshed")
                  return input.respond("unauthorized", { status: 401 })
                return input.respond(sseEvents(deltaChunk({ content: "retried" }, "stop")), {
                  headers: { "content-type": "text/event-stream" },
                })
              }),
            ),
          ),
        )

      expect(Message.text(response.message)).toBe("retried")
      expect(yield* Ref.get(attempts)).toBe(2)
    }),
  )

  it.effect("sanitizes outbound JSON without an HTTP overlay", () =>
    ai
      .generate(
        ai.request({
          model: languageModel({
            id: "gpt-4o-mini",
            provider: "openai",
            api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("test") }),
          }),
          prompt: "hello \uD800 \u{1F600}",
        }),
      )
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              expect(decodeJson(input.text)).toMatchObject({
                messages: [{ role: "user", content: "hello \uFFFD \u{1F600}" }],
              })
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("sanitizes unpaired surrogates throughout outbound JSON", () =>
    ai
      .generate(
        ai.request({
          model: languageModel({
            id: "gpt-4o-mini",
            provider: "openai",
            api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("test") }),
          }),
          system: "system \uD800 \u{1F600}",
          messages: [
            Message.user("user \uDC00"),
            Message.assistant([
              TextPart.make("assistant \uD800"),
              ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "input \uDC00" } }),
            ]),
            Message.tool({ id: "call_1", name: "lookup", result: { output: "result \uD800" } }),
          ],
          http: { body: { metadata: { "key\uD800": ["overlay \uDC00", "valid \u{1F600}"] } } },
        }),
      )
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              expect(decodeJson(input.text)).toMatchObject({
                messages: [
                  { role: "system", content: "system \uFFFD \u{1F600}" },
                  { role: "user", content: "user \uFFFD" },
                  {
                    role: "assistant",
                    content: "assistant \uFFFD",
                    tool_calls: [{ function: { arguments: '{"query":"input \uFFFD"}' } }],
                  },
                  { role: "tool", content: '{"output":"result \uFFFD"}' },
                ],
                metadata: { "key\uFFFD": ["overlay \uFFFD", "valid \u{1F600}"] },
              })
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("applies raw body overlays after protocol lowering", () =>
    ai
      .generate(
        ai.request({
          model: languageModel({
            id: "gpt-4o-mini",
            provider: "openai",
            api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("test") }),
          }),
          prompt: "Say hello.",
          http: { body: { model: "gpt-5", messages: [], tools: [] } },
        }),
      )
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              expect(decodeJson(input.text)).toMatchObject({ model: "gpt-5", messages: [], tools: [] })
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("uses the Anthropic default before call maxTokens", () =>
    Effect.gen(function* () {
      const api = AnthropicMessages.api.with({
        baseURL: "https://api.anthropic.test/v1/",
        auth: Auth.header("x-api-key", "test"),
      })
      const model = languageModel({ id: "claude-sonnet-4-5", provider: "anthropic", api })
      const withoutMaxTokens = yield* compileRequest(ai.request({ model, prompt: "Say hello.", cache: "none" }))
      const withMaxTokens = yield* compileRequest(
        ai.request({ model, prompt: "Say hello.", cache: "none", maxTokens: 8_000 }),
      )

      expect(withoutMaxTokens.body.max_tokens).toBe(32_000)
      expect(withMaxTokens.body.max_tokens).toBe(8_000)
    }),
  )

  it.effect("fails with InvalidRequest instead of a defect when a request cannot be encoded as JSON", () =>
    Effect.gen(function* () {
      const model = languageModel({
        id: "gpt-5.4",
        provider: "openai",
        api: OpenAIResponses.api.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
      })
      const circular: Record<string, unknown> = { bad: "ok\uD800" }
      circular.self = circular

      for (const value of [{ count: 1n }, circular]) {
        const error = yield* Effect.flip(
          compileRequest(
            ai.request({
              model,
              messages: [
                Message.assistant(ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })),
                Message.tool(ToolResultPart.make({ id: "call_1", name: "lookup", result: value, resultType: "json" })),
              ],
            }),
          ),
        )
        expect(error).toBeInstanceOf(AIError)
        expect(error.reason._tag).toBe("InvalidRequest")
        expect(error.message).toContain("Could not build the request body:")
      }

      const wsDriver = OpenResponsesContinuation.driver({
        id: "openai-responses",
        name: "OpenAI Responses",
        request: { type: "response.create", model: "gpt-5.4", extra: 1n },
        base: (_create, frame) => Effect.succeed({ type: "completed", frame }),
      })
      const wsError = yield* Effect.flip(wsDriver.create(undefined))
      expect(wsError).toBeInstanceOf(AIError)
      expect(wsError.reason._tag).toBe("InvalidRequest")

      const omitted = yield* OpenResponses.lowerConversation(
        ai.request({
          model,
          messages: [
            Message.assistant(ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })),
            Message.tool(ToolResultPart.make({ id: "call_1", name: "lookup", result: undefined, resultType: "json" })),
          ],
        }),
        { id: "open-responses", name: "Open Responses" },
      )
      expect(omitted.input).toContainEqual({
        type: "function_call_output",
        call_id: "call_1",
        output: "null",
      })
    }),
  )
})

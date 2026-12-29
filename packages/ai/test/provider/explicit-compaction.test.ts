import { expect } from "bun:test"
import { Effect, Schema } from "effect"
import { ai, Message, ToolDefinition } from "../../src/effect.js"
import { Api } from "../../src/api.js"
import { Auth } from "../../src/route/auth.js"
import { OpenAIResponses } from "../../src/protocols/openai-responses.js"
import { OpenAI } from "../../src/providers/openai.js"
import { Azure } from "../../src/providers/azure.js"
import { XAI } from "../../src/providers/xai.js"
import { Anthropic } from "../../src/providers/anthropic.js"
import { OpenAICompatible } from "../../src/providers/openai-compatible.js"
import { testEffect } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { languageModel } from "../lib/model.js"

const checkpoint = { type: "compaction", id: "cmp_1", encrypted_content: "opaque" }
const retained = {
  type: "message",
  role: "user",
  id: "msg_1",
  status: "completed",
  content: [{ type: "input_text", text: "retained" }],
}
const output = [retained, checkpoint]

testEffect(
  dynamicResponse(({ text, respond }) =>
    Effect.sync(() => {
      const sent = JSON.parse(text)
      if (sent.reasoning?.experimental?.persistent) {
        expect(sent.reasoning).toEqual({
          summary: "auto",
          experimental: { persistent: { deadline: "24h" } },
        })
        expect(sent.tools).toEqual([{ type: "clock" }])
        expect(sent.input.map((item: { type?: string }) => item.type)).toEqual([
          "message",
          "reasoning_deadline",
          "current_time_reminder",
          "message",
        ])
      } else {
        expect(sent.reasoning).toEqual({ effort: "high", summary: "auto" })
        expect(sent.tools).toBeUndefined()
        expect(sent.input.map((item: { type?: string }) => item.type)).toEqual(["message", "message"])
      }
      return respond(JSON.stringify({ object: "response.compaction", output }))
    }),
  ),
).effect("forwards persistent reasoning and clock to /responses/compact and drops timing items when off", () =>
  Effect.gen(function* () {
    const model = OpenAI.openai({ apiKey: "test" }).model("gpt-4.1-mini")
    const timing = [
      { type: "reasoning_deadline", id: "rd_1", deadline: "2026-12-12T23:46:17.96Z", reason: "activated" },
      { type: "current_time_reminder", id: "ctr_1", current_time: "2026-12-11T23:46:18.10Z" },
    ]
    const history = [
      Message.user("Plan the season."),
      Message.assistant([
        {
          type: "tool-call",
          id: "rd_1",
          name: "reasoning_deadline",
          input: { deadline: "2026-12-12T23:46:17.96Z", reason: "activated" },
          providerExecuted: true,
          native: { openai: { itemId: "rd_1" } },
        },
        {
          type: "tool-result",
          id: "rd_1",
          name: "reasoning_deadline",
          result: { type: "json", value: timing[0] },
          providerExecuted: true,
          native: { openai: { itemId: "rd_1" } },
        },
        {
          type: "tool-call",
          id: "ctr_1",
          name: "current_time_reminder",
          input: { current_time: "2026-12-11T23:46:18.10Z" },
          providerExecuted: true,
          native: { openai: { itemId: "ctr_1" } },
        },
        {
          type: "tool-result",
          id: "ctr_1",
          name: "current_time_reminder",
          result: { type: "json", value: timing[1] },
          providerExecuted: true,
          native: { openai: { itemId: "ctr_1" } },
        },
        { type: "text", text: "Working on it." },
      ]),
    ]

    const on = yield* ai.compact(
      ai.request({
        model,
        messages: history,
        native: {
          reasoningEffort: "high",
          reasoningSummary: "auto",
          experimental: { persistentReasoning: { deadline: "24h" } },
        },
      }),
    )
    expect(on.replacement).toHaveLength(2)

    const off = yield* ai.compact(
      ai.request({
        model,
        messages: history,
        native: { reasoningEffort: "high", reasoningSummary: "auto" },
      }),
    )
    expect(off.replacement).toHaveLength(2)
  }),
)

testEffect(
  dynamicResponse(({ request, text, respond }) =>
    Effect.sync(() => {
      expect(request.headers["x-deployment"]).toBe("fixture")
      expect(request.headers["x-override"]).toBe("request")
      expect(request.headers["x-default"]).toBe("configured")
      expect(request.headers.authorization).toBe("Bearer test")
      expect(new URL(request.url).searchParams.get("api-version")).toBe("fixture")
      expect(new URL(request.url).searchParams.get("trace")).toBe("request")
      if (new URL(request.url).pathname.endsWith("/compact")) {
        expect(JSON.parse(text)).toEqual({
          model: "overlaid",
          input: [
            { type: "message", role: "developer", content: "system instructions" },
            { type: "message", role: "user", content: [{ type: "input_text", text: "hello" }] },
          ],
          instructions: "request instructions",
          previous_response_id: "resp_previous",
        })
        return respond(JSON.stringify({ object: "response.compaction", output }))
      }
      return respond(sseEvents({ type: "response.completed", response: { id: "resp_1" } }))
    }),
  ),
).effect("generation and compaction share deployment headers, defaults, auth, query, and middleware", () =>
  Effect.gen(function* () {
    const headers: string[] = []
    const middleware: string[] = []
    const api = Api.http({
      name: "compaction-headers",
      kind: "language",
      protocol: OpenAIResponses.protocol,
      compact: OpenAIResponses.api.compact,
      transport: OpenAIResponses.httpTransport,
      path: ({ body }) => `/${body.model}/responses`,
      headers: ({ request }) => {
        expect(request.native?.store).toBe(false)
        headers.push(String(request.model.id))
        return { "x-deployment": "fixture", "x-override": "route" }
      },
    }).with({
      baseURL: "https://example.com",
      query: { "api-version": "fixture" },
      auth: Auth.bearer("test"),
      options: {
        native: { store: false },
        http: {
          headers: { "x-default": "configured", "x-override": "configured" },
          body: { instructions: "default instructions" },
        },
      },
    })
    const request = ai.request({
      model: languageModel({ id: "fixture", provider: "openai", api }),
      prompt: "hello",
      system: "system instructions",
      http: {
        headers: { "x-override": "request" },
        query: { trace: "request" },
        body: {
          model: "overlaid",
          instructions: "request instructions",
          previous_response_id: "resp_previous",
          store: false,
          stream: true,
        },
      },
    })
    const options: Parameters<typeof ai.compact>[1] = {
      http: (request, next) => {
        middleware.push(new URL(request.url).pathname)
        return next(request)
      },
    }
    yield* ai.generate(request, options)
    yield* ai.compact(request, options)
    expect(headers).toEqual(["fixture", "fixture"])
    expect(middleware).toEqual(["/fixture/responses", "/fixture/responses/compact"])
  }),
)

for (const model of [
  OpenAI.openai({ apiKey: "test" }).model("fixture"),
  Azure.azure({ apiKey: "test", resourceName: "test" }).model("fixture"),
  XAI.xai({ apiKey: "test" }).model("fixture"),
]) {
  const item = {
    type: model.provider === "xai" ? "x_search_call" : "computer_call",
    id: "hosted_1",
    status: "completed",
  }
  testEffect(
    dynamicResponse(({ request, text, respond }) =>
      Effect.sync(() => {
        expect(new URL(request.url).pathname).toEndWith("/responses/compact")
        expect(JSON.parse(text)).toEqual({
          model: "fixture",
          input: [{ type: "message", role: "developer", content: "Keep the context" }, item],
          include: ["reasoning.encrypted_content"],
        })
        return respond(JSON.stringify({ object: "response.compaction", output: [checkpoint] }))
      }),
    ),
  ).effect(`${model.provider} validates tools but ignores unrelated unsupported generation settings`, () =>
    Effect.gen(function* () {
      const request = ai.request({
        model,
        system: "Keep the context",
        messages: [
          Message.assistant({
            type: "tool-result",
            id: item.id,
            name: item.type,
            result: { type: "json", value: item },
            providerExecuted: true,
            native: { [model.api.metadataKey ?? model.provider]: { itemId: item.id } },
          }),
        ],
      })
      for (const [candidate, tag] of [
        [
          {
            ...request,
            tools: [
              ToolDefinition.make({
                name: "unsupported",
                description: "Generation only",
                inputSchema: {},
                native: { unsupported: {} },
              }),
            ],
          },
          "InvalidRequest",
        ],
        [
          { ...request, native: { contextManagement: "invalid-generation-option" } },
          model.provider === "xai" ? "Unsupported" : "InvalidRequest",
        ],
      ] as const) {
        const error = yield* ai.generate(candidate).pipe(Effect.flip)
        expect(error.reason._tag).toBe(tag)
        if (candidate.tools.length > 0) {
          const compactError = yield* ai.compact(candidate).pipe(Effect.flip)
          expect(compactError.reason._tag).toBe("InvalidRequest")
          continue
        }
        const response = yield* ai.compact(candidate)
        expect(response.replacement[0]?.content[0]?.type).toBe("compaction")
      }
    }),
  )
}

const retainedItems = [
  retained,
  {
    type: "message",
    id: "msg_assistant",
    role: "assistant",
    status: "completed",
    phase: "commentary",
    content: [
      { type: "output_text", text: "First" },
      { type: "output_text", text: "Second" },
    ],
  },
  {
    type: "reasoning",
    id: "rs_1",
    summary: [
      { type: "summary_text", text: "Thinking" },
      { type: "summary_text", text: "More thinking" },
    ],
    encrypted_content: "reasoning-state",
  },
  { type: "reasoning", id: "rs_2", summary: [], encrypted_content: "hidden-reasoning" },
  {
    type: "message",
    id: "msg_media",
    role: "user",
    content: [
      { type: "input_image", image_url: "https://example.com/image.png", detail: "high" },
      { type: "input_file", filename: "report.pdf", file_data: "data:application/pdf;base64,cGRm", detail: "high" },
      { type: "input_file", file_url: "https://example.com/report.pdf", detail: "low" },
    ],
  },
  checkpoint,
]

for (const model of [
  OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex"),
  ...[undefined, "custom"].map((metadataKey) =>
    languageModel({
      id: "fixture",
      provider: "openai",
      api: Api.http({
        name: metadataKey ?? "default-metadata",
        kind: "language",
        protocol: OpenAIResponses.protocol,
        compact: OpenAIResponses.api.compact,
        path: OpenAIResponses.api.path,
        transport: OpenAIResponses.httpTransport,
      }).with({ baseURL: "https://api.openai.com/v1", metadataKey: metadataKey }),
    }),
  ),
]) {
  testEffect(
    dynamicResponse(({ request, text, respond }) =>
      Effect.sync(() => {
        if (new URL(request.url).pathname.endsWith("/compact"))
          return respond(JSON.stringify({ object: "response.compaction", output: retainedItems }))
        expect(JSON.parse(text).input).toEqual(retainedItems)
        return respond(sseEvents({ type: "response.completed", response: { id: "resp_1" } }), {
          headers: { "content-type": "text/event-stream" },
        })
      }),
    ),
  ).effect(`${model.api.name} retains messages, reasoning, and media through typed conversation parts`, () =>
    Effect.gen(function* () {
      const request = ai.request({
        model,
        prompt: "hello",
      })
      const compacted = yield* ai.compact(request)
      expect(compacted.replacement.map((message) => message.role)).toEqual([
        "user",
        "assistant",
        "assistant",
        "assistant",
        "user",
        "assistant",
      ])
      expect(compacted.replacement[1]?.content).toEqual([
        { type: "text", text: "First" },
        { type: "text", text: "Second" },
      ])
      expect(compacted.replacement[2]?.content.map((part) => part.type)).toEqual(["reasoning", "reasoning"])
      expect(compacted.replacement[4]?.content.map((part) => part.type)).toEqual(["media", "media", "media"])
      const codec = Schema.fromJsonString(Schema.Array(Message))
      const messages = Schema.decodeSync(codec)(Schema.encodeSync(codec)(compacted.replacement))
      yield* ai.generate({ ...request, messages })
    }),
  )
}

for (const overlay of [undefined, { service_tier: "priority", prompt_cache_key: "overridden" }]) {
  testEffect(
    dynamicResponse(({ text, respond }) =>
      Effect.sync(() => {
        expect(JSON.parse(text)).toEqual({
          model: "fixture",
          input: [{ type: "message", role: "user", content: [{ type: "input_text", text: "hello" }] }],
          service_tier: overlay?.service_tier ?? "flex",
          reasoning: { effort: "low" },
          text: { verbosity: "low", format: { type: "json_object" } },
          include: ["reasoning.encrypted_content"],
          parallel_tool_calls: false,
          tools: [
            { type: "function", name: "lookup", description: "Lookup", parameters: { type: "object" }, strict: false },
          ],
          prompt_cache_key: overlay?.prompt_cache_key ?? "affinity",
          prompt_cache_retention: "24h",
          prompt_cache_options: { mode: "explicit", ttl: "30m" },
        })
        return respond(JSON.stringify({ object: "response.compaction", output: [checkpoint] }))
      }),
    ),
  ).effect(`compact preserves supported request controls${overlay ? " with HTTP overrides" : ""}`, () =>
    ai.compact(
      ai.request({
        model: OpenAI.openai({ apiKey: "test" }).model("fixture"),
        prompt: "hello",
        affinity: "affinity",
        native: {
          serviceTier: "flex",
          reasoningEffort: "low",
          textVerbosity: "low",
          include: ["reasoning.encrypted_content"],
          parallelToolCalls: false,
        },
        maxTokens: 100,
        tools: [{ name: "lookup", description: "Lookup", inputSchema: {} }],
        http: {
          body: {
            stream: true,
            store: false,
            text: { format: { type: "json_object" } },
            prompt_cache_retention: "24h",
            prompt_cache_options: { mode: "explicit", ttl: "30m" },
            ...overlay,
          },
        },
      }),
    ),
  )
}

for (const item of [
  { type: "unknown_provider_item", data: "do not hide in a compaction part" },
  {
    type: "message",
    role: "user",
    content: [{ type: "input_image", image_url: "https://example.com/image.png", detail: 42 }],
  },
  { type: "message", role: "user", content: [] },
  {
    type: "message",
    role: "assistant",
    content: [{ type: "input_image", image_url: "https://example.com/image.png" }],
  },
  { type: "message", role: "user", content: [{ type: "input_file", filename: "missing.pdf" }] },
  {
    type: "message",
    role: "user",
    content: [{ type: "input_file", filename: "bad.pdf", file_url: "https://example.com/report.pdf", detail: 42 }],
  },
  {
    type: "message",
    role: "user",
    content: [
      {
        type: "input_file",
        filename: "both.pdf",
        file_url: "https://example.com/report.pdf",
        file_data: "data:application/pdf;base64,cGRm",
      },
    ],
  },
]) {
  testEffect(fixedResponse(JSON.stringify({ object: "response.compaction", output: [item, checkpoint] }))).effect(
    `rejects unsupported compact output: ${JSON.stringify(item)}`,
    () =>
      Effect.gen(function* () {
        const error = yield* ai
          .compact(ai.request({ model: OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex"), prompt: "hello" }))
          .pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidOutput")
        expect(error.reason.body).toContain(JSON.stringify(item))
        expect(error.reason.http?.status).toBe(200)
      }),
  )
}

for (const model of [
  OpenAI.openai({ apiKey: "test" }).model("fixture"),
  Azure.azure({ apiKey: "test", resourceName: "test" }).model("fixture"),
  XAI.xai({ apiKey: "test" }).model("fixture"),
]) {
  const images = [undefined, "low", "high", "auto"].map((detail) => ({
    type: "input_image",
    image_url: "https://example.com/image.png",
    ...(detail === undefined ? {} : { detail }),
  }))
  testEffect(
    dynamicResponse(({ request, text, respond }) =>
      Effect.sync(() => {
        if (new URL(request.url).pathname.endsWith("/compact"))
          return respond(
            JSON.stringify({
              object: "response.compaction",
              output: [{ type: "message", role: "user", content: images }, checkpoint],
            }),
          )
        expect(JSON.parse(text).input[0].content).toEqual(images.map((image) => ({ detail: "auto", ...image })))
        return respond(sseEvents({ type: "response.completed", response: { id: "resp_1" } }))
      }),
    ),
  ).effect(`${model.provider} preserves retained image detail through serialization and replay`, () =>
    Effect.gen(function* () {
      const request = ai.request({ model, prompt: "hello" })
      const compacted = yield* ai.compact(request)
      const codec = Schema.fromJsonString(Schema.Array(Message))
      const messages = Schema.decodeSync(codec)(Schema.encodeSync(codec)(compacted.replacement))
      yield* ai.generate({ ...request, messages })
    }),
  )
}

testEffect(fixedResponse("must not execute")).effect("xAI rejects automatic compaction options", () =>
  Effect.gen(function* () {
    const request = {
      ...ai.request({ model: XAI.xai({ apiKey: "test" }).model("grok-4.6"), prompt: "hello" }),
      native: { contextManagement: [{ type: "compaction" }] },
    }
    const error = yield* ai.generate(request).pipe(Effect.flip)
    expect(error.reason._tag).toBe("Unsupported")
    expect(error.message).toContain("ai.compact")
    if (error.reason._tag === "Unsupported") expect(error.reason.operation).toBe("in-band-compaction")
  }),
)

for (const model of [
  OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex"),
  Azure.azure({ apiKey: "test", resourceName: "test" }).model("deployment"),
  XAI.xai({ apiKey: "test" }).model("grok-4.6"),
]) {
  testEffect(
    dynamicResponse(({ request, text, respond }) =>
      Effect.sync(() => {
        const body = JSON.parse(text)
        expect(request.method).toBe("POST")
        expect(request.headers[model.provider === "azure" ? "api-key" : "authorization"]).toBe(
          model.provider === "azure" ? "test" : "Bearer test",
        )
        if (new URL(request.url).pathname.endsWith("/responses/compact")) {
          expect(body).toEqual({
            model: model.id,
            input: [
              { type: "message", role: "developer", content: "system" },
              { type: "message", role: "user", content: [{ type: "input_text", text: "original" }] },
            ],
            include: ["reasoning.encrypted_content"],
            ...(model.id === "gpt-5.3-codex" ? { reasoning: { effort: "medium", summary: "auto" } } : {}),
          })
          return respond(
            JSON.stringify({
              object: "response.compaction",
              // `/compact` echoes the leading developer message; the replay leads with its own instead.
              output: [
                { type: "message", role: "developer", content: [{ type: "input_text", text: "system" }] },
                ...output,
              ],
              usage: { input_tokens: 1000, output_tokens: 10, total_tokens: 1010 },
            }),
            { headers: { "content-type": "application/json" } },
          )
        }
        expect(new URL(request.url).pathname.endsWith("/responses")).toBe(true)
        expect(body.input).toEqual([
          { type: "message", role: "developer", content: "system" },
          ...output,
          { type: "message", role: "user", content: [{ type: "input_text", text: "continue" }] },
        ])
        return respond(sseEvents({ type: "response.completed", response: { id: "resp_1", output: [] } }), {
          headers: { "content-type": "text/event-stream" },
        })
      }),
    ),
  ).effect(`${model.provider} explicitly compacts and replays the entire canonical window`, () =>
    Effect.gen(function* () {
      const request = ai.request({ model, prompt: "original", system: "system", http: { body: { store: false } } })
      const compacted = yield* ai.compact(request)
      expect(compacted.usage?.totalTokens).toBe(1010)
      expect(compacted.replacement.map((message) => message.role)).toEqual(["user", "assistant"])
      expect(compacted.replacement[0]?.content).toEqual([{ type: "text", text: "retained" }])
      expect(compacted.replacement[1]?.content).toEqual([
        { type: "compaction", provider: model.provider, id: "cmp_1", encrypted: "opaque" },
      ])
      const codec = Schema.fromJsonString(Schema.Array(Message))
      const messages = Schema.decodeSync(codec)(Schema.encodeSync(codec)(compacted.replacement))
      yield* ai.generate({ ...request, messages: [...messages, Message.user("continue")] })
    }),
  )
}

for (const model of [
  Anthropic.anthropic({ apiKey: "test" }).model("claude-opus-4-6"),
  OpenAICompatible.openaiCompatible({
    apiKey: "test",
    baseURL: "https://compatible.example/v1",
  }).model("model", { api: "responses" }),
]) {
  testEffect(fixedResponse("must not execute")).effect(
    `${model.api.name} does not inherit an unsupported compact endpoint`,
    () =>
      Effect.gen(function* () {
        // @ts-expect-error Untyped callers must still receive the runtime capability error.
        const error = yield* ai.compact(ai.request({ model, prompt: "hello" })).pipe(Effect.flip)
        expect(error.reason._tag).toBe("Unsupported")
        expect(error.message).toContain("does not support explicit compaction")
        if (error.reason._tag === "Unsupported") expect(error.reason.operation).toBe("compact")
      }),
  )
}

testEffect(
  dynamicResponse(({ text, respond }) =>
    Effect.sync(() => {
      expect(JSON.parse(text)).toMatchObject({
        model: "gpt-5",
        prompt_cache_options: { ttl: "1h" },
        my_custom_overlay: true,
      })
      return respond(JSON.stringify({ object: "response.compaction", output: [checkpoint] }))
    }),
  ),
).effect("compact forwards cache.ttl and preserves custom http.body overlays", () =>
  ai.compact(
    ai.request({
      model: OpenAI.openai({ apiKey: "test" }).model("gpt-5"),
      prompt: "hello",
      cache: { ttl: "1h" },
      http: { body: { my_custom_overlay: true } },
    }),
  ),
)

testEffect(
  dynamicResponse(({ text, respond }) =>
    Effect.sync(() => {
      expect(JSON.parse(text)).toMatchObject({
        model: "gpt-5",
        prompt_cache_retention: "24h",
      })
      return respond(JSON.stringify({ object: "response.compaction", output: [checkpoint] }))
    }),
  ),
).effect("compact maps 24h cache.ttl to prompt_cache_retention", () =>
  ai.compact(
    ai.request({
      model: OpenAI.openai({ apiKey: "test" }).model("gpt-5"),
      prompt: "hello",
      cache: { ttl: "24h" },
    }),
  ),
)

testEffect(
  fixedResponse(JSON.stringify({ object: "response.compaction", output: [retained], debug: "original payload" })),
).effect("invalid explicit compaction preserves the original response and HTTP context", () =>
  Effect.gen(function* () {
    const error = yield* ai
      .compact(ai.request({ model: OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex"), prompt: "hello" }))
      .pipe(Effect.flip)
    expect(error.reason._tag).toBe("InvalidOutput")
    expect(error.reason.body).toContain("original payload")
    expect(error.reason.http?.status).toBe(200)
  }),
)

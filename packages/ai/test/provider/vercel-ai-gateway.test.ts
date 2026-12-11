import { expect } from "bun:test"
import { ConfigProvider, Effect } from "effect"
import { ai, CacheHint, StreamEvent, Message } from "../../src/effect.js"
import { Gemini } from "../../src/protocols/gemini.js"
import { OpenAIResponses } from "../../src/protocols/openai-responses.js"
import { gatewayProtocol } from "../../src/protocols/utils/gateway-protocol.js"
import { VercelAIGateway } from "../../src/providers/vercel-ai-gateway.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"

it.effect("Gateway defaults preserve full model IDs and select the requested families", () =>
  Effect.gen(function* () {
    for (const [id, api] of [
      ["openai/gpt-6.1", "responses"],
      ["meta/muse-spark-1.3", "chat-completions"],
      ["spacexai/grok-4.7", "responses"],
      ["meta/llama-4", "messages"],
      ["openai/gpt-oss-120b", "responses"],
      ["anthropic/claude-sonnet-5.5", "messages"],
      ["google/gemini-3.8-flash", "messages"],
      ["moonshotai/kimi-k3", "messages"],
      ["deepseek/deepseek-v4.1-flash", "messages"],
    ]) {
      const model = VercelAIGateway.model(id, { apiKey: "fixture" })
      expect(model.id).toBe(id)
      expect(model.provider).toBe("vercel-ai-gateway")
      expect(model.api.name).toBe(api)
      const compiled = yield* compileRequest(ai.request({ model, prompt: "Hello" }))
      expect(compiled.body.model).toBe(id)
      expect(compiled.body.providerOptions).toBeUndefined()
    }
  }),
)

it.effect("Gateway Messages applies inline cache markers only for Anthropic and Qwen models", () =>
  Effect.gen(function* () {
    const gateway = VercelAIGateway.vercelAIGateway({ apiKey: "fixture" })
    const input = {
      system: "System prompt",
      tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }],
      prompt: "Hello",
    }
    const claude = yield* compileRequest(
      ai.request({ ...input, model: gateway.model("anthropic/claude-sonnet-5.5", { api: "messages" }) }),
    )
    expect(claude.body).toMatchObject({
      tools: [{ name: "lookup", cache_control: { type: "ephemeral" } }],
      system: [{ type: "text", text: "System prompt", cache_control: { type: "ephemeral" } }],
      messages: [{ role: "user", content: [{ type: "text", text: "Hello", cache_control: { type: "ephemeral" } }] }],
    })
    const qwen = yield* compileRequest(
      ai.request({ ...input, model: gateway.model("alibaba/qwen3.8-max", { api: "messages" }) }),
    )
    expect(qwen.body).toMatchObject({
      tools: [{ name: "lookup", cache_control: undefined }],
      system: [{ type: "text", text: "System prompt", cache_control: { type: "ephemeral" } }],
      messages: [{ role: "user", content: [{ type: "text", text: "Hello", cache_control: { type: "ephemeral" } }] }],
    })
    const gemini = yield* compileRequest(
      ai.request({ ...input, model: gateway.model("google/gemini-3.8-flash", { api: "messages" }) }),
    )
    expect(JSON.stringify(gemini.body)).not.toContain("cache_control")
  }),
)

it.effect("Gateway keeps distinct system blocks, cache hints, and upstream-scoped controls", () =>
  Effect.gen(function* () {
    const compiled = yield* compileRequest(
      ai.request({
        model: VercelAIGateway.vercelAIGateway({ apiKey: "fixture" }).model("anthropic/claude-sonnet-5.5", {
          api: "messages",
        }),
        system: [
          { type: "text", text: "Stable", cache: new CacheHint({ type: "ephemeral" }) },
          { type: "text", text: "Project" },
        ],
        prompt: "Hello",
        cache: "none",
        native: {
          gateway: { only: ["anthropic", "bedrock"], order: ["bedrock"], zeroDataRetention: true },
          upstream: {
            anthropic: { thinking: { type: "adaptive" } },
            bedrock: { reasoningConfig: { type: "adaptive" } },
          },
        },
      }),
    )
    expect(compiled.body.system).toEqual([
      { type: "text", text: "Stable", cache_control: { type: "ephemeral" } },
      { type: "text", text: "Project" },
    ])
    expect(compiled.body.providerOptions).toEqual({
      gateway: { only: ["anthropic", "bedrock"], order: ["bedrock"], zeroDataRetention: true },
      anthropic: { thinking: { type: "adaptive" } },
      bedrock: { reasoningConfig: { type: "adaptive" } },
    })
  }),
)

it.effect("Gateway effort settings lower to the selected API", () =>
  Effect.gen(function* () {
    const gateway = VercelAIGateway.vercelAIGateway({ apiKey: "fixture", reasoningEffort: "high" })
    const messages = yield* compileRequest(
      ai.request({ model: gateway.model("anthropic/claude-sonnet-5.5", { api: "messages" }), prompt: "Hello" }),
    )
    expect(messages.body).toMatchObject({ thinking: { type: "adaptive" }, output_config: { effort: "high" } })
    const responses = yield* compileRequest(
      ai.request({ model: gateway.model("openai/gpt-6-luna", { api: "responses" }), prompt: "Hello" }),
    )
    expect(responses.body).toMatchObject({
      reasoning: { effort: "high" },
      store: false,
      include: ["reasoning.encrypted_content"],
    })
    const chat = yield* compileRequest(
      ai.request({ model: gateway.model("google/gemini-3.8-flash", { api: "chat-completions" }), prompt: "Hello" }),
    )
    expect(chat.body).toMatchObject({ reasoning_effort: "high" })
  }),
)

it.effect("Gateway Responses keeps cache-key and cache controls out of upstream namespaces", () =>
  Effect.gen(function* () {
    const compiled = yield* compileRequest(
      ai.request({
        model: VercelAIGateway.vercelAIGateway({ apiKey: "fixture" }).model("openai/gpt-6-luna", { api: "responses" }),
        prompt: "Hello",
        affinity: "opaque-session",
        native: { cacheTTL: "1h", cacheAnchorItems: 1 },
      }),
    )
    expect(compiled.body).toMatchObject({ prompt_cache_key: "opaque-session", cache_ttl: "1h", cache_anchor_items: 1 })
    expect(compiled.body.providerOptions).toBeUndefined()
  }),
)

it.effect("Gateway Messages preserves signatures and billing metadata through tool continuation", () =>
  Effect.gen(function* () {
    const model = VercelAIGateway.vercelAIGateway({ apiKey: "fixture" }).model("anthropic/claude-sonnet-5.5", {
      api: "messages",
    })
    const response = yield* generateResponse(ai.request({ model, prompt: "Hello" })).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.sync(() => {
            expect(input.request.url).toBe("https://ai-gateway.vercel.sh/v1/messages")
            expect(input.request.headers.authorization).toBe("Bearer fixture")
            return input.respond(
              sseEvents(
                {
                  type: "message_start",
                  message: { usage: { input_tokens: 10, cache_read_input_tokens: 20 } },
                },
                {
                  type: "content_block_start",
                  index: 0,
                  content_block: { type: "thinking", thinking: "Plan", signature: "signed-state" },
                },
                { type: "content_block_stop", index: 0 },
                {
                  type: "content_block_start",
                  index: 1,
                  content_block: { type: "tool_use", id: "tool_1", name: "lookup", input: {} },
                },
                { type: "content_block_stop", index: 1 },
                {
                  type: "message_delta",
                  delta: { stop_reason: "tool_use" },
                  usage: { output_tokens: 5 },
                  provider_metadata: { gateway: { cost: "0.001", routing: { finalProvider: "bedrock" } } },
                },
                { type: "message_stop" },
              ),
              { headers: { "content-type": "text/event-stream" } },
            )
          }),
        ),
      ),
    )
    expect(response.events.find((event) => event.type === "finish")?.native?.gateway).toMatchObject({
      cost: "0.001",
      routing: { finalProvider: "bedrock" },
    })
    expect(response.usage?.cacheReadInputTokens).toBe(20)
    const compiled = yield* compileRequest(
      ai.request({
        model,
        messages: [
          Message.user("Hello"),
          response.message,
          Message.tool({ id: "tool_1", name: "lookup", result: { found: true } }),
        ],
      }),
    )
    expect(compiled.body.messages).toContainEqual({
      role: "assistant",
      content: [
        { type: "thinking", thinking: "Plan", signature: "signed-state" },
        { type: "tool_use", id: "tool_1", name: "lookup", input: {} },
      ],
    })
  }),
)

it.effect("Gateway Responses replays encrypted reasoning alongside tool calls", () =>
  Effect.gen(function* () {
    const model = VercelAIGateway.vercelAIGateway({ apiKey: "fixture" }).model("openai/gpt-6-luna", {
      api: "responses",
    })
    const response = yield* generateResponse(ai.request({ model, prompt: "Hello" })).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.sync(() =>
            input.respond(
              sseEvents(
                {
                  type: "response.output_item.done",
                  output_index: 0,
                  item: { type: "reasoning", id: "rs_1", encrypted_content: "opaque-state", summary: [] },
                },
                {
                  type: "response.output_item.done",
                  output_index: 1,
                  item: { type: "function_call", id: "fc_1", call_id: "call_1", name: "lookup", arguments: "{}" },
                },
                {
                  type: "response.completed",
                  response: {
                    id: "resp_1",
                    output: [],
                    usage: { input_tokens: 10, output_tokens: 5 },
                    provider_metadata: { gateway: { cost: "0.001" } },
                  },
                },
              ),
              { headers: { "content-type": "text/event-stream" } },
            ),
          ),
        ),
      ),
    )
    const compiled = yield* compileRequest(ai.request({ model, messages: [Message.user("Hello"), response.message] }))
    expect(compiled.body.input).toContainEqual({
      type: "reasoning",
      id: "rs_1",
      encrypted_content: "opaque-state",
      summary: [],
    })
    expect(compiled.body.input).toContainEqual({
      type: "function_call",
      id: "fc_1",
      call_id: "call_1",
      name: "lookup",
      arguments: "{}",
      status: "completed",
    })
  }),
)

it.effect("Gateway 401 and 403 failures are terminal and retain HTTP context", () =>
  Effect.gen(function* () {
    for (const status of [401, 403]) {
      const error = yield* ai
        .generate(
          ai.request({
            model: VercelAIGateway.vercelAIGateway({ apiKey: "fixture" }).model("openai/gpt-6-luna", {
              api: "chat-completions",
            }),
            prompt: "Hello",
          }),
        )
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.succeed(
                input.respond(
                  JSON.stringify({ error: { type: "authentication_error", message: "Invalid credentials" } }),
                  { status, headers: { "content-type": "application/json" } },
                ),
              ),
            ),
          ),
          Effect.flip,
        )
      expect(error.reason.http?.status).toBe(status)
      expect(error.isRetryable).toBe(false)
    }
  }),
)

it.effect("Gateway authentication supports OIDC fallback and affinity without reading session state", () =>
  Effect.gen(function* () {
    for (const api of ["messages", "responses", "chat-completions"] as const) {
      yield* ai
        .generate(
          ai.request({
            model: VercelAIGateway.vercelAIGateway().model("openai/gpt-6-luna", { api }),
            prompt: "Hello",
            affinity: "opaque-session",
          }),
        )
        .pipe(
          Effect.result,
          Effect.provide(
            dynamicResponse((input) =>
              Effect.sync(() => {
                expect(input.request.headers.authorization).toBe("Bearer oidc-fixture")
                expect(input.request.headers["x-session-affinity"]).toBe("opaque-session")
                return input.respond("{}", { status: 400, headers: { "content-type": "application/json" } })
              }),
            ),
          ),
        )
    }
  }).pipe(
    Effect.provideService(
      ConfigProvider.ConfigProvider,
      ConfigProvider.fromUnknown({ VERCEL_OIDC_TOKEN: "oidc-fixture" }),
    ),
  ),
)

it.effect("gatewayProtocol forwards every inner protocol capability flag", () =>
  Effect.sync(() => {
    const responses = gatewayProtocol(OpenAIResponses.protocol, {
      id: "test-gateway-responses",
      prepare: (request) => Effect.succeed({ request, body: {} }),
      nativeKeys: ["gateway"],
    })
    expect(responses.asyncTools).toBe(true)
    expect(responses.namespaces).toBe(true)
    expect(responses.toolUpdates).toBe(OpenAIResponses.protocol.toolUpdates)
    expect(responses.supportsEffortUpdates).toBe(OpenAIResponses.protocol.supportsEffortUpdates)
    expect(responses.nativeKeys).toContain("gateway")

    const gemini = gatewayProtocol(Gemini.protocol, {
      id: "test-gateway-gemini",
      prepare: (request) => Effect.succeed({ request, body: {} }),
      nativeKeys: ["gateway"],
    })
    expect(gemini.sanitizer).toBe("gemini")
    expect(gemini.nativeField).toBe("generationConfig")
  }),
)

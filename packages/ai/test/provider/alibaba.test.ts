import { resolve } from "../../src/route/credential.js"
import { internal } from "../../src/api-internal.js"
import { expect, test } from "bun:test"
import { ConfigProvider, Effect } from "effect"
import { Headers } from "effect/http"
import { ai, Media, Message, ReasoningPart, ToolDefinition } from "../../src/effect.js"
import { Auth } from "../../src/route/auth.js"
import { Alibaba } from "../../src/providers/alibaba.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"
import { session, unused } from "../lib/websocket.js"
import { languageModel } from "../lib/model.js"

const tool = ToolDefinition.make({
  name: "lookup",
  description: "Look up a value",
  inputSchema: { type: "object", properties: { key: { type: "string" } } },
})
const apis = ["chat-completions", "messages", "responses"] as const
const bases = {
  "chat-completions": "/compatible-mode/v1",
  messages: "/apps/anthropic/v1",
  responses: "/compatible-mode/v1",
}

it.effect("Alibaba Chat takes input_audio data URLs", () =>
  Effect.gen(function* () {
    const model = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture" }).model("qwen-omni-turbo")
    const audio = Media.base64("UklGRg==", "audio/wav")
    const prepared = yield* compileRequest(
      ai.request({ model, messages: [Message.user({ type: "media", media: audio })] }),
    )
    expect(prepared.body.messages[0].content).toEqual([
      { type: "input_audio", input_audio: { data: "data:audio/wav;base64,UklGRg==", format: "wav" } },
    ])
  }),
)

it.effect("Alibaba owns regional shared and workspace-specific endpoints", () =>
  Effect.gen(function* () {
    for (const region of [
      "ap-southeast-1",
      "cn-beijing",
      "cn-hongkong",
      "us-east-1",
      "eu-central-1",
      "ap-northeast-1",
    ]) {
      const provider = Alibaba.alibaba({ region, workspaceID: "llm-fixture", apiKey: "fixture" })
      expect(provider.model("qwen-plus-us").api.name).toBe("chat-completions")
      for (const api of apis) {
        const model = provider.model("qwen-plus-us", { api })
        const request = ai.request({ model, prompt: "Hello" })
        const compiled = yield* compileRequest(request)
        expect(model.api.baseURL).toBe(`https://llm-fixture.${region}.maas.aliyuncs.com${bases[api]}`)
        expect(model.provider).toBe("alibaba")
        expect(model.api.name).toBe(api)
        expect(compiled.body.model).toBe("qwen-plus-us")
        for (const field of [
          "thinking",
          "enable_thinking",
          "thinking_budget",
          "preserve_thinking",
          "reasoning_effort",
          "reasoning",
          "output_config",
          "store",
          "tool_stream",
        ])
          expect(compiled.body[field]).toBeUndefined()
      }
    }
    for (const [region, host] of [
      ["ap-southeast-1", "dashscope-intl.aliyuncs.com"],
      ["cn-beijing", "dashscope.aliyuncs.com"],
      ["cn-hongkong", "cn-hongkong.dashscope.aliyuncs.com"],
      ["us-east-1", "dashscope-us.aliyuncs.com"],
    ]) {
      const provider = Alibaba.alibaba({ region, apiKey: "fixture" })
      for (const api of apis) {
        const request = ai.request({ model: provider.model("qwen3.8-max", { api }), prompt: "Hello" })
        yield* compileRequest(request)
        expect(request.model.api.baseURL).toBe(`https://${host}${bases[api]}`)
      }
    }
  }),
)

it.effect("Alibaba requires explicit placement and supports complete base URL overrides", () =>
  Effect.gen(function* () {
    for (const region of ["eu-central-1", "ap-northeast-1", "future-region"])
      expect(() => Alibaba.alibaba({ region }).model("qwen3.8-max")).toThrow(
        `Alibaba region ${region} requires workspaceID or baseURL`,
      )
    for (const config of [
      { baseURL: "https://gateway.example/prefix" },
      { region: "future-region", workspaceID: "ignored", baseURL: "https://gateway.example/prefix" },
    ]) {
      const provider = Alibaba.alibaba(config)
      for (const api of apis) expect(provider.model("unchanged-id", { api }).api.baseURL).toBe(config.baseURL)
    }
    expect(
      Alibaba.alibaba({ region: "future-region", workspaceID: "llm-fixture" }).model("new-model", {
        api: "chat-completions",
      }).api.baseURL,
    ).toBe("https://llm-fixture.future-region.maas.aliyuncs.com/compatible-mode/v1")
  }),
)

it.effect("Alibaba resolves explicit auth, API keys, and regional environment credentials", () =>
  Effect.gen(function* () {
    for (const item of [
      {
        config: {},
        env: { DASHSCOPE_API_KEY: "primary", ALIBABA_API_KEY: "fallback" },
        headers: { authorization: "Bearer primary" },
      },
      { config: {}, env: { ALIBABA_API_KEY: "fallback" }, headers: { authorization: "Bearer fallback" } },
      {
        config: { apiKey: "explicit" },
        env: { DASHSCOPE_API_KEY: "primary" },
        headers: { authorization: "Bearer explicit" },
      },
      {
        config: {},
        auth: Auth.header("x-custom-key", "custom"),
        env: { DASHSCOPE_API_KEY: "primary" },
        headers: { "x-custom-key": "custom" },
      },
    ] as const) {
      const provider = Alibaba.alibaba({ region: "ap-southeast-1", ...item.config })
      for (const api of apis) {
        const base = provider.model("qwen3.8-max", { api })
        const model =
          "auth" in item ? languageModel({ ...base, auth: undefined, api: base.api.with({ auth: item.auth }) }) : base
        const request = ai.request({ model, prompt: "Hello" })
        const headers = yield* resolve(internal(request.model.api).auth, request.model.auth)
          .apply({ request, method: "POST", url: "https://fixture", body: "{}", headers: Headers.empty })
          .pipe(Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: item.env }))))
        expect(headers).toEqual(expect.objectContaining(item.headers))
      }
    }
  }),
)

it.effect("Alibaba keeps native reasoning controls and future efforts on their selected API", () =>
  Effect.gen(function* () {
    const provider = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture" })
    for (const effort of ["none", "minimal", "low", "medium", "high", "xhigh", "max", "future-effort"]) {
      const chat = yield* compileRequest(
        ai.request({
          model: provider.model("qwen3.8-max", { api: "chat-completions" }),
          prompt: "Hello",
          native: { reasoningEffort: effort },
        }),
      )
      const messages = yield* compileRequest(
        ai.request({
          model: provider.model("qwen3.8-max", { api: "messages" }),
          prompt: "Hello",
          native: { effort },
        }),
      )
      const responses = yield* compileRequest(
        ai.request({
          model: provider.model("qwen3.8-max", { api: "responses" }),
          prompt: "Hello",
          native: { reasoningEffort: effort },
        }),
      )
      expect(chat.body.reasoning_effort).toBe(effort)
      expect(messages.body.output_config).toEqual({ effort })
      expect(responses.body.reasoning).toEqual({ effort })
      for (const result of [chat, messages, responses]) {
        expect(result.body.thinking).toBeUndefined()
        expect(result.body.enable_thinking).toBeUndefined()
      }
    }
    for (const enableThinking of [true, false]) {
      const chat = yield* compileRequest(
        ai.request({
          model: provider.model("qwen3.7-plus", { api: "chat-completions" }),
          prompt: "Hello",
          tools: [tool],
          maxTokens: 1234,
          topK: 20,
          native: {
            enableThinking,
            thinkingBudget: 512,
            preserveThinking: false,
            clearThinking: false,
            toolStream: false,
            parallelToolCalls: false,
            repetitionPenalty: 1.1,
            responseFormat: { type: "json_object" },
            enableSearch: true,
            searchOptions: { forced_search: true, search_strategy: "future-strategy", enable_search_extension: false },
          },
        }),
      )
      expect(chat.body).toMatchObject({
        enable_thinking: enableThinking,
        thinking_budget: 512,
        preserve_thinking: false,
        clear_thinking: false,
        tool_stream: false,
        parallel_tool_calls: false,
        repetition_penalty: 1.1,
        max_completion_tokens: 1234,
        top_k: 20,
        response_format: { type: "json_object" },
        enable_search: true,
        search_options: { forced_search: true, search_strategy: "future-strategy", enable_search_extension: false },
      })
      expect(chat.body.max_tokens).toBeUndefined()
      expect(chat.body.tools).toEqual([
        expect.objectContaining({ function: expect.not.objectContaining({ strict: expect.anything() }) }),
      ])
      const responses = yield* compileRequest(
        ai.request({
          model: provider.model("qwen3.7-plus", { api: "responses" }),
          prompt: "Hello",
          native: { enableThinking, store: false, previousResponseId: "resp_previous" },
        }),
      )
      expect(responses.body).toMatchObject({
        enable_thinking: enableThinking,
        store: false,
        previous_response_id: "resp_previous",
      })
    }
    for (const thinking of [
      { type: "enabled" },
      { type: "disabled" },
      { type: "enabled", budgetTokens: 512 },
      { type: "future", budget_tokens: 4096 },
    ]) {
      const messages = yield* compileRequest(
        ai.request({
          model: provider.model("qwen3.7-plus", { api: "messages" }),
          prompt: "Hello",
          native: { thinking },
        }),
      )
      expect(messages.body.thinking).toEqual({
        type: thinking.type,
        budget_tokens: thinking.budgetTokens ?? thinking.budget_tokens,
      })
    }
  }),
)

it.effect("Alibaba fits explicit thinking budgets to half the output limit", () =>
  Effect.gen(function* () {
    const provider = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture" })
    const chat = (maxTokens?: number) =>
      compileRequest(
        ai.request({
          model: provider.model("qwen3.7-plus", { api: "chat-completions" }),
          prompt: "hi",
          ...(maxTokens === undefined ? {} : { maxTokens }),
          native: { enableThinking: true, thinkingBudget: 131_071 },
        }),
      ).pipe(Effect.map((prepared) => prepared.body.thinking_budget))
    const messages = yield* compileRequest(
      ai.request({
        model: provider.model("qwen3.7-plus", { api: "messages" }),
        prompt: "hi",
        maxTokens: 32_000,
        native: { thinking: { type: "enabled", budgetTokens: 131_071 } },
      }),
    )

    expect(yield* chat(32_000)).toBe(16_000)
    expect(yield* chat()).toBe(131_071)
    expect(messages.body.thinking).toEqual({ type: "enabled", budget_tokens: 16_000 })
  }),
)

it.effect("Alibaba validates malformed options before execution", () =>
  Effect.gen(function* () {
    for (const [api, native] of [
      ["chat-completions", { preserveThinking: "false" }],
      ["messages", { thinking: { type: "enabled", budgetTokens: "512" } }],
      ["responses", { enableThinking: "false" }],
    ] as const) {
      const model = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture", ...native }).model("qwen3.8-max", {
        api,
      })
      const error = yield* compileRequest(ai.request({ model, prompt: "Hello" })).pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
    }
  }),
)

it.effect("Alibaba preserves unsigned and signed Messages thinking without a budget requirement", () =>
  Effect.gen(function* () {
    const result = yield* compileRequest(
      ai.request({
        model: Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture" }).model("qwen3.8-max", {
          api: "messages",
        }),
        native: { thinking: { type: "enabled" }, effort: "low" },
        messages: [
          Message.user("Hello"),
          Message.assistant([
            ReasoningPart.make("unsigned"),
            ReasoningPart.make("signed", {
              native: { alibaba: { signature: "opaque" } },
            }),
          ]),
        ],
      }),
    )
    expect(result.body.thinking).toEqual({ type: "enabled" })
    expect(result.body.messages).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          role: "assistant",
          content: [
            { type: "thinking", thinking: "unsigned", signature: "" },
            { type: "thinking", thinking: "signed", signature: "opaque" },
          ],
        }),
      ]),
    )
  }),
)

it.effect("Alibaba serializes Messages configuration, per-request controls, and final HTTP overlays", () =>
  ai
    .generate(
      ai.request({
        model: Alibaba.alibaba({
          baseURL: "https://gateway.example/v1",
          apiKey: "fixture",
          thinking: { type: "enabled", budgetTokens: 512 },
          effort: "high",
        }).model("qwen3.8-max", { api: "messages" }),
        prompt: "Hello",
        native: { effort: "low" },
        http: { body: { output_config: { effort: "medium" }, extension: true } },
      }),
    )
    .pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.sync(() => {
            expect(input.request.url).toBe("https://gateway.example/v1/messages")
            expect(input.request.headers.authorization).toBe("Bearer fixture")
            expect(input.request.headers["anthropic-version"]).toBe("2023-06-01")
            expect(JSON.parse(input.text)).toMatchObject({
              thinking: { type: "enabled", budget_tokens: 512 },
              output_config: { effort: "medium" },
              extension: true,
            })
            return input.respond(
              sseEvents(
                {
                  type: "message_start",
                  message: { id: "msg_fixture", content: [], usage: { input_tokens: 1, output_tokens: 0 } },
                },
                { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
                { type: "message_stop" },
              ),
              { headers: { "content-type": "text/event-stream" } },
            )
          }),
        ),
      ),
    ),
)

it.effect("Alibaba Responses lowers hosted tools and named selection using HTTP even with a WebSocket executor", () =>
  Effect.gen(function* () {
    const request = ai.request({
      model: Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture" }).model("qwen3.8-max", {
        api: "responses",
      }),
      tools: [Alibaba.webSearch(), Alibaba.webExtractor(), Alibaba.codeInterpreter(), tool],
      prompt: "Hello",
    })
    const compiled = yield* compileRequest(request)
    expect(compiled.body.tools).toMatchObject([
      { type: "web_search" },
      { type: "web_extractor" },
      { type: "code_interpreter" },
      { type: "function", name: "lookup" },
    ])
    const named = yield* compileRequest({ ...request, tools: [tool], toolChoice: { type: "tool", name: "lookup" } })
    expect(named.body.tool_choice).toEqual({
      type: "allowed_tools",
      mode: "required",
      tools: [{ type: "function", name: "lookup" }],
    })
    const response = yield* generateResponse(request, { webSocket: session }).pipe(
      Effect.provideContext(unused("Unexpected WebSocket")),
    )
    expect(response.toolCalls).toMatchObject([
      {
        name: "web_extractor",
        providerExecuted: true,
        input: { urls: ["https://example.com"], goal: "Read the page" },
      },
    ])
    const replay = yield* compileRequest({
      ...request,
      messages: [...request.messages, response.message, Message.user("Continue")],
    })
    expect(replay.body.input).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          type: "web_extractor_call",
          id: "extract_1",
          urls: ["https://example.com"],
          goal: "Read the page",
          result: { text: "fixture" },
        }),
      ]),
    )
  }).pipe(
    Effect.provide(
      dynamicResponse((input) =>
        Effect.sync(() => {
          expect(input.request.url).toBe("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/responses")
          return input.respond(
            sseEvents(
              {
                type: "response.output_item.done",
                output_index: 0,
                item: {
                  type: "web_extractor_call",
                  id: "extract_1",
                  status: "completed",
                  urls: ["https://example.com"],
                  goal: "Read the page",
                  result: { text: "fixture" },
                },
              },
              { type: "response.completed", response: {} },
            ),
            { headers: { "content-type": "text/event-stream" } },
          )
        }),
      ),
    ),
  ),
)

it.effect("Alibaba Chat stops at [DONE] and Alibaba Messages ignores unknown SSE event names", () =>
  Effect.gen(function* () {
    const provider = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture" })
    const chat = provider.model("qwen3.5-plus", { api: "chat-completions" })
    const chatBody = [
      `data: ${JSON.stringify({ choices: [{ delta: { content: "Hi" }, finish_reason: null }] })}`,
      `data: ${JSON.stringify({ choices: [{ delta: {}, finish_reason: "stop" }] })}`,
      "data: [DONE]",
      "data: not-valid-json",
      "",
    ].join("\n\n")
    const chatResponse = yield* generateResponse(ai.request({ model: chat, prompt: "Hello" })).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.succeed(input.respond(chatBody, { headers: { "content-type": "text/event-stream" } })),
        ),
      ),
    )
    expect(Message.text(chatResponse.message)).toBe("Hi")

    const messages = provider.model("qwen3.5-plus", { api: "messages" })
    const messagesBody = [
      "event: keepalive\ndata: not-valid-json",
      `event: message_start\ndata: ${JSON.stringify({ type: "message_start", message: { usage: { input_tokens: 1, output_tokens: 0 } } })}`,
      `event: content_block_start\ndata: ${JSON.stringify({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })}`,
      `event: content_block_delta\ndata: ${JSON.stringify({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hello" } })}`,
      `event: content_block_stop\ndata: ${JSON.stringify({ type: "content_block_stop", index: 0 })}`,
      `event: message_delta\ndata: ${JSON.stringify({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } })}`,
      `event: message_stop\ndata: ${JSON.stringify({ type: "message_stop" })}`,
      "",
    ].join("\n\n")
    const messagesResponse = yield* generateResponse(ai.request({ model: messages, prompt: "Hello" })).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.succeed(input.respond(messagesBody, { headers: { "content-type": "text/event-stream" } })),
        ),
      ),
    )
    expect(Message.text(messagesResponse.message)).toBe("Hello")
  }),
)

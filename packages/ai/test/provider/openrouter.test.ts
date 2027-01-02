import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, CacheHint, Message } from "../../src/effect.js"
import { compileRequest } from "../../src/route/client.js"
import { decodeJson } from "../../src/utils/json.js"
import * as OpenRouter from "../../src/providers/openrouter.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { languageModel } from "../lib/model.js"

describe("OpenRouter", () => {
  it.effect("prepares OpenRouter models through the OpenAI-compatible Chat route", () =>
    Effect.gen(function* () {
      const model = OpenRouter.openrouter({ apiKey: "test-key" }).model("openai/gpt-4o-mini")

      expect(model).toMatchObject({
        id: "openai/gpt-4o-mini",
        provider: "openrouter",
        api: { name: "chat-completions" },
      })
      expect(model.api.baseURL).toBe("https://openrouter.ai/api/v1")

      const prepared = yield* compileRequest(ai.request({ model, prompt: "Say hello." }))

      expect(prepared.api).toBe("chat-completions")
      expect(prepared.body).toMatchObject({
        model: "openai/gpt-4o-mini",
        messages: [{ role: "user", content: "Say hello." }],
        stream: true,
        usage: { include: true },
      })
    }),
  )

  it.effect("places default cache breakpoints on tools, system boundaries, and the conversation tail", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          system: [
            { type: "text", text: "Base agent" },
            { type: "text", text: "Model details" },
            { type: "text", text: "Project instructions" },
          ],
          tools: [
            { name: "read", description: "Read", inputSchema: { type: "object", properties: {} } },
            { name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } },
          ],
          prompt: "Hello",
        }),
      )

      expect(prepared.body.tools?.map((tool) => tool.cache_control)).toEqual([undefined, { type: "ephemeral" }])
      expect(prepared.body.messages).toMatchObject([
        {
          role: "system",
          content: [
            { text: "Base agent", cache_control: { type: "ephemeral" } },
            { text: "Model details" },
            { text: "Project instructions", cache_control: { type: "ephemeral" } },
          ],
        },
        { role: "user", content: [{ text: "Hello", cache_control: { type: "ephemeral" } }] },
      ])
      expect(prepared.body.messages[0]?.content).not.toContainEqual(
        expect.objectContaining({ text: "Model details", cache_control: expect.anything() }),
      )
    }),
  )

  it.effect("places default cache breakpoints on OpenRouter latest-model aliases", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("~anthropic/claude-sonnet-latest"),
          system: "Base agent",
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } }],
          prompt: "Hello",
        }),
      )

      expect(prepared.body.tools?.[0]?.cache_control).toEqual({ type: "ephemeral" })
      expect(prepared.body.messages).toMatchObject([
        { role: "system", content: [{ text: "Base agent", cache_control: { type: "ephemeral" } }] },
        { role: "user", content: [{ text: "Hello", cache_control: { type: "ephemeral" } }] },
      ])
    }),
  )

  it.effect("skips the tool breakpoint for Qwen, which caches tools with the system prompt", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("qwen/qwen3-coder-plus"),
          system: "Base agent",
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } }],
          prompt: "Hello",
        }),
      )

      expect(prepared.body.tools?.[0]?.cache_control).toBeUndefined()
      expect(prepared.body.messages).toMatchObject([
        { role: "system", content: [{ text: "Base agent", cache_control: { type: "ephemeral" } }] },
        { role: "user", content: [{ text: "Hello", cache_control: { type: "ephemeral" } }] },
      ])
    }),
  )

  it.effect("places the default Qwen conversation-tail breakpoint inside tool-result text", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("qwen/qwen3-coder-plus"),
          messages: [
            Message.user("Call the tool"),
            Message.assistant([{ type: "tool-call", id: "call_1", name: "lookup", input: {} }]),
            Message.tool({ id: "call_1", name: "lookup", result: "Done" }),
          ],
        }),
      )

      expect(prepared.body.messages.at(-1)).toMatchObject({
        role: "tool",
        tool_call_id: "call_1",
        content: [{ type: "text", text: "Done", cache_control: { type: "ephemeral" } }],
      })
    }),
  )

  it.effect("places breakpoints for any upstream when the model declares cache markers", () =>
    Effect.gen(function* () {
      const model = OpenRouter.openrouter({ apiKey: "test-key" }).model("vendor/claude-proxy")
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({
            ...model,
            capabilities: { cache: { explicit: { targets: ["tools", "system", "messages"] } } },
          }),
          system: "Base agent",
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } }],
          prompt: "Hello",
        }),
      )

      expect(prepared.body.tools?.[0]?.cache_control).toEqual({ type: "ephemeral" })
      expect(prepared.body.messages).toMatchObject([
        { role: "system", content: [{ text: "Base agent", cache_control: { type: "ephemeral" } }] },
        { role: "user", content: [{ text: "Hello", cache_control: { type: "ephemeral" } }] },
      ])
    }),
  )

  it.effect("sends no default breakpoints to upstreams that cache without them", () =>
    Effect.gen(function* () {
      const openrouter = OpenRouter.openrouter({ apiKey: "test-key" })
      const bodies = yield* Effect.forEach(["google/gemini-2.5-flash", "openai/gpt-5-mini"], (id) =>
        compileRequest(
          ai.request({
            model: openrouter.model(id),
            system: "Base agent",
            tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } }],
            prompt: "Hello",
          }),
        ).pipe(Effect.map((prepared) => prepared.body)),
      )

      bodies.forEach((body) => {
        expect(body.tools?.[0]?.cache_control).toBeUndefined()
        expect(body.messages).toMatchObject([
          { role: "system", content: "Base agent" },
          { role: "user", content: "Hello" },
        ])
      })
    }),
  )

  it.effect("lowers the native cache policy to OpenRouter cache controls", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          system: [
            { type: "text", text: "Base agent", cache: new CacheHint({ type: "ephemeral", ttl: "1h" }) },
            { type: "text", text: "Project instructions" },
          ],
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } }],
          prompt: "Hello",
          cache: { tools: true, system: true, messages: { tail: 1 } },
        }),
      )

      expect(prepared.body).toMatchObject({
        tools: [{ cache_control: { type: "ephemeral" } }],
        messages: [
          {
            role: "system",
            content: [
              { text: "Base agent", cache_control: { type: "ephemeral", ttl: "1h" } },
              { text: "Project instructions", cache_control: { type: "ephemeral" } },
            ],
          },
          {
            role: "user",
            content: [{ text: "Hello", cache_control: { type: "ephemeral" } }],
          },
        ],
      })
    }),
  )

  it.effect("lowers manual assistant and tool-result cache hints", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          cache: "none",
          messages: [
            Message.user("Call the tool"),
            Message.assistant("Unmarked reply"),
            Message.user("Call again"),
            Message.assistant([
              { type: "text", text: "Calling", cache: new CacheHint({ type: "ephemeral" }) },
              { type: "tool-call", id: "call_1", name: "lookup", input: {} },
            ]),
            Message.tool({
              id: "call_1",
              name: "lookup",
              result: "Done",
              cache: new CacheHint({ type: "ephemeral", ttl: "1h" }),
            }),
          ],
        }),
      )

      expect(prepared.body.messages).toMatchObject([
        { role: "user", content: "Call the tool" },
        { role: "assistant", content: "Unmarked reply" },
        { role: "user", content: "Call again" },
        {
          role: "assistant",
          content: [{ type: "text", text: "Calling", cache_control: { type: "ephemeral" } }],
          tool_calls: [{ id: "call_1", type: "function", function: { name: "lookup", arguments: "{}" } }],
        },
        {
          role: "tool",
          content: [{ type: "text", text: "Done", cache_control: { type: "ephemeral", ttl: "1h" } }],
        },
      ])
    }),
  )

  it.effect("caps manual cache controls at four breakpoints", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          cache: "none",
          system: [1, 2, 3, 4, 5].map((index) => ({ type: "text" as const, text: `System ${index}`, cache })),
          prompt: "Hello",
        }),
      )

      const system = prepared.body.messages[0]
      expect(system?.role).toBe("system")
      expect(
        system && Array.isArray(system.content)
          ? system.content.filter((part) => "cache_control" in part && part.cache_control !== undefined)
          : [],
      ).toHaveLength(4)
    }),
  )

  it.effect("omits reasoning-only assistant messages without emitting cache markers", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          cache: { messages: "latest-assistant" },
          messages: [Message.user("Think"), Message.assistant([{ type: "reasoning", text: "Reasoning" }])],
        }),
      )

      expect(prepared.body.messages).toEqual([{ role: "user", content: "Think" }])
    }),
  )

  it.effect("counts wrapped system-update markers once so all four default breakpoints survive", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          system: [
            { type: "text", text: "Base agent" },
            { type: "text", text: "Project instructions" },
          ],
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } }],
          messages: [Message.user("Start"), Message.system("Updated instructions")],
        }),
      )

      expect(prepared.body.tools?.[0]?.cache_control).toEqual({ type: "ephemeral" })
      expect(prepared.body.messages.at(-1)).toMatchObject({
        role: "user",
        content: [
          { type: "text", text: "Start" },
          {
            type: "text",
            text: "<system-update>\nUpdated instructions\n</system-update>",
            cache_control: { type: "ephemeral" },
          },
        ],
      })
    }),
  )

  it.effect("allows usage accounting to be disabled explicitly", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({
            apiKey: "test-key",
            usage: false,
          }).model("openai/gpt-4o-mini"),
          cache: "none",
          prompt: "Hello",
        }),
      )

      expect(prepared.body.usage).toEqual({ include: false })
    }),
  )

  it.effect("fits the reasoning budget to half the output limit", () =>
    Effect.gen(function* () {
      const reasoning = (maxTokens: number | undefined, value: Record<string, unknown>) =>
        compileRequest(
          ai.request({
            model: OpenRouter.openrouter({ apiKey: "test-key" }).model("qwen/qwen3.8-flash"),
            cache: "none",
            prompt: "Hello",
            ...(maxTokens === undefined ? {} : { maxTokens }),
            native: { reasoning: value },
          }),
        ).pipe(Effect.map((prepared) => prepared.body.reasoning))

      expect(yield* reasoning(32_000, { max_tokens: 131_071 })).toEqual({ max_tokens: 16_000 })
      expect(yield* reasoning(131_072, { max_tokens: 65_536 })).toEqual({ max_tokens: 65_536 })
      expect(yield* reasoning(1_500, { max_tokens: 65_536 })).toEqual({ max_tokens: 1_024 })
      expect(yield* reasoning(undefined, { max_tokens: 131_071 })).toEqual({ max_tokens: 131_071 })
      expect(yield* reasoning(32_000, { effort: "high" })).toEqual({ effort: "high" })
    }),
  )

  it.effect("applies OpenRouter payload options from the model helper", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({
            apiKey: "test-key",
            usage: true,
            reasoning: { effort: "high" },
            models: ["anthropic/claude-sonnet-4.6", "google/gemini-3.1-pro"],
            provider: { order: ["anthropic", "google"], require_parameters: true },
            plugins: [{ id: "response-healing" }],
            web_search_options: { engine: "native", max_results: 3 },
            debug: { echo_upstream_body: true },
            user: "user_123",
            future_option: { enabled: true },
          }).model("anthropic/claude-3.7-sonnet:thinking"),
          prompt: "Think briefly.",
          affinity: "session_123",
        }),
      )

      expect(prepared.body).toMatchObject({
        usage: { include: true },
        reasoning: { effort: "high" },
        prompt_cache_key: "session_123",
        models: ["anthropic/claude-sonnet-4.6", "google/gemini-3.1-pro"],
        provider: { order: ["anthropic", "google"], require_parameters: true },
        plugins: [{ id: "response-healing" }],
        web_search_options: { engine: "native", max_results: 3 },
        debug: { echo_upstream_body: true },
        user: "user_123",
        future_option: { enabled: true },
      })
    }),
  )

  it.effect("sends OpenRouter routing options on the Responses route", () =>
    ai
      .generate(
        ai.request({
          model: OpenRouter.openrouter({
            apiKey: "test-key",
            models: ["openai/gpt-5.4-mini"],
            provider: { only: ["openai"], allow_fallbacks: false },
            plugins: [{ id: "response-healing" }],
            debug: { echo_upstream_body: true },
            user: "user_123",
            reasoningEffort: "low",
          }).model("openai/gpt-5.4", { api: "responses" }),
          prompt: "Hello",
        }),
      )
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.sync(() => {
              expect(input.request.url).toBe("https://openrouter.ai/api/v1/responses")
              expect(JSON.parse(input.text)).toMatchObject({
                model: "openai/gpt-5.4",
                store: false,
                reasoning: { effort: "low" },
                models: ["openai/gpt-5.4-mini"],
                provider: { only: ["openai"], allow_fallbacks: false },
                plugins: [{ id: "response-healing" }],
                debug: { echo_upstream_body: true },
                user: "user_123",
              })
              return input.respond(sseEvents({ type: "response.completed", response: { id: "resp_1" } }), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("omits the prompt cache key when caching is disabled", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("openai/gpt-4o-mini"),
          prompt: "Hello",
          affinity: "session_123",
          cache: "none",
        }),
      )

      expect(prepared.body).not.toHaveProperty("prompt_cache_key")
    }),
  )

  it.effect("filters invalid known OpenRouter options while preserving extensions", () =>
    Effect.gen(function* () {
      const invalid: Record<string, unknown> = {
        usage: "yes",
        models: "anthropic/claude-sonnet-4.6",
        provider: [],
        plugins: {},
        web_search_options: [],
        debug: [],
        user: 123,
        reasoning: [],
        promptCacheKey: 123,
        future_option: { enabled: true },
      }
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({
            apiKey: "test-key",
            ...invalid,
          }).model("openai/gpt-4o-mini"),
          prompt: "Hello",
        }),
      )

      expect(prepared.body).toMatchObject({ future_option: { enabled: true } })
      expect(prepared.body).not.toHaveProperty("usage")
      expect(prepared.body).not.toHaveProperty("models")
      expect(prepared.body).not.toHaveProperty("provider")
      expect(prepared.body).not.toHaveProperty("plugins")
      expect(prepared.body).not.toHaveProperty("web_search_options")
      expect(prepared.body).not.toHaveProperty("debug")
      expect(prepared.body).not.toHaveProperty("user")
      expect(prepared.body).not.toHaveProperty("reasoning")
      expect(prepared.body).not.toHaveProperty("prompt_cache_key")
    }),
  )

  it.effect("preserves the upstream provider finish reason", () =>
    Effect.gen(function* () {
      const model = OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6")
      const response = yield* ai.generate(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              choices: [{ delta: { content: "Hello" }, finish_reason: "stop", native_finish_reason: "end_turn" }],
            }),
          ),
        ),
      )

      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
    }),
  )

  it.effect("fails on a mid-stream provider error", () =>
    Effect.gen(function* () {
      const model = OpenRouter.openrouter({ apiKey: "test-key" }).model("openai/gpt-4o-mini")
      const error = yield* ai.generate(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              error: { code: 502, message: "Provider disconnected" },
            }),
          ),
        ),
        Effect.flip,
      )

      expect(error.reason).toMatchObject({ _tag: "Provider" })
      expect(error.message).toContain("Provider disconnected")
    }),
  )

  it.effect("surfaces the upstream message from OpenRouter metadata.raw", () =>
    Effect.gen(function* () {
      const model = OpenRouter.openrouter({ apiKey: "test-key" }).model("google/gemini-4-argon")
      const upstream = "Requests ending with a model turn are not supported."
      const body = JSON.stringify({
        error: {
          code: 400,
          message: "Provider returned error",
          metadata: {
            raw: JSON.stringify({ error: { code: 400, message: upstream, status: "INVALID_ARGUMENT" } }),
            provider_name: "Google",
          },
        },
      })
      const error = yield* ai
        .generate(ai.request({ model, prompt: "Look at the image." }))
        .pipe(
          Effect.provide(fixedResponse(body, { status: 400, headers: { "content-type": "application/json" } })),
          Effect.flip,
        )

      expect(error.reason._tag).toBe("InvalidRequest")
      expect(error.message).toContain(upstream)
    }),
  )

  it.effect("anchors text-free tool media on the OpenRouter Gemini route", () =>
    Effect.gen(function* () {
      const model = OpenRouter.openrouter({ apiKey: "test-key" }).model("google/gemini-4-argon")
      const anchor = { type: "text", text: "Attached media from tool result:" }
      const compileTool = (value: ReadonlyArray<Record<string, unknown>>) =>
        compileRequest(
          ai.request({
            model,
            cache: "none",
            messages: [
              Message.assistant([{ type: "tool-call", id: "call_1", name: "read", input: {} }]),
              Message.tool({
                id: "call_1",
                name: "read",
                result: { type: "content", value },
              }),
            ],
          }),
        )

      const unnamedImage = yield* compileTool([{ type: "file", uri: "data:image/png;base64,AAEC", mime: "image/png" }])
      expect(unnamedImage.body.messages.at(-1)).toEqual({
        role: "user",
        content: [anchor, { type: "image_url", image_url: { url: "data:image/png;base64,AAEC" } }],
      })

      const pdf = yield* compileTool([
        {
          type: "file",
          uri: "data:application/pdf;base64,JVBERi0=",
          mime: "application/pdf",
          name: "report.pdf",
        },
      ])
      expect(pdf.body.messages.at(-1)).toEqual({
        role: "user",
        content: [
          anchor,
          {
            type: "file",
            file: { filename: "report.pdf", file_data: "data:application/pdf;base64,JVBERi0=" },
          },
        ],
      })

      const namedImage = yield* compileTool([
        {
          type: "file",
          uri: "data:image/png;base64,AAEC",
          mime: "image/png",
          name: "pixel.png",
        },
      ])
      expect(namedImage.body.messages.at(-1)).toEqual({
        role: "user",
        content: [
          { type: "text", text: "pixel.png" },
          { type: "image_url", image_url: { url: "data:image/png;base64,AAEC" } },
        ],
      })
    }),
  )

  it.effect("leaves text-free tool media untouched on other OpenRouter routes", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("openai/gpt-4o-mini"),
          cache: "none",
          messages: [
            Message.assistant([{ type: "tool-call", id: "call_1", name: "read", input: {} }]),
            Message.tool({
              id: "call_1",
              name: "read",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/png;base64,AAEC", mime: "image/png" }],
              },
            }),
          ],
        }),
      )

      expect(prepared.body.messages.at(-1)).toEqual({
        role: "user",
        content: [{ type: "image_url", image_url: { url: "data:image/png;base64,AAEC" } }],
      })
    }),
  )

  it.effect("replays tool call details when the model declares reasoning_content", () =>
    Effect.gen(function* () {
      const model = OpenRouter.openrouter({ apiKey: "test-key" }).model("deepseek/deepseek-v4-pro", {
        compatibility: { reasoningField: "reasoning_content" },
      })
      const details = [
        { type: "reasoning.text", text: "Think", index: 0 },
        { type: "reasoning.encrypted", data: "opaque", index: 1 },
      ]
      const call = { id: "call_1", type: "function", function: { name: "lookup", arguments: "{}" } }
      const tools = [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }]
      const response = yield* ai
        .generate(ai.request({ model, tools, prompt: "Look it up" }))
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { choices: [{ delta: { reasoning: "Think", reasoning_details: details, reasoning_opaque: "other" } }] },
                { choices: [{ delta: { tool_calls: [{ ...call, index: 0 }] }, finish_reason: "tool_calls" }] },
              ),
            ),
          ),
        )

      const messages = [
        Message.assistant([
          { type: "reasoning", text: "Plain" },
          { type: "text", text: "Answer" },
        ]),
        Message.user("Look it up"),
        response.message,
        Message.tool({ id: "call_1", name: "lookup", result: "Done" }),
      ]
      yield* ai.generate(ai.request({ model, tools, messages })).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.sync(() => {
              expect(decodeJson(input.text)).toHaveProperty("messages", [
                { role: "assistant", content: "Answer" },
                { role: "user", content: "Look it up" },
                {
                  role: "assistant",
                  content: null,
                  tool_calls: [call],
                  reasoning: "Think",
                  reasoning_details: details,
                },
                { role: "tool", tool_call_id: "call_1", content: "Done" },
              ])
              return input.respond(sseEvents({ choices: [{ delta: { content: "OK" }, finish_reason: "stop" }] }), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      )
    }),
  )

  it.effect("preserves manually supplied reasoning details", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.text", text: "Think", format: "anthropic-claude-v1", index: 0 },
        { type: "reasoning.text", text: "ing", format: "anthropic-claude-v1", index: 0 },
        { type: "reasoning.text", signature: "signed", format: "anthropic-claude-v1", index: 0 },
        { type: "reasoning.encrypted", data: "opaque", format: "openai-responses-v1", index: 1 },
      ]
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          cache: "none",
          messages: [
            Message.assistant(""),
            Message.assistant([
              {
                type: "reasoning",
                text: "Thinking",
                native: { openrouter: { reasoningField: "reasoning", reasoningDetails: details } },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: "Hello",
          reasoning: "Thinking",
          reasoning_content: undefined,
          reasoning_details: details,
          reasoning_text: undefined,
        },
      ])
    }),
  )

  it.effect("drops unrecognized details and preserves duplicate continuation details", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.encrypted", id: "state", data: "opaque" },
        { type: "reasoning.encrypted", id: "state", data: "opaque" },
      ]
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          cache: "none",
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "Thinking",
                native: {
                  openrouter: {
                    reasoningField: "reasoning",
                    reasoningDetails: [
                      { type: "reasoning.future", format: "provider-v2", state: { opaque: true } },
                      ...details,
                    ],
                  },
                },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: "Hello",
          reasoning: "Thinking",
          reasoning_content: undefined,
          reasoning_details: details,
          reasoning_text: undefined,
        },
      ])
    }),
  )

  it.effect("does not merge distinct adjacent reasoning text blocks", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.text", id: "first", index: 0, text: "A", opaque: "first" },
        { type: "reasoning.text", id: "second", index: 1, text: "B", opaque: "second" },
      ]
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          cache: "none",
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "AB",
                native: { openrouter: { reasoningField: "reasoning", reasoningDetails: details } },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: "Hello",
          reasoning: "AB",
          reasoning_content: undefined,
          reasoning_details: details,
          reasoning_text: undefined,
        },
      ])
    }),
  )

  it.effect("omits scalar reasoning without continuation details", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenRouter.openrouter({ apiKey: "test-key" }).model("anthropic/claude-sonnet-4.6"),
          cache: "none",
          messages: [
            Message.assistant([
              { type: "reasoning", text: "Thinking" },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: "Hello",
          reasoning: undefined,
          reasoning_content: undefined,
          reasoning_details: undefined,
          reasoning_text: undefined,
        },
      ])
    }),
  )
})

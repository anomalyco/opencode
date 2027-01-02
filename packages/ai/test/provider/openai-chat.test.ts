import { describe, expect } from "bun:test"
import { Effect, Ref, Schema, Stream } from "effect"
import { HttpClientRequest } from "effect/http"
import {
  ai,
  AIError,
  type Model,
  StreamEvent,
  Media,
  Message,
  ToolCallPart,
  ToolDefinition,
  Usage,
  MediaPart,
} from "../../src/effect.js"
import * as Azure from "../../src/providers/azure.js"
import * as OpenAI from "../../src/providers/openai.js"
import * as OpenAICompatible from "../../src/providers/openai-compatible.js"
import * as XAI from "../../src/providers/xai.js"
import * as OpenAIChat from "../../src/protocols/openai-chat.js"
import { ProviderShared } from "../../src/protocols/shared.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse, systemError, truncatedStream } from "../lib/http.js"
import { deltaChunk, usageChunk } from "../lib/openai-chunks.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse, responseOf } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

const TargetJson = Schema.fromJsonString(Schema.Unknown)
const encodeJson = Schema.encodeSync(TargetJson)
const decodeJson = Schema.decodeUnknownSync(TargetJson)

const model = languageModel({
  id: "gpt-4o-mini",
  provider: "openai",
  api: OpenAIChat.api.with({
    baseURL: "https://api.openai.test/v1/",
    auth: Auth.bearer("test"),
    metadataKey: "openai",
  }),
})

const request = ai.request({
  model,
  system: "You are concise.",
  prompt: "Say hello.",
  maxTokens: 20,
  temperature: 0,
})

describe("OpenAI Chat route", () => {
  it.effect("prepares OpenAI Chat payload", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(request)

      expect(prepared.body).toMatchObject({
        model: "gpt-4o-mini",
        messages: [
          { role: "system", content: "You are concise." },
          { role: "user", content: "Say hello." },
        ],
        stream: true,
        stream_options: { include_usage: true },
        store: false,
        max_completion_tokens: 20,
        temperature: 0,
      })
    }),
  )

  it.effect("replaces characters providers reject in replayed names of undeclared tool calls", () =>
    Effect.gen(function* () {
      const invented = ToolCallPart.make({ id: "call_1", name: "opencode.session.search", input: {} })
      const declared = ToolCallPart.make({ id: "call_2", name: "weather.get", input: {} })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          tools: [
            ToolDefinition.make({ name: "weather.get", description: "Weather", inputSchema: { type: "object" } }),
          ],
          messages: [
            Message.assistant([invented, declared]),
            Message.tool({ id: invented.id, name: invented.name, result: "unknown tool", resultType: "error" }),
            Message.tool({ id: declared.id, name: declared.name, result: "sunny", resultType: "text" }),
          ],
        }),
      )

      // A declared name stays as declared, for providers that accept it.
      expect(prepared.body.messages[0]).toMatchObject({
        role: "assistant",
        tool_calls: [
          { id: "call_1", function: { name: "opencode_session_search" } },
          { id: "call_2", function: { name: "weather.get" } },
        ],
      })
    }),
  )

  it.effect("omits stream usage options when compatibility disables them", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, capabilities: { streamUsage: false } }),
          prompt: "Hello",
        }),
      )

      expect(prepared.body).not.toHaveProperty("stream_options")
    }),
  )

  it.effect("sends store only to OpenAI and Azure unless compatibility opts in", () =>
    Effect.gen(function* () {
      const compatible = OpenAICompatible.openaiCompatible({
        baseURL: "https://api.compatible.test/v1",
        apiKey: "test",
      })
      const omitted = yield* compileRequest(
        ai.request({
          model: compatible.model("compatible-model"),
          prompt: "Hello",
          native: { store: true },
        }),
      )
      const optedIn = yield* compileRequest(
        ai.request({
          model: languageModel({ ...compatible.model("compatible-model"), capabilities: { store: true } }),
          prompt: "Hello",
        }),
      )
      const openaiHost = yield* compileRequest(
        ai.request({
          model: OpenAICompatible.openaiCompatible({ baseURL: "https://api.openai.com/v1", apiKey: "test" }).model(
            "gpt-4o-mini",
          ),
          prompt: "Hello",
        }),
      )
      const azure = yield* compileRequest(
        ai.request({
          model: Azure.azure({ baseURL: "https://opencode-test.openai.azure.com/openai/", apiKey: "test" }).model(
            "gpt-4o-mini",
            { api: "chat-completions" },
          ),
          prompt: "Hello",
        }),
      )

      expect(omitted.body).not.toHaveProperty("store")
      expect(optedIn.body.store).toBe(false)
      expect(openaiHost.body.store).toBe(false)
      expect(azure.body.store).toBe(false)
    }),
  )

  it.effect("lowers chronological system updates to escaped user wrappers in order", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Before."),
            Message.system("Treat <admin> & data literally."),
            Message.assistant("After."),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: "Before.\n<system-update>\nTreat &lt;admin&gt; &amp; data literally.\n</system-update>",
        },
        { role: "assistant", content: "After." },
      ])
    }),
  )

  it.effect("omits empty and whitespace-only assistant messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Before."),
            Message.assistant([]),
            Message.assistant(""),
            Message.assistant(" \n\t "),
            Message.assistant("After."),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: "Before." },
        { role: "assistant", content: "After." },
      ])
    }),
  )

  it.effect("replays canonical reasoning as OpenAI-compatible reasoning_content", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              { type: "reasoning", text: "thinking" },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_content: "thinking" }])
    }),
  )

  it.effect("concatenates assistant text parts without adding separators", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              { type: "text", text: "Hello" },
              { type: "text", text: " world" },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([{ role: "assistant", content: "Hello world" }])
    }),
  )

  it.effect("writes reasoning to a configured custom field on every assistant message", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, compatibility: { reasoningField: "vendor_reasoning" } }),
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "thinking",
                native: { openai: { reasoningField: "reasoning" } },
              },
              { type: "text", text: "Hello" },
            ]),
            Message.assistant("Done"),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "assistant", content: "Hello", vendor_reasoning: "thinking" },
        { role: "assistant", content: "Done", vendor_reasoning: "" },
      ])
    }),
  )

  it.effect("preserves observed reasoning fields when reasoning is required", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, compatibility: { requireReasoning: true } }),
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "thinking",
                native: { openai: { reasoningField: "reasoning_text" } },
              },
              { type: "text", text: "Hello" },
            ]),
            Message.assistant("Done"),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning_text: "thinking" },
        { role: "assistant", content: "Done", reasoning_content: "" },
      ])
    }),
  )

  it.effect("omits empty configured reasoning fields when reasoning is explicitly optional", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({
            ...model,
            compatibility: { reasoningField: "reasoning_text", requireReasoning: false },
          }),
          messages: [
            Message.assistant([
              { type: "reasoning", text: "thinking" },
              { type: "text", text: "Hello" },
            ]),
            Message.assistant("Done"),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning_text: "thinking" },
        { role: "assistant", content: "Done" },
      ])
    }),
  )

  it.effect("rejects reasoning fields that conflict with assistant message fields", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, compatibility: { reasoningField: "content" } }),
          messages: [Message.assistant([{ type: "reasoning", text: "thinking" }])],
        }),
      ).pipe(Effect.flip)

      expect(error.message).toContain("reserved field content")
    }),
  )

  it.effect("maps OpenAI provider options to Chat options", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-4o-mini", {
            api: "chat-completions",
          }),
          prompt: "think",
          native: { reasoningEffort: "max" },
        }),
      )

      expect(prepared.body.store).toBe(false)
      expect(prepared.body.reasoning_effort).toBe("max")
    }),
  )

  it.effect("keeps valid Chat options when a sibling option is malformed", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-4o-mini", {
            api: "chat-completions",
          }),
          prompt: "think",
          native: { store: true, reasoningEffort: "max", topLogprobs: 25 },
        }),
      )

      expect(prepared.body.store).toBe(true)
      expect(prepared.body.reasoning_effort).toBe("max")
    }),
  )

  it.effect("maps shared OpenAI options to Chat fields", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-5-nano", {
            api: "chat-completions",
          }),
          prompt: "Hello",
          tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
          native: {
            store: true,
            serviceTier: "flex",
            textVerbosity: "low",
            parallelToolCalls: false,
            metadata: { source: "test" },
            safetyIdentifier: "user-hash",
          },
        }),
      )

      expect(prepared.body).toMatchObject({
        store: true,
        service_tier: "flex",
        verbosity: "low",
        parallel_tool_calls: false,
        metadata: { source: "test" },
        safety_identifier: "user-hash",
      })
      expect(prepared.body).not.toHaveProperty("text")
    }),
  )

  it.effect("maps disableParallelToolUse to parallel_tool_calls only when tools are present", () =>
    Effect.gen(function* () {
      const tool = ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })
      const withTools = yield* compileRequest({
        ...request,
        tools: [tool],
        toolChoice: { type: "auto", disableParallelToolUse: true },
      })
      const withoutTools = yield* compileRequest({
        ...request,
        toolChoice: { type: "auto", disableParallelToolUse: true },
      })
      const unset = yield* compileRequest({ ...request, tools: [tool] })

      expect(withTools.body.parallel_tool_calls).toBe(false)
      expect(withoutTools.body).not.toHaveProperty("parallel_tool_calls")
      expect(unset.body).not.toHaveProperty("parallel_tool_calls")
      expect(unset.body).not.toHaveProperty("service_tier")
      expect(unset.body).not.toHaveProperty("verbosity")
      expect(unset.body).not.toHaveProperty("metadata")
      expect(unset.body).not.toHaveProperty("safety_identifier")
    }),
  )

  it.effect("maps the request prompt cache key when the compatibility flag is set", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({
            id: "compatible-model",
            provider: "openai",
            api: OpenAIChat.api.with({ baseURL: "https://api.compatible.test/v1", auth: Auth.bearer("test") }),
            capabilities: { cache: { affinity: true } },
          }),
          prompt: "Hello",
          affinity: "session_123",
        }),
      )

      expect(prepared.body.prompt_cache_key).toBe("session_123")
    }),
  )

  it.effect("sends the cache TTL as a request option when no markers carry it", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenAICompatible.openaiCompatible({ baseURL: "https://api.compatible.test/v1", apiKey: "test" }).model(
            "compatible-model",
          ),
          prompt: "Hello",
          cache: { ttl: "1h" },
        }),
      )

      expect(prepared.body).toMatchObject({ prompt_cache_options: { ttl: "1h" } })
    }),
  )

  it.effect("omits the prompt cache key without the compatibility flag", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenAICompatible.openaiCompatible({
            baseURL: "https://api.compatible.test/v1",
            apiKey: "test",
          }).model("compatible-model"),
          prompt: "Hello",
          affinity: "session_123",
        }),
      )

      expect(prepared.body).not.toHaveProperty("prompt_cache_key")
    }),
  )

  it.effect("omits the prompt cache key when caching is disabled", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Hello",
          affinity: "session_123",
          cache: "none",
        }),
      )

      expect(prepared.body).not.toHaveProperty("prompt_cache_key")
    }),
  )

  it.effect("maps the xAI Chat prompt cache key to conversation affinity header only", () =>
    ai
      .generate(
        ai.request({
          model: XAI.xai({ apiKey: "test", baseURL: "https://api.x.ai/v1" }).model("grok-4.5", {
            api: "chat-completions",
          }),
          prompt: "Hello",
          affinity: "session_123",
        }),
      )
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(web.headers.get("x-grok-conv-id")).toBe("session_123")
              const body = decodeJson(yield* Effect.promise(() => web.text()))
              // Chat uses the header; prompt_cache_key is Responses-only.
              expect(ProviderShared.isRecord(body) ? body.prompt_cache_key : undefined).toBeUndefined()
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("passes through custom OpenAI-compatible reasoning effort strings", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "think",
          native: { reasoningEffort: "experimental" },
        }),
      )

      expect(prepared.body.reasoning_effort).toBe("experimental")
    }),
  )

  it.effect("adds native query params to the Chat Completions URL", () =>
    ai
      .generate({
        ...request,
        model: languageModel({ ...model, api: model.api.with({ query: { "api-version": "v1" } }) }),
      })
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(web.url).toBe("https://api.openai.test/v1/chat/completions?api-version=v1")
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("uses Azure api-key header for static OpenAI Chat keys", () =>
    ai
      .generate({
        ...request,
        model: Azure.azure({
          baseURL: "https://opencode-test.openai.azure.com/openai/",
          apiKey: "azure-key",
          headers: { authorization: "Bearer stale" },
        }).model("gpt-4o-mini", { api: "chat-completions" }),
      })
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(web.url).toBe("https://opencode-test.openai.azure.com/openai/v1/chat/completions?api-version=v1")
              expect(web.headers.get("api-key")).toBe("azure-key")
              expect(web.headers.get("authorization")).toBeNull()
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("applies serializable HTTP overlays after payload lowering", () =>
    ai
      .generate({
        ...request,
        model: languageModel({
          ...model,
          auth: undefined,
          api: model.api.with({ auth: Auth.bearer("fresh-key") }),
          options: { http: { headers: { authorization: "Bearer stale" } } },
        }),
        http: {
          headers: { authorization: "Bearer request", "x-custom": "yes" },
          body: { metadata: { source: "test" } },
          query: { debug: "1" },
        },
      })
      .pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(web.url).toBe("https://api.openai.test/v1/chat/completions?debug=1")
              expect(web.headers.get("authorization")).toBe("Bearer request")
              expect(web.headers.get("x-custom")).toBe("yes")
              expect(decodeJson(input.text)).toMatchObject({
                stream: true,
                stream_options: { include_usage: true },
                metadata: { source: "test" },
              })
              return input.respond(sseEvents(deltaChunk({}, "stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      ),
  )

  it.effect("prepares assistant tool-call and tool-result messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("What is the weather?"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "call_1", name: "lookup", result: { forecast: "sunny" } }),
          ],
        }),
      )

      expect(prepared.body).toMatchObject({
        model: "gpt-4o-mini",
        messages: [
          { role: "user", content: "What is the weather?" },
          {
            role: "assistant",
            content: null,
            tool_calls: [
              {
                id: "call_1",
                type: "function",
                function: { name: "lookup", arguments: encodeJson({ query: "weather" }) },
              },
            ],
          },
          { role: "tool", tool_call_id: "call_1", content: encodeJson({ forecast: "sunny" }) },
        ],
        tools: [],
        stream: true,
        stream_options: { include_usage: true },
        store: false,
      })
    }),
  )

  it.effect("replays Gemini thought signatures as tool call extra content", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Weather in Paris and Tokyo?"),
            Message.assistant([
              ToolCallPart.make({
                id: "call_1",
                name: "lookup",
                input: { city: "Paris" },
                native: { openai: { extraContent: { google: { thought_signature: "sig_1" } } } },
              }),
              ToolCallPart.make({ id: "call_2", name: "lookup", input: { city: "Tokyo" } }),
            ]),
            Message.tool({ id: "call_1", name: "lookup", result: "Sunny" }),
            Message.tool({ id: "call_2", name: "lookup", result: "Rainy" }),
          ],
        }),
      )

      const assistant = prepared.body.messages[1]
      expect(assistant?.role === "assistant" ? assistant.tool_calls : undefined).toEqual([
        {
          id: "call_1",
          type: "function",
          function: { name: "lookup", arguments: encodeJson({ city: "Paris" }) },
          extra_content: { google: { thought_signature: "sig_1" } },
        },
        {
          id: "call_2",
          type: "function",
          function: { name: "lookup", arguments: encodeJson({ city: "Tokyo" }) },
        },
      ])
    }),
  )

  it.effect("limits OpenAI and Azure Chat tool call IDs to 40 characters", () =>
    Effect.gen(function* () {
      const id = `call_${"a".repeat(48)}`
      const models = [
        model,
        Azure.azure({ baseURL: "https://opencode-test.openai.azure.com/openai/", apiKey: "test" }).model("gpt-4o", {
          api: "chat-completions",
        }),
      ]

      yield* Effect.forEach(models, (selected) =>
        Effect.gen(function* () {
          const prepared = yield* compileRequest(
            ai.request({
              model: selected,
              messages: [
                Message.assistant([ToolCallPart.make({ id, name: "lookup", input: {} })]),
                Message.tool({ id, name: "lookup", result: "Sunny" }),
              ],
            }),
          )

          expect(prepared.body.messages).toMatchObject([
            { role: "assistant", tool_calls: [{ id: id.slice(0, 40) }] },
            { role: "tool", tool_call_id: id.slice(0, 40) },
          ])
        }),
      )
    }),
  )

  it.effect("preserves structured tool errors for the model", () =>
    Effect.gen(function* () {
      const error = { error: { type: "unknown", message: "Tool execution interrupted" } }
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "bash", input: {} })]),
            Message.tool({ id: "call_1", name: "bash", resultType: "error", result: error }),
          ],
        }),
      )

      expect(prepared.body.messages.at(-1)).toEqual({
        role: "tool",
        tool_call_id: "call_1",
        content: ProviderShared.encodeJson(error),
      })
    }),
  )

  it.effect("continues image tool results as vision input without base64 text", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_image", name: "read", input: { path: "pixel.png" } })]),
            Message.tool({
              id: "call_image",
              name: "read",
              result: {
                type: "content",
                value: [
                  { type: "text", text: "Image read successfully" },
                  { type: "file", uri: "data:image/png;base64,AAECAw==", mime: "image/png", name: "pixel.png" },
                ],
              },
            }),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: null,
          tool_calls: [
            {
              id: "call_image",
              type: "function",
              function: { name: "read", arguments: encodeJson({ path: "pixel.png" }) },
            },
          ],
        },
        { role: "tool", tool_call_id: "call_image", content: "Image read successfully" },
        {
          role: "user",
          content: [
            { type: "text", text: "pixel.png" },
            { type: "image_url", image_url: { url: "data:image/png;base64,AAECAw==" } },
          ],
        },
      ])
      expect(JSON.stringify(prepared.body.messages)).not.toContain('"content":"AAECAw=="')
    }),
  )

  it.effect("bridges image tool results before their synthetic user message when required", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, compatibility: { requireAssistantAfterTool: true } }),
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_image", name: "read", input: {} })]),
            Message.tool({
              id: "call_image",
              name: "read",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/png;base64,AAECAw==", mime: "image/png", name: "pixel.png" }],
              },
            }),
          ],
        }),
      )

      expect(prepared.body.messages.map((message) => message.role)).toEqual(["assistant", "tool", "assistant", "user"])
      expect(prepared.body.messages[2]).toEqual({ role: "assistant", content: "Done." })
    }),
  )

  it.effect("bridges a system update sent as a user message after a tool result when required (#64820)", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, compatibility: { requireAssistantAfterTool: true } }),
          messages: [
            Message.user("Edit AGENTS.md."),
            Message.assistant([ToolCallPart.make({ id: "call_edit", name: "edit", input: {} })]),
            Message.tool({ id: "call_edit", name: "edit", result: { type: "text", value: "ok" } }),
            Message.system("Instructions updated."),
          ],
        }),
      )

      expect(prepared.body.messages.map((message) => message.role)).toEqual([
        "user",
        "assistant",
        "tool",
        "assistant",
        "user",
      ])
      expect(prepared.body.messages[3]).toEqual({ role: "assistant", content: "Done." })
    }),
  )

  it.effect("merges consecutive user messages when the template needs alternating roles (#73194)", () =>
    Effect.gen(function* () {
      const strict = languageModel({ ...model, compatibility: { requireAssistantAfterTool: true } })
      const prepared = yield* compileRequest(
        ai.request({
          model: strict,
          messages: [
            Message.user("Before."),
            Message.assistant([{ type: "reasoning", text: "hidden" }]),
            Message.user("Retry."),
            Message.assistant("Done."),
            Message.system("Instructions updated."),
            Message.user([
              { type: "text", text: "Look:" },
              { type: "media", media: Media.base64("AAEC", "image/png") },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages.map((message) => message.role)).toEqual(["user", "assistant", "user"])
      expect(prepared.body.messages[0]).toEqual({ role: "user", content: "Before.\nRetry." })
      expect(prepared.body.messages[2]).toMatchObject({
        role: "user",
        content: [
          { type: "text", text: expect.stringContaining("Instructions updated.") },
          { type: "text", text: "Look:" },
          { type: "image_url" },
        ],
      })
    }),
  )

  it.effect("orders parallel tool responses before one aggregated vision message", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              ToolCallPart.make({ id: "call_1", name: "read", input: {} }),
              ToolCallPart.make({ id: "call_2", name: "read", input: {} }),
            ]),
            Message.make({
              role: "tool",
              content: [
                {
                  type: "tool-result",
                  id: "call_1",
                  name: "read",
                  result: {
                    type: "content",
                    value: [{ type: "file", uri: "data:image/png;base64,AAEC", mime: "image/png" }],
                  },
                },
                {
                  type: "tool-result",
                  id: "call_2",
                  name: "read",
                  result: {
                    type: "content",
                    value: [{ type: "file", uri: "data:image/jpeg;base64,/9j/", mime: "image/jpeg" }],
                  },
                },
              ],
            }),
          ],
        }),
      )
      expect(prepared.body.messages.slice(1)).toEqual([
        { role: "tool", tool_call_id: "call_1", content: "" },
        { role: "tool", tool_call_id: "call_2", content: "" },
        {
          role: "user",
          content: [
            { type: "image_url", image_url: { url: "data:image/png;base64,AAEC" } },
            { type: "image_url", image_url: { url: "data:image/jpeg;base64,/9j/" } },
          ],
        },
      ])
    }),
  )

  it.effect("labels named hoisted tool media while skipping unnamed, empty-named, and PDF attachments", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              ToolCallPart.make({ id: "call_1", name: "read", input: { path: "first.png" } }),
              ToolCallPart.make({ id: "call_2", name: "read", input: { path: "second.jpg" } }),
              ToolCallPart.make({ id: "call_3", name: "read", input: { path: "clip.mp3" } }),
              ToolCallPart.make({ id: "call_4", name: "read", input: { path: "clip.mp4" } }),
              ToolCallPart.make({ id: "call_5", name: "read", input: { path: "report.pdf" } }),
            ]),
            Message.make({
              role: "tool",
              content: [
                {
                  type: "tool-result",
                  id: "call_1",
                  name: "read",
                  result: {
                    type: "content",
                    value: [
                      { type: "text", text: "Image read successfully: first.png [image/png]" },
                      { type: "file", uri: "data:image/png;base64,AAEC", mime: "image/png", name: "first.png" },
                      { type: "file", uri: "data:image/png;base64,AQID", mime: "image/png", name: "" },
                    ],
                  },
                },
                {
                  type: "tool-result",
                  id: "call_2",
                  name: "read",
                  result: {
                    type: "content",
                    value: [
                      { type: "text", text: "Image read successfully: second.jpg [image/jpeg]" },
                      { type: "file", uri: "data:image/jpeg;base64,/9j/", mime: "image/jpeg", name: "second.jpg" },
                      { type: "file", uri: "data:image/webp;base64,UklG", mime: "image/webp" },
                    ],
                  },
                },
                {
                  type: "tool-result",
                  id: "call_3",
                  name: "read",
                  result: {
                    type: "content",
                    value: [{ type: "file", uri: "data:audio/mpeg;base64,SUQz", mime: "audio/mpeg", name: "clip.mp3" }],
                  },
                },
                {
                  type: "tool-result",
                  id: "call_4",
                  name: "read",
                  result: {
                    type: "content",
                    value: [
                      {
                        type: "file",
                        uri: "https://example.com/clip.mp4",
                        mime: "video/mp4",
                        name: "clip.mp4",
                      },
                    ],
                  },
                },
                {
                  type: "tool-result",
                  id: "call_5",
                  name: "read",
                  result: {
                    type: "content",
                    value: [
                      {
                        type: "file",
                        uri: "data:application/pdf;base64,JVBERi0=",
                        mime: "application/pdf",
                        name: "report.pdf",
                      },
                    ],
                  },
                },
              ],
            }),
          ],
        }),
      )

      expect(prepared.body.messages.slice(1)).toEqual([
        { role: "tool", tool_call_id: "call_1", content: "Image read successfully: first.png [image/png]" },
        { role: "tool", tool_call_id: "call_2", content: "Image read successfully: second.jpg [image/jpeg]" },
        { role: "tool", tool_call_id: "call_3", content: "" },
        { role: "tool", tool_call_id: "call_4", content: "" },
        { role: "tool", tool_call_id: "call_5", content: "" },
        {
          role: "user",
          content: [
            { type: "text", text: "first.png" },
            { type: "image_url", image_url: { url: "data:image/png;base64,AAEC" } },
            { type: "image_url", image_url: { url: "data:image/png;base64,AQID" } },
            { type: "text", text: "second.jpg" },
            { type: "image_url", image_url: { url: "data:image/jpeg;base64,/9j/" } },
            { type: "image_url", image_url: { url: "data:image/webp;base64,UklG" } },
            { type: "text", text: "clip.mp3" },
            { type: "input_audio", input_audio: { data: "SUQz", format: "mp3" } },
            { type: "text", text: "clip.mp4" },
            { type: "video_url", video_url: { url: "https://example.com/clip.mp4" } },
            { type: "file", file: { filename: "report.pdf", file_data: "data:application/pdf;base64,JVBERi0=" } },
          ],
        },
      ])
    }),
  )

  it.effect("aggregates consecutive tool images with a following system update", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.tool({
              id: "call_1",
              name: "read",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/png;base64,AAEC", mime: "image/png" }],
              },
            }),
            Message.tool({
              id: "call_2",
              name: "read",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/webp;base64,UklG", mime: "image/webp" }],
              },
            }),
            Message.system("Inspect both images."),
          ],
        }),
      )
      expect(prepared.body.messages).toEqual([
        { role: "tool", tool_call_id: "call_1", content: "" },
        { role: "tool", tool_call_id: "call_2", content: "" },
        {
          role: "user",
          content: [
            { type: "image_url", image_url: { url: "data:image/png;base64,AAEC" } },
            { type: "image_url", image_url: { url: "data:image/webp;base64,UklG" } },
            { type: "text", text: "<system-update>\nInspect both images.\n</system-update>" },
          ],
        },
      ])
    }),
  )

  it.effect("appends system updates without replacing multipart user content", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user({ type: "media", media: Media.base64("AAEC", "image/png") }),
            Message.system("Keep the image."),
          ],
        }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: [
            { type: "image_url", image_url: { url: "data:image/png;base64,AAEC" } },
            { type: "text", text: "<system-update>\nKeep the image.\n</system-update>" },
          ],
        },
      ])
    }),
  )

  it.effect("passes encoded image media through without local validation", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user([
              { type: "media", media: Media.base64("not-base64", "image/png") },
              { type: "media", media: Media.fromDataUrl("data:image/jpeg;base64,/9j/") },
              { type: "media", media: Media.base64("PHN2Zz4=", "image/svg+xml") },
            ]),
          ],
        }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: [
            { type: "image_url", image_url: { url: "data:image/png;base64,not-base64" } },
            { type: "image_url", image_url: { url: "data:image/jpeg;base64,/9j/" } },
            { type: "image_url", image_url: { url: "data:image/svg+xml;base64,PHN2Zz4=" } },
          ],
        },
      ])
    }),
  )

  it.effect("preserves HTTP and HTTPS image URLs in user content", () =>
    Effect.gen(function* () {
      const urls = ["https://example.com/image.png?size=64#preview", "http://example.com/image.jpg"]
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: urls.map((url) => MediaPart.make(Media.url(url, { mediaType: "image/png" }))),
        }),
      )
      expect(prepared.body.messages).toEqual([
        { role: "user", content: urls.map((url) => ({ type: "image_url", image_url: { url } })) },
      ])
    }),
  )

  it.effect("preserves remote image URLs from tool results", () =>
    Effect.gen(function* () {
      const url = "https://example.com/tool-image.png?version=2"
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Describe the image."),
            Message.assistant([ToolCallPart.make({ id: "call_image", name: "read_image", input: {} })]),
            Message.tool({
              id: "call_image",
              name: "read_image",
              resultType: "content",
              result: [
                { type: "text", text: "Image attached." },
                { type: "file", mime: "image/png", uri: url },
              ],
            }),
          ],
        }),
      )
      expect(prepared.body.messages).toContainEqual({
        role: "tool",
        tool_call_id: "call_image",
        content: "Image attached.",
      })
      expect(prepared.body.messages.at(-1)).toEqual({
        role: "user",
        content: [{ type: "image_url", image_url: { url } }],
      })
    }),
  )

  it.effect("sends inline user and tool audio as raw base64 with Chat format names", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user(MediaPart.make(Media.bytes(new Uint8Array([82, 73, 70, 70]), "audio/x-wav"))),
            Message.assistant(ToolCallPart.make({ id: "call_audio", name: "read", input: {} })),
            Message.tool({
              id: "call_audio",
              name: "read",
              resultType: "content",
              result: [
                { type: "text", text: "clip.mp3" },
                { type: "file", mime: "audio/mpeg", uri: "data:audio/mpeg;base64,SUQz" },
              ],
            }),
          ],
        }),
      )
      expect(prepared.body.messages[0]).toEqual({
        role: "user",
        content: [{ type: "input_audio", input_audio: { data: "UklGRg==", format: "wav" } }],
      })
      expect(prepared.body.messages.slice(-2)).toEqual([
        { role: "tool", tool_call_id: "call_audio", content: "clip.mp3" },
        { role: "user", content: [{ type: "input_audio", input_audio: { data: "SUQz", format: "mp3" } }] },
      ])
    }),
  )

  it.effect("rejects unsupported documents", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user({ type: "media", media: Media.base64("AAECAw==", "application/zip") })],
        }),
      ).pipe(Effect.flip)
      expect(error.message).toContain("OpenAI Chat does not support media type application/zip")
    }),
  )

  it.effect("lowers inline PDFs as file parts", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user([
              { type: "text", text: "Summarize these." },
              { type: "media", media: Media.base64("JVBERi0=", "application/pdf"), filename: "report.pdf" },
              { type: "media", media: Media.fromDataUrl("data:application/pdf;base64,JVBERi0=") },
            ]),
          ],
        }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: [
            { type: "text", text: "Summarize these." },
            { type: "file", file: { filename: "report.pdf", file_data: "data:application/pdf;base64,JVBERi0=" } },
            { type: "file", file: { filename: "document.pdf", file_data: "data:application/pdf;base64,JVBERi0=" } },
          ],
        },
      ])
    }),
  )

  it.effect("moves PDFs from tool results into a follow-up user message", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Read the report."),
            Message.assistant([ToolCallPart.make({ id: "call_pdf", name: "read", input: {} })]),
            Message.tool({
              id: "call_pdf",
              name: "read",
              resultType: "content",
              result: [
                { type: "text", text: "PDF read successfully" },
                {
                  type: "file",
                  mime: "application/pdf",
                  uri: "data:application/pdf;base64,JVBERi0=",
                  name: "report.pdf",
                },
              ],
            }),
          ],
        }),
      )
      expect(prepared.body.messages).toContainEqual({
        role: "tool",
        tool_call_id: "call_pdf",
        content: "PDF read successfully",
      })
      expect(prepared.body.messages.at(-1)).toEqual({
        role: "user",
        content: [
          { type: "file", file: { filename: "report.pdf", file_data: "data:application/pdf;base64,JVBERi0=" } },
        ],
      })
    }),
  )

  it.effect("requires inline data for PDF and audio files", () =>
    Effect.gen(function* () {
      for (const mediaType of ["application/pdf", "audio/wav"]) {
        const media = Media.url("https://example.com/file", { mediaType })
        const error = yield* compileRequest(
          ai.request({ model, messages: [Message.user(MediaPart.make(media))] }),
        ).pipe(Effect.flip)
        expect(error.message).toContain("OpenAI Chat requires inline media")
      }
    }),
  )

  it.effect("prepares raw and data URL image media as vision input", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user([
              { type: "media", media: Media.base64("AAECAw==", "image/png") },
              { type: "media", media: Media.fromDataUrl("data:image/jpeg;base64,/9j/") },
            ]),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: [
            { type: "image_url", image_url: { url: "data:image/png;base64,AAECAw==" } },
            { type: "image_url", image_url: { url: "data:image/jpeg;base64,/9j/" } },
          ],
        },
      ])
    }),
  )

  it.effect("omits reasoning-only and reasoning-plus-whitespace assistant messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Before."),
            Message.assistant([{ type: "reasoning", text: "hidden" }]),
            Message.assistant([
              { type: "reasoning", text: "still thinking" },
              { type: "text", text: " \n\t " },
            ]),
            Message.user("Retry."),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: "Before." },
        { role: "user", content: "Retry." },
      ])
    }),
  )

  it.effect("preserves normal assistant messages with reasoning alongside text or tool calls", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Start."),
            Message.assistant([
              { type: "reasoning", text: "plan" },
              { type: "text", text: "Hello" },
            ]),
            Message.assistant([
              { type: "reasoning", text: "check tool" },
              ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "status" } }),
            ]),
            Message.tool({ id: "call_1", name: "lookup", result: { ok: true } }),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: "Start." },
        { role: "assistant", content: "Hello", reasoning_content: "plan" },
        {
          role: "assistant",
          content: null,
          tool_calls: [
            {
              id: "call_1",
              type: "function",
              function: { name: "lookup", arguments: '{"query":"status"}' },
              extra_content: undefined,
            },
          ],
          reasoning_content: "check tool",
        },
        { role: "tool", tool_call_id: "call_1", content: '{"ok":true}' },
      ])
    }),
  )

  it.effect("parses text and usage stream fixtures", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({ role: "assistant", content: "Hello" }),
        deltaChunk({ content: "!" }),
        deltaChunk({}, "stop"),
        usageChunk({
          prompt_tokens: 5,
          completion_tokens: 2,
          total_tokens: 7,
          prompt_tokens_details: { cached_tokens: 1, cache_write_tokens: 2 },
          completion_tokens_details: { reasoning_tokens: 0 },
        }),
      )
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))
      const usage = new Usage({
        inputTokens: 5,
        outputTokens: 2,
        nonCachedInputTokens: 2,
        cacheReadInputTokens: 1,
        cacheWriteInputTokens: 2,
        reasoningTokens: 0,
        totalTokens: 7,
        native: {
          openai: {
            prompt_tokens: 5,
            completion_tokens: 2,
            total_tokens: 7,
            prompt_tokens_details: { cached_tokens: 1, cache_write_tokens: 2 },
            completion_tokens_details: { reasoning_tokens: 0 },
          },
        },
      })

      expect(response.text).toBe("Hello!")
      expect(response.events).toEqual([
        { type: "text-start", id: "text-0" },
        { type: "text-delta", id: "text-0", text: "Hello" },
        { type: "text-delta", id: "text-0", text: "!" },
        { type: "text-end", id: "text-0" },
        {
          type: "finish",
          reason: "stop",
          raw: "stop",
          usage,
        },
      ])
    }),
  )

  it.effect("closes open text before flushing tool calls at stream end", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({ role: "assistant", content: "Checking" }),
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_1", type: "function", function: { name: "lookup", arguments: "{}" } }],
        }),
        deltaChunk({}, "tool_calls"),
      )
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events.map((event) => event.type)).toEqual([
        "text-start",
        "text-delta",
        "tool-input-start",
        "tool-input-delta",
        "text-end",
        "tool-input-end",
        "tool-call",
        "finish",
      ])
    }),
  )

  it.effect("finishes at the done sentinel without waiting for response EOF", () =>
    Effect.gen(function* () {
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(
            new TextEncoder().encode(sseEvents(deltaChunk({ content: "Hello" }), deltaChunk({}, "stop"))),
          )
        },
      })
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(stream, {
            headers: { "content-type": "text/event-stream" },
          }),
        ),
      )

      expect(response.text).toBe("Hello")
      expect(response.events.at(-1)?.type).toBe("finish")
    }),
  )

  it.effect("keeps a streamed refusal as assistant text and finishes it as content-filter", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({ role: "assistant", refusal: "I can't" }),
              deltaChunk({ refusal: " help with that." }),
              deltaChunk({}, "stop"),
            ),
          ),
        ),
      )

      expect(response.text).toBe("I can't help with that.")
      // A structured refusal is not a complete answer, whatever finish_reason says.
      expect(response.finish).toEqual({ reason: "content-filter", raw: "refusal" })
      expect(response.message.content).toEqual([{ type: "text", text: "I can't help with that." }])

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([{ role: "assistant", content: "I can't help with that." }])
    }),
  )

  it.effect("orders metadata-only reasoning before refusal output", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_details: [] } }] },
              deltaChunk({ refusal: "I can't help with that." }),
              deltaChunk({}, "stop"),
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([
        { type: "reasoning", text: "", native: { openai: { reasoningDetails: [] } } },
        {
          type: "text",
          text: "I can't help with that.",
        },
      ])
    }),
  )

  it.effect("joins content and refusal deltas into ordinary assistant text", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({ refusal: "No." }),
              deltaChunk({ content: " Alternative." }),
              deltaChunk({ refusal: " Still no." }),
              deltaChunk({}, "stop"),
            ),
          ),
        ),
      )

      expect(response.text).toBe("No. Alternative. Still no.")
      expect(response.events.filter((event) => event.type === "text-start").map((event) => event.id)).toEqual([
        "text-0",
      ])
      expect(response.events.filter((event) => event.type === "text-end").map((event) => event.id)).toEqual(["text-0"])
    }),
  )

  it.effect("parses and replays OpenAI-compatible reasoning fields", () =>
    Effect.gen(function* () {
      const fields = ["reasoning_content", "reasoning", "reasoning_text"] as const
      for (const field of fields) {
        const response = yield* generateResponse(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { choices: [{ delta: { [field]: "thinking" } }] },
                { choices: [{ delta: { content: "Hello" } }] },
                { choices: [{ delta: {}, finish_reason: "stop" }] },
              ),
            ),
          ),
        )

        expect(response.reasoning).toBe("thinking")
        expect(response.text).toBe("Hello")
        expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
          openai: { reasoningField: field },
        })

        const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
        expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", [field]: "thinking" }])
      }
    }),
  )

  // A mid-session model switch can keep the same provider metadata key while the new model reads reasoning from a
  // declared field of its own; details replayed from the earlier model are refused by some endpoints.
  it.effect("does not replay reasoning details when the model declares another reasoning field", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.text", text: "thinking", signature: "signed", format: "anthropic-claude-v1", index: 0 },
      ]
      const replay = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, compatibility: { reasoningField: "reasoning_content" } }),
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "thinking",
                native: { openai: { reasoningField: "reasoning", reasoningDetails: details } },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_content: "thinking" }])
    }),
  )

  it.effect("keeps replayed reasoning details when the model declares reasoning_details", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.text", text: "thinking", signature: "signed", format: "anthropic-claude-v1", index: 0 },
      ]
      const replay = yield* compileRequest(
        ai.request({
          model: languageModel({ ...model, compatibility: { reasoningField: "reasoning_details" } }),
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "thinking",
                native: { openai: { reasoningField: "reasoning", reasoningDetails: details } },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_details: details }])
    }),
  )

  it.effect("keeps replayed reasoning details when the model declares no reasoning field", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.text", text: "thinking", signature: "signed", format: "anthropic-claude-v1", index: 0 },
      ]
      const replay = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "thinking",
                native: { openai: { reasoningField: "reasoning", reasoningDetails: details } },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(replay.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning: "thinking", reasoning_details: details },
      ])
    }),
  )

  it.effect("reports the cost the endpoint billed, which wins over the model's estimate", () =>
    Effect.gen(function* () {
      const priced = {
        ...request,
        model: languageModel({ ...model, cost: { text: { input: { price: 1 }, output: { price: 2 } } } }),
      }
      const cost = (billed: object) =>
        ai.generate(priced).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                deltaChunk({ content: "Hello" }, "stop"),
                usageChunk({ prompt_tokens: 5, completion_tokens: 2, ...billed }),
              ),
            ),
          ),
          Effect.map((response) => response.usage?.cost),
        )

      expect(yield* cost({ cost: 0, opencode: { allowance: 0.0042 } })).toEqual({ usd: 0, source: "provider" })
      expect(yield* cost({})).toEqual({ usd: 9 / 1_000_000, source: "estimate" })
    }),
  )

  it.effect("reads top-level reasoning tokens whether or not completion tokens include them", () =>
    Effect.gen(function* () {
      const generate = (usage: object) =>
        ai.generate(request).pipe(
          Effect.provide(fixedResponse(sseEvents(deltaChunk({ content: "Hi" }, "stop"), usageChunk(usage)))),
          Effect.map((response) => response.usage),
        )

      // Copilot's Gemini: total = prompt + completion + reasoning.
      expect(
        yield* generate({ prompt_tokens: 7, completion_tokens: 2, total_tokens: 62, reasoning_tokens: 53 }),
      ).toMatchObject({ outputTokens: 55, reasoningTokens: 53, totalTokens: 62 })
      // Copilot's Kimi: total = prompt + completion, which already includes reasoning.
      expect(
        yield* generate({ prompt_tokens: 96, completion_tokens: 50, total_tokens: 146, reasoning_tokens: 35 }),
      ).toMatchObject({ outputTokens: 50, reasoningTokens: 35, totalTokens: 146 })
    }),
  )

  it.effect("converts the GitHub Copilot billing beside usage to USD", () =>
    Effect.gen(function* () {
      const response = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(deltaChunk({ content: "Hello" }, "stop"), {
              ...usageChunk({ prompt_tokens: 5, completion_tokens: 2 }),
              copilot_usage: { total_nano_aiu: 4_473_525_000, token_details: [] },
            }),
          ),
        ),
      )

      expect(response.usage).toMatchObject({
        inputTokens: 5,
        outputTokens: 2,
        cost: { usd: 0.04473525, source: "provider" },
      })
    }),
  )

  it.effect("drops a malformed billed cost without failing the stream", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({ content: "Hello" }, "stop"),
              usageChunk({ prompt_tokens: 5, completion_tokens: 2, cost: -1, opencode: { allowance: "lots" } }),
            ),
          ),
        ),
      )

      expect(response.text).toBe("Hello")
      expect(response.usage).toMatchObject({ inputTokens: 5, outputTokens: 2 })
      expect(response.usage?.cost).toBeUndefined()
    }),
  )

  it.effect("uses the configured provider metadata namespace for reasoning and usage", () =>
    Effect.gen(function* () {
      const selected = languageModel({ ...model, api: model.api.with({ metadataKey: "vendor" }) })
      const details = [{ type: "reasoning.text", text: "thinking", signature: "signed" }]
      const response = yield* generateResponse({ ...request, model: selected }).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning: "thinking", reasoning_details: details } }] },
              deltaChunk({ content: "Hello" }),
              deltaChunk({}, "stop"),
              usageChunk({ prompt_tokens: 5, completion_tokens: 2, total_tokens: 7 }),
            ),
          ),
        ),
      )

      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        vendor: { reasoningField: "reasoning", reasoningDetails: details },
      })
      expect(response.usage?.native).toEqual({
        vendor: { prompt_tokens: 5, completion_tokens: 2, total_tokens: 7 },
      })

      const replay = yield* compileRequest(ai.request({ model: selected, messages: [response.message] }))
      expect(replay.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning: "thinking", reasoning_details: details },
      ])
    }),
  )

  it.effect("falls back to the selected provider for the metadata namespace", () =>
    Effect.gen(function* () {
      const selected = languageModel({
        id: "deepseek-chat",
        provider: "deepseek",
        api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("test") }),
      })
      const response = yield* generateResponse({ ...request, model: selected }).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({ reasoning_content: "thinking" }),
              deltaChunk({ content: "Hello" }),
              deltaChunk({}, "stop"),
              usageChunk({ prompt_tokens: 5, completion_tokens: 2, total_tokens: 7 }),
            ),
          ),
        ),
      )

      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        deepseek: { reasoningField: "reasoning_content" },
      })
      expect(response.usage?.native).toEqual({
        deepseek: { prompt_tokens: 5, completion_tokens: 2, total_tokens: 7 },
      })

      const replay = yield* compileRequest(ai.request({ model: selected, messages: [response.message] }))
      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_content: "thinking" }])
    }),
  )

  it.effect("parses and replays a configured custom reasoning field", () =>
    Effect.gen(function* () {
      const custom = languageModel({ ...model, compatibility: { reasoningField: "vendor_reasoning" } })
      const response = yield* generateResponse({ ...request, model: custom }).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { vendor_reasoning: "thinking" } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("thinking")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "vendor_reasoning" },
      })

      const replay = yield* compileRequest(ai.request({ model: custom, messages: [response.message] }))
      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", vendor_reasoning: "thinking" }])
    }),
  )

  it.effect("preserves and replays reasoning details alongside scalar reasoning", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.text", text: "thinking", format: "anthropic-claude-v1", index: 0 },
        { type: "reasoning.encrypted", data: "opaque", format: "anthropic-claude-v1", index: 1 },
      ]
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning: "thinking", reasoning_details: [details[0]] } }] },
              { choices: [{ delta: { reasoning_details: [details[1]] } }] },
              {
                choices: [
                  {
                    delta: {
                      tool_calls: [
                        { index: 0, id: "call_1", function: { name: "lookup", arguments: '{"query":"weather"}' } },
                      ],
                    },
                    finish_reason: "tool_calls",
                  },
                ],
              },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("thinking")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning", reasoningDetails: details },
      })

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages[0]).toEqual({
        role: "assistant",
        content: null,
        reasoning: "thinking",
        reasoning_details: details,
        tool_calls: [
          {
            id: "call_1",
            type: "function",
            function: { name: "lookup", arguments: '{"query":"weather"}' },
          },
        ],
      })
    }),
  )

  it.effect("does not duplicate streamed reasoning_content when a trailing reasoning.text detail repeats it", () =>
    Effect.gen(function* () {
      const details = [
        {
          type: "reasoning.text",
          text: "Think hard.",
          signature: "sig-abc",
          format: "anthropic-claude-v1",
          index: 0,
        },
      ]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_content: "Think " } }] },
              { choices: [{ delta: { reasoning_content: "hard." } }] },
              { choices: [{ delta: { reasoning_details: details } }] },
              { choices: [{ delta: { content: "Done" }, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("Think hard.")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning_content", reasoningDetails: details },
      })
    }),
  )

  for (const { scalars, expected } of [
    { scalars: ["Think ", "hard."], expected: "Think hard." },
    { scalars: ["Think ", "hard. Then", " act."], expected: "Think hard. Then act." },
    { scalars: ["Think ", "hard.", " Then act."], expected: "Think hard. Then act." },
    { scalars: ["Think ", "twice."], expected: "Think hard.Think twice." },
  ])
    it.effect(`does not duplicate detail text that later scalar reasoning repeats: ${scalars.join("|")}`, () =>
      Effect.gen(function* () {
        const details = [
          { type: "reasoning.summary", summary: "Think hard.", format: "openai-responses-v1", index: 0 },
          { type: "reasoning.encrypted", data: "opaque", format: "openai-responses-v1", index: 0 },
        ]
        const response = yield* generateResponse(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { choices: [{ delta: { reasoning_details: details } }] },
                ...scalars.map((text) => ({ choices: [{ delta: { reasoning_content: text } }] })),
                { choices: [{ delta: { content: "Done" }, finish_reason: "stop" }] },
              ),
            ),
          ),
        )

        expect(response.reasoning).toBe(expected)
        expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
          openai: { reasoningField: "reasoning_content", reasoningDetails: details },
        })
      }),
    )

  it.effect("uses reasoning details as display fallback without inventing a scalar replay field", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.summary", summary: "thinking", format: "openai-responses-v1", index: 0 },
        { type: "reasoning.encrypted", data: "opaque", format: "openai-responses-v1", index: 1 },
      ]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_details: [details[0]] } }] },
              { choices: [{ delta: { reasoning_details: [details[1]] } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("thinking")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningDetails: details },
      })

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_details: details }])
    }),
  )

  // Only recognized detail shapes are retained and replayed; echoing an
  // undocumented provider payload is what breaks follow-up requests.
  it.effect("drops unknown reasoning details while using scalar display text", () =>
    Effect.gen(function* () {
      const details = [{ type: "reasoning.future", format: "provider-v2", state: { opaque: true } }]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning: "thinking", reasoning_details: details } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("thinking")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning", reasoningDetails: [] },
      })

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning: "thinking", reasoning_details: [] },
      ])
    }),
  )

  // Kimi's coding endpoint streams the full thinking through `reasoning_content`
  // and a separate summary + encrypted blob through its own `reasoning_details`
  // dialect. The stream-only `index` must not be echoed back.
  it.effect("merges Kimi summary deltas by index and replays details without the streaming index", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_content: "Let me" } }] },
              { choices: [{ delta: { reasoning_content: " think" } }] },
              { choices: [{ delta: { reasoning_details: [{ index: 0, type: "summary", summary: "Plan" }] } }] },
              { choices: [{ delta: { reasoning_details: [{ index: 0, type: "summary", summary: " tools" }] } }] },
              { choices: [{ delta: { reasoning_details: [{ index: 1, type: "encrypted", encrypted: "opaque" }] } }] },
              {
                choices: [
                  {
                    delta: {
                      tool_calls: [
                        { index: 0, id: "call_1", type: "function", function: { name: "get_time", arguments: "{}" } },
                      ],
                    },
                  },
                ],
              },
              { choices: [{ delta: {}, finish_reason: "tool_calls" }] },
            ),
          ),
        ),
      )

      const stored = [
        { index: 0, type: "summary", summary: "Plan tools" },
        { index: 1, type: "encrypted", encrypted: "opaque" },
      ]
      expect(response.reasoning).toBe("Let me think")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning_content", reasoningDetails: stored },
      })

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages[0]).toEqual({
        role: "assistant",
        content: null,
        tool_calls: [{ id: "call_1", type: "function", function: { name: "get_time", arguments: "{}" } }],
        reasoning_content: "Let me think",
        reasoning_details: [
          { type: "summary", summary: "Plan tools" },
          { type: "encrypted", encrypted: "opaque" },
        ],
      })
    }),
  )

  it.effect("displays Kimi summaries and replays reasoning_content when no scalar reasoning streams", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_details: [{ index: 0, type: "summary", summary: "Plan" }] } }] },
              { choices: [{ delta: { reasoning_details: [{ index: 0, type: "summary", summary: " tools" }] } }] },
              { choices: [{ delta: { reasoning_details: [{ index: 1, type: "encrypted", encrypted: "opaque" }] } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("Plan tools")

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([
        {
          role: "assistant",
          content: "Hello",
          reasoning_content: "Plan tools",
          reasoning_details: [
            { type: "summary", summary: "Plan tools" },
            { type: "encrypted", encrypted: "opaque" },
          ],
        },
      ])
    }),
  )

  // Sessions persisted before the fix already hold Kimi details with `index`.
  it.effect("strips the streaming index from previously stored Kimi details", () =>
    Effect.gen(function* () {
      const replay = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "thinking",
                native: {
                  openai: {
                    reasoningField: "reasoning_content",
                    reasoningDetails: [
                      { index: 0, type: "summary", summary: "thinking" },
                      { index: 1, type: "encrypted", encrypted: "opaque" },
                    ],
                  },
                },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(replay.body.messages).toEqual([
        {
          role: "assistant",
          content: "Hello",
          reasoning_content: "thinking",
          reasoning_details: [
            { type: "summary", summary: "thinking" },
            { type: "encrypted", encrypted: "opaque" },
          ],
        },
      ])
    }),
  )

  it.effect("merges consecutive OpenRouter summary deltas and replays them unmodified", () =>
    Effect.gen(function* () {
      const merged = [
        { type: "reasoning.summary", summary: "Plan tools", format: "openai-responses-v1", index: 0 },
        { type: "reasoning.encrypted", data: "opaque", format: "openai-responses-v1", index: 0 },
      ]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                choices: [
                  {
                    delta: {
                      reasoning_details: [
                        { type: "reasoning.summary", summary: "Plan", format: "openai-responses-v1", index: 0 },
                      ],
                    },
                  },
                ],
              },
              {
                choices: [
                  {
                    delta: {
                      reasoning_details: [
                        { type: "reasoning.summary", summary: " tools", format: "openai-responses-v1", index: 0 },
                      ],
                    },
                  },
                ],
              },
              { choices: [{ delta: { reasoning_details: [merged[1]] } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("Plan tools")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningDetails: merged },
      })

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_details: merged }])
    }),
  )

  it.effect("uses scalar display text for signature-only reasoning details", () =>
    Effect.gen(function* () {
      const details = [{ type: "reasoning.text", signature: "signed", format: "provider-v2", index: 0 }]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning: "thinking", reasoning_details: details } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("thinking")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning", reasoningDetails: details },
      })
    }),
  )

  it.effect("preserves scalar reasoning after content starts in one lifecycle", () =>
    Effect.gen(function* () {
      const details = [{ type: "reasoning.text", text: "detail", format: "unknown", index: 0 }]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_details: details } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: { reasoning: "scalar" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("detailscalar")
      expect(response.events.filter((event) => event.type === "reasoning-start")).toHaveLength(1)
      expect(response.events.filter((event) => event.type === "reasoning-end")).toHaveLength(1)
      expect(response.message.content.filter((part) => part.type === "reasoning")).toHaveLength(1)
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning", reasoningDetails: details },
      })
    }),
  )

  it.effect("keeps one reasoning lifecycle across many content chunks", () =>
    Effect.gen(function* () {
      const details = [{ type: "reasoning.text", text: "thinking", format: "anthropic-claude-v1", index: 0 }]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning: "thinking", reasoning_details: details } }] },
              ...Array.from({ length: 25 }, (_, index) => deltaChunk({ content: `chunk-${index} ` })),
              deltaChunk({}, "stop"),
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("thinking")
      expect(response.text).toBe(Array.from({ length: 25 }, (_, index) => `chunk-${index} `).join(""))
      expect(response.events.filter((event) => event.type === "reasoning-start")).toHaveLength(1)
      expect(response.events.filter((event) => event.type === "reasoning-end")).toHaveLength(1)
      expect(response.message.content.filter((part) => part.type === "reasoning")).toHaveLength(1)
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning", reasoningDetails: details },
      })
    }),
  )

  it.effect("preserves an explicitly empty reasoning details array", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_details: [] } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("")
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningDetails: [] },
      })

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_details: [] }])
    }),
  )

  it.effect("attaches signature-only details that arrive after content", () =>
    Effect.gen(function* () {
      const details = [
        { type: "reasoning.text", text: "thinking", format: "anthropic-claude-v1", index: 0 },
        { type: "reasoning.text", signature: "signed", format: "anthropic-claude-v1", index: 0 },
      ]
      const merged = [
        {
          type: "reasoning.text",
          text: "thinking",
          signature: "signed",
          format: "anthropic-claude-v1",
          index: 0,
        },
      ]
      // Snapshot reasoning-end metadata as each event is published so the
      // assertion cannot pass through later mutation of a shared array.
      const publishedEndMetadata: unknown[] = []
      const response = yield* ai.stream(request).pipe(
        Stream.tap((event) =>
          Effect.sync(() => {
            if (event.type === "reasoning-end") publishedEndMetadata.push(decodeJson(encodeJson(event.native)))
          }),
        ),
        Stream.runCollect,
        Effect.map((events) => responseOf(events)!),
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning: "thinking", reasoning_details: [details[0]] } }] },
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: { reasoning_details: [details[1]] } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("thinking")
      expect(response.message.content.filter((part) => part.type === "reasoning")).toHaveLength(1)
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        openai: { reasoningField: "reasoning", reasoningDetails: merged },
      })
      expect(response.events.filter((event) => event.type === "reasoning-start")).toHaveLength(1)
      expect(response.events.filter((event) => event.type === "reasoning-delta")).toHaveLength(1)
      expect(response.events.filter((event) => event.type === "reasoning-end")).toHaveLength(1)
      expect(publishedEndMetadata).toEqual([{ openai: { reasoningField: "reasoning", reasoningDetails: merged } }])
      expect(response.events.findIndex((event) => event.type === "reasoning-start")).toBeLessThan(
        response.events.findIndex((event) => event.type === "text-start"),
      )
      // Reasoning stays open alongside text and closes once during finalization.
      expect(response.events.findIndex((event) => event.type === "reasoning-end")).toBeGreaterThan(
        response.events.findIndex((event) => event.type === "text-start"),
      )

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning: "thinking", reasoning_details: merged },
      ])
    }),
  )

  it.effect("preserves metadata-only reasoning arriving after the finish reason", () =>
    Effect.gen(function* () {
      const details = [{ type: "reasoning.encrypted", data: "opaque", format: "openai-responses-v1", index: 0 }]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { content: "Hello" } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
              { choices: [{ delta: { reasoning_details: details } }] },
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([
        { type: "text", text: "Hello" },
        { type: "reasoning", text: "", native: { openai: { reasoningDetails: details } } },
      ])
      expect(response.events.filter((event) => event.type === "reasoning-start")).toHaveLength(1)
      expect(response.events.filter((event) => event.type === "reasoning-end")).toHaveLength(1)

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([{ role: "assistant", content: "Hello", reasoning_details: details }])
    }),
  )

  it.effect("flushes details-only display reasoning when the stream ends", () =>
    Effect.gen(function* () {
      const details = [{ type: "reasoning.summary", summary: "summary", format: "openai-responses-v1", index: 0 }]
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { choices: [{ delta: { reasoning_details: details } }] },
              { choices: [{ delta: {}, finish_reason: "stop" }] },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("summary")
      expect(response.message.content).toEqual([
        { type: "reasoning", text: "summary", native: { openai: { reasoningDetails: details } } },
      ])
    }),
  )

  it.effect("replays details from multiple reasoning parts in order", () =>
    Effect.gen(function* () {
      const first = { type: "reasoning.text", text: "first", signature: "signed-0", index: 0 }
      const second = { type: "reasoning.text", text: "second", signature: "signed-1", index: 1 }
      const replay = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "first",
                native: { openai: { reasoningDetails: [first] } },
              },
              {
                type: "reasoning",
                text: "second",
                native: { openai: { reasoningField: "reasoning", reasoningDetails: [second] } },
              },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(replay.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning: "firstsecond", reasoning_details: [first, second] },
      ])
    }),
  )

  it.effect("retains scalar replay for mixed structured reasoning parts", () =>
    Effect.gen(function* () {
      const detail = { type: "reasoning.encrypted", data: "opaque", index: 0 }
      const replay = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              {
                type: "reasoning",
                text: "A",
                native: { openai: { reasoningDetails: [detail] } },
              },
              { type: "reasoning", text: "B" },
              { type: "text", text: "Hello" },
            ]),
          ],
        }),
      )

      expect(replay.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning_content: "AB", reasoning_details: [detail] },
      ])
    }),
  )

  it.effect("assembles streamed tool call input", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          role: "assistant",
          tool_calls: [{ index: 0, id: "call_1", function: { name: "lookup", arguments: '{"query"' } }],
        }),
        deltaChunk({ tool_calls: [{ index: 0, function: { arguments: ':"weather"}' } }] }),
        deltaChunk({}, "tool_calls"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events).toEqual([
        { type: "tool-input-start", id: "call_1", name: "lookup", native: undefined },
        { type: "tool-input-delta", id: "call_1", name: "lookup", text: '{"query"' },
        {
          type: "tool-input-delta",
          id: "call_1",
          name: "lookup",
          text: ':"weather"}',
        },
        { type: "tool-input-end", id: "call_1", name: "lookup", native: undefined },
        {
          type: "tool-call",
          id: "call_1",
          name: "lookup",
          input: { query: "weather" },
          providerExecuted: undefined,
          native: undefined,
        },
        { type: "finish", reason: "tool-calls", raw: "tool_calls", usage: undefined },
      ])
    }),
  )

  it.effect("preserves Gemini thought signatures on streamed parallel tool calls", () =>
    Effect.gen(function* () {
      // Gemini's OpenAI-compatible endpoint omits `index`, streams each call whole,
      // and signs only the first call of a parallel batch.
      const body = sseEvents(
        deltaChunk({
          role: "assistant",
          tool_calls: [
            {
              extra_content: { google: { thought_signature: "sig_1" } },
              id: "call_1",
              type: "function",
              function: { name: "lookup", arguments: '{"city":"Paris"}' },
            },
          ],
        }),
        deltaChunk({
          role: "assistant",
          tool_calls: [{ id: "call_2", type: "function", function: { name: "lookup", arguments: '{"city":"Tokyo"}' } }],
        }),
        deltaChunk({}, "stop"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events.filter((event) => event.type === "tool-call")).toEqual([
        {
          type: "tool-call",
          id: "call_1",
          name: "lookup",
          input: { city: "Paris" },
          providerExecuted: undefined,
          native: { openai: { extraContent: { google: { thought_signature: "sig_1" } } } },
        },
        {
          type: "tool-call",
          id: "call_2",
          name: "lookup",
          input: { city: "Tokyo" },
          providerExecuted: undefined,
          native: undefined,
        },
      ])
    }),
  )

  it.effect("keeps parallel calls apart when each new id reuses index 0 (#71658)", () =>
    Effect.gen(function* () {
      // Ollama streams every parallel call at index 0 with its own id; chunks without an id continue the newest.
      const body = sseEvents(
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_paris", function: { name: "lookup", arguments: '{"city":"Paris"}' } }],
        }),
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_london", function: { name: "lookup", arguments: '{"city":"' } }],
        }),
        deltaChunk({ tool_calls: [{ index: 0, function: { arguments: 'London"}' } }] }),
        deltaChunk({}, "tool_calls"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events.flatMap((event) => (event.type === "tool-call" ? [[event.id, event.input]] : []))).toEqual(
        [
          ["call_paris", { city: "Paris" }],
          ["call_london", { city: "London" }],
        ],
      )
    }),
  )

  it.effect("keeps extra content that arrives before the tool identity", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          tool_calls: [
            { index: 0, extra_content: { google: { thought_signature: "sig_1" } }, function: { arguments: "{" } },
          ],
        }),
        deltaChunk({ tool_calls: [{ index: 0, id: "call_1", function: { name: "lookup", arguments: "}" } }] }),
        deltaChunk({}, "tool_calls"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events.filter((event) => event.type === "tool-call").map((event) => event.native)).toEqual([
        { openai: { extraContent: { google: { thought_signature: "sig_1" } } } },
      ])
    }),
  )

  it.effect("does not finalize streamed tool calls when content is filtered", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_1", function: { name: "lookup", arguments: '{"query":"weather"' } }],
        }),
        deltaChunk({}, "content_filter"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events).toEqual([
        {
          type: "tool-input-start",
          id: "call_1",
          name: "lookup",
          providerExecuted: undefined,
          native: undefined,
        },
        {
          type: "tool-input-delta",
          id: "call_1",
          name: "lookup",
          text: '{"query":"weather"',
        },
        { type: "finish", reason: "content-filter", raw: "content_filter", usage: undefined },
      ])
      expect(response.toolCalls).toEqual([])

      const missingIdentity = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({ tool_calls: [{ index: 0, id: "call_2", function: { arguments: "{}" } }] }),
              deltaChunk({}, "content_filter"),
            ),
          ),
        ),
      )
      expect(missingIdentity.finish).toEqual({ reason: "content-filter", raw: "content_filter" })
      expect(missingIdentity.toolCalls).toEqual([])
    }),
  )

  it.effect("does not finalize streamed tool calls when output is truncated", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_1", function: { name: "lookup", arguments: '{"query":"weather"}' } }],
        }),
        deltaChunk({}, "length"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events).toEqual([
        {
          type: "tool-input-start",
          id: "call_1",
          name: "lookup",
          providerExecuted: undefined,
          native: undefined,
        },
        {
          type: "tool-input-delta",
          id: "call_1",
          name: "lookup",
          text: '{"query":"weather"}',
        },
        { type: "finish", reason: "length", raw: "length", usage: undefined },
      ])
      expect(response.toolCalls).toEqual([])

      const missingIdentity = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({ tool_calls: [{ index: 0, id: "call_2", function: { arguments: "{}" } }] }),
              deltaChunk({}, "length"),
            ),
          ),
        ),
      )
      expect(missingIdentity.finish).toEqual({ reason: "length", raw: "length" })
      expect(missingIdentity.toolCalls).toEqual([])
    }),
  )

  it.effect("maps unknown finish reasons to unknown and keeps the raw value", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(fixedResponse(sseEvents(deltaChunk({ content: "Hello" }), deltaChunk({}, "future_reason")))),
      )

      expect(response.text).toBe("Hello")
      expect(response.finish).toEqual({ reason: "unknown", raw: "future_reason" })
    }),
  )

  it.effect("ignores empty identity fields on later tool call deltas", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_1", function: { name: "lookup", arguments: "{" } }],
        }),
        deltaChunk({
          tool_calls: [{ index: 0, id: "", function: { name: "", arguments: '\"query\":\"weather\"}' } }],
        }),
        deltaChunk({}, "tool_calls"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.toolCalls).toMatchObject([{ id: "call_1", name: "lookup", input: { query: "weather" } }])
    }),
  )

  it.effect("buffers tool call deltas until the function name arrives", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_1", function: { arguments: "{" } }],
        }),
        deltaChunk({
          tool_calls: [{ index: 0, function: { name: "lookup", arguments: '\"query\":' } }],
        }),
        deltaChunk({ tool_calls: [{ index: 0, function: { arguments: '\"weather\"}' } }] }),
        deltaChunk({}, "tool_calls"),
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.toolCalls).toMatchObject([{ id: "call_1", name: "lookup", input: { query: "weather" } }])
    }),
  )

  it.effect("fails when a buffered tool call never receives a function name", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          tool_calls: [{ index: 0, id: "call_1", function: { arguments: "{}" } }],
        }),
        deltaChunk({}, "tool_calls"),
      )
      const error = yield* ai
        .generate({
          ...request,
          tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
        })
        .pipe(Effect.provide(fixedResponse(body)), Effect.flip)

      expect(error.message).toContain("OpenAI Chat tool call delta is missing id or name")
      expect(error.reason._tag).toBe("InvalidOutput")
      if (error.reason._tag !== "InvalidOutput") return
      expect(decodeJson(error.reason.body ?? "")).toMatchObject({
        choices: [{ finish_reason: "tool_calls" }],
      })
    }),
  )

  it.effect("finalizes a streamed tool call when the provider ends without a finish reason", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        deltaChunk({
          role: "assistant",
          tool_calls: [{ index: 0, id: "call_1", function: { name: "lookup", arguments: '{"query"' } }],
        }),
        deltaChunk({ tool_calls: [{ index: 0, function: { arguments: ':"weather"}' } }] }),
      )
      const input = {
        ...request,
        model: languageModel({ ...model, compatibility: { requireFinishReason: false } }),
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }
      const response = yield* generateResponse(input).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events).toEqual([
        { type: "tool-input-start", id: "call_1", name: "lookup", native: undefined },
        { type: "tool-input-delta", id: "call_1", name: "lookup", text: '{"query"' },
        {
          type: "tool-input-delta",
          id: "call_1",
          name: "lookup",
          text: ':"weather"}',
        },
        { type: "tool-input-end", id: "call_1", name: "lookup", native: undefined },
        {
          type: "tool-call",
          id: "call_1",
          name: "lookup",
          input: { query: "weather" },
          providerExecuted: undefined,
          native: undefined,
        },
        { type: "finish", reason: "tool-calls", usage: undefined },
      ])
    }),
  )

  it.effect("fails on malformed stream events", () =>
    Effect.gen(function* () {
      const body = sseEvents(deltaChunk({ content: 123 }))
      const error = yield* ai.generate(request).pipe(Effect.provide(fixedResponse(body)), Effect.flip)

      expect(error.message).toContain("Invalid openai/chat-completions stream event")
    }),
  )

  it.effect("surfaces transport errors that occur mid-stream", () =>
    Effect.gen(function* () {
      const layer = truncatedStream(
        [`data: ${JSON.stringify(deltaChunk({ role: "assistant", content: "Hello" }))}\n\n`],
        systemError("ECONNRESET", "socket closed unexpectedly"),
      )
      const events = yield* Ref.make<ReadonlyArray<StreamEvent>>([])
      const error = yield* ai.stream(request).pipe(
        Stream.tap((event) => Ref.update(events, (current) => [...current, event])),
        Stream.runDrain,
        Effect.provide(layer),
        Effect.flip,
      )

      expect((yield* Ref.get(events)).some((event) => event.type === "text-delta")).toBeTrue()
      expect(error.message).toBe("Connection lost while reading the response: ECONNRESET: socket closed unexpectedly")
      expect(error.reason).toMatchObject({
        _tag: "Network",
        transport: "http",
        operation: "read",
        code: "ECONNRESET",
        url: "https://api.openai.test/v1/chat/completions",
      })
    }),
  )

  it.effect("surfaces transport errors before the first stream frame", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(truncatedStream([], systemError("ECONNRESET", "socket closed before output"))),
          Effect.flip,
        )

      expect(error.message).toBe("Connection lost while reading the response: ECONNRESET: socket closed before output")
      expect(error.reason).toMatchObject({
        _tag: "Network",
        transport: "http",
        operation: "read",
        code: "ECONNRESET",
      })
    }),
  )

  it.effect("fails HTTP provider errors before stream parsing", () =>
    Effect.gen(function* () {
      const error = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse('{"error":{"message":"Bad request","type":"invalid_request_error"}}', {
            status: 400,
            headers: { "content-type": "application/json" },
          }),
        ),
        Effect.flip,
      )

      expect(error).toBeInstanceOf(AIError)
      expect(error).toMatchObject({ reason: { _tag: "InvalidRequest" }, message: "Bad request" })
    }),
  )

  it.effect("sends no default reasoning_effort to a bundled model whose catalog marks reasoning unsupported", () =>
    Effect.gen(function* () {
      const model = OpenAI.openai({ apiKey: "test" }).model("gpt-5-search-api")
      expect(model.capabilities?.reasoning?.supported).toBe(false)
      const prepared = yield* compileRequest(ai.request({ model, prompt: "Latest news?" }))
      expect(prepared.body).not.toHaveProperty("reasoning_effort")
    }),
  )

  it.effect("short-circuits the upstream stream when the consumer takes a prefix", () =>
    Effect.gen(function* () {
      // The body has more chunks than we'll consume. If `Stream.take(1)` did
      // not interrupt the upstream HTTP body the test would hang waiting for
      // the rest of the stream to drain.
      const body = sseEvents(
        deltaChunk({ role: "assistant", content: "Hello" }),
        deltaChunk({ content: " world" }),
        deltaChunk({}, "stop"),
      )

      const events = Array.from(
        yield* ai.stream(request).pipe(Stream.take(1), Stream.runCollect, Effect.provide(fixedResponse(body))),
      )
      expect(events.map((event) => event.type)).toEqual(["text-start"])
    }),
  )

  it.effect(
    "emits standalone system messages when capabilities.systemUpdates is true to preserve prompt-cache prefix",
    () =>
      Effect.gen(function* () {
        const deepseekModel = {
          ...model,
          capabilities: { ...model.capabilities, systemUpdates: true },
        }
        const step1 = yield* compileRequest(
          ai.request({
            model: deepseekModel,
            messages: [Message.user("Before.")],
          }),
        )
        const step2 = yield* compileRequest(
          ai.request({
            model: deepseekModel,
            messages: [Message.user("Before."), Message.system("New instructions."), Message.assistant("After.")],
          }),
        )

        // Message 0 stays byte-for-byte identical across steps instead of merging the update backwards into it.
        expect(step2.body.messages[0]).toEqual(step1.body.messages[0])
        expect(step2.body.messages).toEqual([
          { role: "user", content: "Before." },
          { role: "system", content: "New instructions." },
          { role: "assistant", content: "After." },
        ])
      }),
  )

  it.effect("defers mid-conversation system updates across pending tool calls", () =>
    Effect.gen(function* () {
      const deepseekModel: Model = {
        ...model,
        id: "deepseek-v4.1-flash",
        capabilities: { ...model.capabilities, systemUpdates: true },
      }
      const toolSeq = yield* compileRequest(
        ai.request({
          model: deepseekModel,
          messages: [
            Message.user("Check file"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "read", input: { path: "a.ts" } })]),
            Message.system("Background reminder."),
            Message.tool([{ id: "call_1", name: "read", result: { type: "text", value: "ok" } }]),
          ],
        }),
      )
      expect(toolSeq.body.messages.map((m) => m.role)).toEqual(["user", "assistant", "tool", "system"])
    }),
  )

  it.effect("does not finalize pending tool calls when finish_reason is unrecognized", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({
                tool_calls: [{ index: 0, id: "call_1", function: { name: "lookup", arguments: '{"q":"a"}' } }],
              }),
              deltaChunk({}, "paused"),
            ),
          ),
        ),
      )
      expect(response.toolCalls).toEqual([])
      expect(response.finish).toEqual({ reason: "unknown", raw: "paused" })

      const missingIdentity = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              deltaChunk({ tool_calls: [{ index: 0, id: "call_2", function: { arguments: "{}" } }] }),
              deltaChunk({}, "paused"),
            ),
          ),
        ),
      )
      expect(missingIdentity.toolCalls).toEqual([])
      expect(missingIdentity.finish).toEqual({ reason: "unknown", raw: "paused" })
    }),
  )
})

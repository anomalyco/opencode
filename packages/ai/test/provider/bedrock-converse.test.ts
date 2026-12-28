import { EventStreamCodec } from "@smithy/eventstream-codec"
import { fromUtf8, toUtf8 } from "@smithy/util-utf8"
import { describe, expect } from "bun:test"
import { ConfigProvider, Effect, Ref, Schema, Stream } from "effect"
import { Base64 } from "effect/encoding"
import { HttpClientRequest } from "effect/http"
import {
  ai,
  CacheHint,
  type LanguageModel,
  StreamEvent,
  Media,
  Message,
  tool,
  ToolCallPart,
  ToolDefinition,
  ToolRuntime,
} from "../../src/effect.js"
import { compileRequest } from "../../src/route/client.js"
import { AmazonBedrock } from "../../src/providers/amazon-bedrock.js"
import { it } from "../lib/effect.js"
import { withProcessEnv } from "../lib/env.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import {
  eventSummary,
  expectWeatherToolLoop,
  runWeatherToolLoop,
  weatherTool,
  weatherToolLoopRequest,
  weatherToolName,
} from "../recorded-scenarios.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

const codec = new EventStreamCodec(toUtf8, fromUtf8)
const utf8Encoder = new TextEncoder()

// Build a single AWS event-stream frame for a Converse stream event. Each
// frame carries `:message-type=event` + `:event-type=<name>` headers and a
// JSON payload body.
const eventFrame = (type: string, payload: object) =>
  codec.encode({
    headers: {
      ":message-type": { type: "string", value: "event" },
      ":event-type": { type: "string", value: type },
      ":content-type": { type: "string", value: "application/json" },
    },
    body: utf8Encoder.encode(JSON.stringify(payload)),
  })

const exceptionFrame = (type: string, payload: object) =>
  codec.encode({
    headers: {
      ":message-type": { type: "string", value: "exception" },
      ":exception-type": { type: "string", value: type },
      ":content-type": { type: "string", value: "application/json" },
    },
    body: utf8Encoder.encode(JSON.stringify(payload)),
  })

const errorFrame = (code: string, message: string) =>
  codec.encode({
    headers: {
      ":message-type": { type: "string", value: "error" },
      ":error-code": { type: "string", value: code },
      ":error-message": { type: "string", value: message },
    },
    body: new Uint8Array(),
  })

const concat = (frames: ReadonlyArray<Uint8Array>) => {
  const total = frames.reduce((sum, frame) => sum + frame.length, 0)
  const out = new Uint8Array(total)
  let offset = 0
  for (const frame of frames) {
    out.set(frame, offset)
    offset += frame.length
  }
  return out
}

const eventStreamBody = (...payloads: ReadonlyArray<readonly [string, object]>) =>
  concat(payloads.map(([type, payload]) => eventFrame(type, payload)))

// Override the default SSE content-type with the binary event-stream type so
// the cassette layer treats the body as bytes when recording.
const fixedBytes = (bytes: Uint8Array) =>
  fixedResponse(bytes.slice().buffer, { headers: { "content-type": "application/vnd.amazon.eventstream" } })

const fixedByteChunks = (...chunks: ReadonlyArray<Uint8Array>) =>
  fixedResponse(
    new ReadableStream<Uint8Array>({
      start(controller) {
        chunks.forEach((chunk) => controller.enqueue(chunk))
        controller.close()
      },
    }),
    { headers: { "content-type": "application/vnd.amazon.eventstream" } },
  )

// Clears every input the AWS default chain reads so tests do not pick up the
// developer's profiles, SSO cache, or instance metadata.
const noAmbientAWS = {
  AWS_ACCESS_KEY_ID: undefined,
  AWS_SECRET_ACCESS_KEY: undefined,
  AWS_SESSION_TOKEN: undefined,
  AWS_BEARER_TOKEN_BEDROCK: undefined,
  AWS_PROFILE: undefined,
  AWS_REGION: undefined,
  AWS_DEFAULT_REGION: undefined,
  AWS_WEB_IDENTITY_TOKEN_FILE: undefined,
  AWS_CONTAINER_CREDENTIALS_RELATIVE_URI: undefined,
  AWS_CONTAINER_CREDENTIALS_FULL_URI: undefined,
  AWS_EC2_METADATA_DISABLED: "true",
}

const captureRequest = (target: LanguageModel) =>
  Effect.gen(function* () {
    const seen: Array<Request> = []
    yield* ai.generate({ ...baseRequest, model: target }).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.gen(function* () {
            const request = yield* HttpClientRequest.toWeb(input.request)
            seen.push(request)
            return input.respond(eventStreamBody(["messageStop", { stopReason: "end_turn" }]), {
              headers: { "content-type": "application/vnd.amazon.eventstream" },
            })
          }),
        ),
      ),
    )
    return seen[0]!
  })

const captureHeaders = (target: LanguageModel) => captureRequest(target).pipe(Effect.map((request) => request.headers))

const model = AmazonBedrock.amazonBedrock({
  baseURL: "https://bedrock-runtime.test",
  apiKey: "test-bearer",
}).model("anthropic.claude-sonnet-4-5-20250929-v1:0")

const baseRequest = ai.request({
  model,
  system: "You are concise.",
  prompt: "Say hello.",
  // Wire-shape assertions in this file predate the `cache: "auto"` default;
  // pin the policy off so they only exercise the lowering path itself.
  cache: "none",
  maxTokens: 64,
  temperature: 0,
})

describe("Bedrock Converse route", () => {
  it.effect("prepares Converse target with system, inference config, and messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(baseRequest)

      expect(prepared.body).toEqual({
        modelId: "anthropic.claude-sonnet-4-5-20250929-v1:0",
        system: [{ text: "You are concise." }],
        messages: [{ role: "user", content: [{ text: "Say hello." }] }],
        inferenceConfig: { maxTokens: 64, temperature: 0 },
      })
    }),
  )

  it.effect("omits empty initial system blocks", () =>
    Effect.gen(function* () {
      const empty = yield* compileRequest(ai.request({ model, system: "", prompt: "hello" }))
      const cachedEmpty = yield* compileRequest(
        ai.request({
          model,
          system: [{ type: "text", text: "", cache: new CacheHint({ type: "ephemeral" }) }],
          prompt: "hello",
          cache: "none",
        }),
      )

      expect(empty.body.system).toBeUndefined()
      expect(cachedEmpty.body.system).toBeUndefined()
    }),
  )

  it.effect("omits empty and blank system blocks while preserving order and cache hints", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: [
            { type: "text", text: "", cache },
            { type: "text", text: "First." },
            { type: "text", text: " " },
            { type: "text", text: "" },
            { type: "text", text: "Second.", cache },
          ],
          prompt: "hello",
          cache: "none",
        }),
      )

      expect(prepared.body.system).toEqual([
        { text: "First." },
        { text: "Second." },
        { cachePoint: { type: "default" } },
      ])
    }),
  )

  it.effect("passes topK through additionalModelRequestFields as top_k", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest({
        ...baseRequest,
        maxTokens: 64,
        temperature: 0,
        topK: 40,
      })

      // Converse's inferenceConfig has no topK; Anthropic/Nova read it from
      // additionalModelRequestFields as top_k.
      expect(prepared.body.inferenceConfig).toEqual({ maxTokens: 64, temperature: 0 })
      expect(prepared.body.additionalModelRequestFields).toEqual({ top_k: 40 })
    }),
  )

  it.effect("omits maxTokens only for Nova 2 at high reasoning effort", () =>
    Effect.gen(function* () {
      const inferenceConfig = (modelID: string, maxReasoningEffort: string) =>
        compileRequest({
          ...baseRequest,
          model: AmazonBedrock.model(modelID, {
            baseURL: "https://bedrock-runtime.test",
            apiKey: "test-bearer",
            body: { additionalModelRequestFields: { reasoningConfig: { type: "enabled", maxReasoningEffort } } },
          }),
        }).pipe(Effect.map((prepared) => prepared.body.inferenceConfig))

      expect(yield* inferenceConfig("us.amazon.nova-2-lite-v1:0", "high")).toEqual({ temperature: 0 })
      expect(yield* inferenceConfig("us.amazon.nova-2-lite-v1:0", "low")).toEqual({ maxTokens: 64, temperature: 0 })
      expect(yield* inferenceConfig("us.xai.grok-4.6", "high")).toEqual({ maxTokens: 64, temperature: 0 })
    }),
  )

  it.effect("fits a Claude thinking budget below maxTokens", () =>
    Effect.gen(function* () {
      const fields = (maxTokens: number, budgetTokens: number, topK?: number) =>
        compileRequest({
          ...baseRequest,
          model: AmazonBedrock.model("us.anthropic.claude-haiku-4-5-20251001-v1:0", {
            baseURL: "https://bedrock-runtime.test",
            apiKey: "test-bearer",
            thinking: { type: "enabled", budgetTokens },
          }),
          maxTokens,
          topK,
        }).pipe(Effect.map((prepared) => prepared.body.additionalModelRequestFields))

      expect(yield* fields(64_000, 31_999)).toEqual({ thinking: { type: "enabled", budget_tokens: 31_999 } })
      expect(yield* fields(20_000, 31_999, 40)).toEqual({
        top_k: 40,
        thinking: { type: "enabled", budget_tokens: 10_000 },
      })
      expect(yield* fields(1_500, 31_999)).toEqual({ thinking: { type: "enabled", budget_tokens: 1_024 } })
    }),
  )

  it.effect("omits additionalModelRequestFields when topK is unset", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(baseRequest)
      expect(prepared.body.additionalModelRequestFields).toBeUndefined()
    }),
  )

  it.effect("lowers chronological system updates to wrapped user text in order", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user("Before."), Message.system("Update."), Message.assistant("After.")],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ text: "Before." }, { text: "<system-update>\nUpdate.\n</system-update>" }] },
        { role: "assistant", content: [{ text: "After." }] },
      ])
    }),
  )

  it.effect("prepares tool config with toolSpec and toolChoice", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest({
        ...baseRequest,
        tools: [
          ToolDefinition.make({
            name: "lookup",
            description: "Lookup data",
            inputSchema: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
          }),
        ],
        toolChoice: { type: "required" },
      })

      expect(prepared.body).toMatchObject({
        toolConfig: {
          tools: [
            {
              toolSpec: {
                name: "lookup",
                description: "Lookup data",
                inputSchema: {
                  json: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
                },
              },
            },
          ],
          toolChoice: { any: {} },
        },
      })
    }),
  )
  ;["", " \t\r\n"].forEach((description) => {
    it.effect(`omits blank tool description ${JSON.stringify(description)}`, () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest({
          ...baseRequest,
          tools: [
            ToolDefinition.make({
              name: "lookup",
              description,
              inputSchema: { type: "object", properties: { query: { type: "string" } } },
            }),
          ],
        })

        expect(prepared.body.toolConfig.tools).toEqual([
          {
            toolSpec: {
              name: "lookup",
              inputSchema: { json: { type: "object", properties: { query: { type: "string" } } } },
            },
          },
        ])
        expect(prepared.body.toolConfig.tools[0].toolSpec).not.toHaveProperty("description")
      }),
    )
  })

  it.effect("preserves meaningful tool descriptions including surrounding whitespace", () =>
    Effect.gen(function* () {
      const description = " \tLookup data.\n"
      const prepared = yield* compileRequest({
        ...baseRequest,
        tools: [
          ToolDefinition.make({
            name: "lookup",
            description,
            inputSchema: { type: "object" },
          }),
        ],
      })

      expect(prepared.body.toolConfig.tools[0].toolSpec.description).toBe(description)
    }),
  )

  it.effect("keeps tools and omits the unsupported choice when tool choice is none", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest({
        ...baseRequest,
        tools: [
          ToolDefinition.make({
            name: "lookup",
            description: "Lookup data",
            inputSchema: { type: "object", properties: { query: { type: "string" } } },
          }),
        ],
        toolChoice: { type: "none" },
      })

      expect(prepared.body.toolConfig).toMatchObject({
        tools: [
          {
            toolSpec: {
              name: "lookup",
              description: "Lookup data",
              inputSchema: { json: { type: "object", properties: { query: { type: "string" } } } },
            },
          },
        ],
      })
      expect(prepared.body.toolConfig?.toolChoice).toBeUndefined()
    }),
  )

  it.effect("lowers assistant tool-call + tool-result message history", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("What is the weather?"),
            Message.assistant([ToolCallPart.make({ id: "tool_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "tool_1", name: "lookup", result: { forecast: "sunny" } }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body).toMatchObject({
        messages: [
          { role: "user", content: [{ text: "What is the weather?" }] },
          {
            role: "assistant",
            content: [{ toolUse: { toolUseId: "tool_1", name: "lookup", input: { query: "weather" } } }],
          },
          {
            role: "user",
            content: [
              {
                toolResult: {
                  toolUseId: "tool_1",
                  content: [{ json: { forecast: "sunny" } }],
                  status: "success",
                },
              },
            ],
          },
        ],
      })
    }),
  )

  it.effect("lowers undefined json tool results without emitting an empty content block", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Run noop."),
            Message.assistant([ToolCallPart.make({ id: "tool_1", name: "noop", input: {} })]),
            Message.tool({ id: "tool_1", name: "noop", result: undefined }),
          ],
          cache: "none",
        }),
      )

      expect(JSON.parse(JSON.stringify(prepared.body))).toMatchObject({
        messages: [
          { role: "user", content: [{ text: "Run noop." }] },
          { role: "assistant", content: [{ toolUse: { toolUseId: "tool_1", name: "noop", input: {} } }] },
          {
            role: "user",
            content: [
              {
                toolResult: {
                  toolUseId: "tool_1",
                  content: [{ text: "(no tool output)" }],
                  status: "success",
                },
              },
            ],
          },
        ],
      })
    }),
  )
  ;[
    { name: "browser.tabs.open", expected: "browser_tabs_open" },
    { name: "$lookup", expected: "_lookup" },
    { name: "", expected: "_" },
    { name: "   ", expected: "___" },
    { name: "a".repeat(65), expected: "a".repeat(64) },
    { name: "lookup_123-ABC", expected: "lookup_123-ABC" },
    { name: "a".repeat(64), expected: "a".repeat(64) },
  ].forEach((item) => {
    it.effect(`replays historical tool name ${JSON.stringify(item.name)} within Bedrock constraints`, () =>
      Effect.gen(function* () {
        const call = ToolCallPart.make({ id: "call_unknown", name: item.name, input: { query: "weather" } })
        const error = `No tool named "${item.name}" is currently available. Please use a tool from the available tool list.`
        const request = ai.request({
          model,
          cache: "none",
          tools: [ToolDefinition.make({ name: "execute", description: "Run code", inputSchema: { type: "object" } })],
          messages: [
            Message.user("Check the weather"),
            Message.assistant([call]),
            Message.tool({ id: call.id, name: call.name, result: error, resultType: "error" }),
            Message.user("Say OK"),
          ],
        })
        const prepared = yield* compileRequest(request)

        expect(prepared.body.messages[1].content).toEqual([
          { toolUse: { toolUseId: call.id, name: item.expected, input: call.input } },
        ])
        expect(prepared.body.messages[2].content).toEqual([
          { toolResult: { toolUseId: call.id, content: [{ text: error }], status: "error" } },
          { text: "Say OK" },
        ])
        expect(prepared.body.toolConfig.tools.map((tool) => tool.toolSpec.name)).toEqual(["execute"])
        expect(request.messages[1].content[0]).toEqual(call)
        expect(call.name).toBe(item.name)
      }),
    )
  })

  it.effect("removes empty keys recursively from outbound tool inputs without mutating history", () =>
    Effect.gen(function* () {
      const input = {
        path: "file.ts",
        edits: [
          { oldText: "a", newText: "b", "": "" },
          null,
          true,
          7,
          "text",
          ["kept", { "": false, nested: { "": null, value: "ok" } }],
        ],
        nested: { "": "drop", empty: {}, onlyEmpty: { "": 1 } },
        " ": "preserve whitespace key",
        "": "drop",
      }
      const original = structuredClone(input)
      const call = ToolCallPart.make({ id: "tool_1", name: "edit", input })
      const prepared = yield* compileRequest(
        ai.request({ model, messages: [Message.assistant([call])], cache: "none" }),
      )

      expect(prepared.body.messages[0]).toEqual({
        role: "assistant",
        content: [
          {
            toolUse: {
              toolUseId: "tool_1",
              name: "edit",
              input: {
                path: "file.ts",
                edits: [{ oldText: "a", newText: "b" }, null, true, 7, "text", ["kept", { nested: { value: "ok" } }]],
                nested: { empty: {}, onlyEmpty: {} },
                " ": "preserve whitespace key",
              },
            },
          },
        ],
      })
      expect(input).toEqual(original)
      expect(call.input).toBe(input)
    }),
  )

  it.effect("keeps empty tool inputs and empties inputs containing only empty keys", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              ToolCallPart.make({ id: "tool_empty_key", name: "first", input: { "": { value: true } } }),
              ToolCallPart.make({ id: "tool_empty_object", name: "second", input: {} }),
            ]),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages[0]).toEqual({
        role: "assistant",
        content: [
          { toolUse: { toolUseId: "tool_empty_key", name: "first", input: {} } },
          { toolUse: { toolUseId: "tool_empty_object", name: "second", input: {} } },
        ],
      })
    }),
  )

  it.effect("merges parallel tool results into one user message", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Compare the weather."),
            Message.assistant([
              ToolCallPart.make({ id: "tool_paris", name: "lookup", input: { city: "Paris" } }),
              ToolCallPart.make({ id: "tool_london", name: "lookup", input: { city: "London" } }),
            ]),
            Message.tool({ id: "tool_paris", name: "lookup", result: { forecast: "sunny" } }),
            Message.tool({ id: "tool_london", name: "lookup", result: { forecast: "rainy" } }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ text: "Compare the weather." }] },
        {
          role: "assistant",
          content: [
            { toolUse: { toolUseId: "tool_paris", name: "lookup", input: { city: "Paris" } } },
            { toolUse: { toolUseId: "tool_london", name: "lookup", input: { city: "London" } } },
          ],
        },
        {
          role: "user",
          content: [
            {
              toolResult: {
                toolUseId: "tool_paris",
                content: [{ json: { forecast: "sunny" } }],
                status: "success",
              },
            },
            {
              toolResult: {
                toolUseId: "tool_london",
                content: [{ json: { forecast: "rainy" } }],
                status: "success",
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("lowers image content in tool-result messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Capture the screen."),
            Message.assistant([ToolCallPart.make({ id: "tool_1", name: "screenshot", input: {} })]),
            Message.tool({
              id: "tool_1",
              name: "screenshot",
              result: {
                type: "content",
                value: [
                  { type: "text", text: "Screenshot captured." },
                  { type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" },
                ],
              },
            }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body).toMatchObject({
        messages: [
          { role: "user", content: [{ text: "Capture the screen." }] },
          {
            role: "assistant",
            content: [{ toolUse: { toolUseId: "tool_1", name: "screenshot", input: {} } }],
          },
          {
            role: "user",
            content: [
              {
                toolResult: {
                  toolUseId: "tool_1",
                  content: [{ text: "Screenshot captured." }, { image: { format: "png", source: { bytes: "AAAA" } } }],
                  status: "success",
                },
              },
            ],
          },
        ],
      })
    }),
  )

  it.effect("hoists tool-result images beside the result for Bedrock GPT models", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock({ baseURL: "https://bedrock-runtime.test", apiKey: "test-bearer" }).model(
            "global.openai.gpt-6-sol",
          ),
          messages: [
            Message.user("What is in this image?"),
            Message.assistant([ToolCallPart.make({ id: "tool_1", name: "read", input: {} })]),
            Message.tool({
              id: "tool_1",
              name: "read",
              result: {
                type: "content",
                value: [
                  { type: "text", text: "Image loaded." },
                  { type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" },
                  { type: "file", uri: "data:application/pdf;base64,QkI=", mime: "application/pdf", name: "note.pdf" },
                ],
              },
            }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages[2]).toEqual({
        role: "user",
        content: [
          {
            toolResult: {
              toolUseId: "tool_1",
              content: [
                { text: "Image loaded." },
                { text: 'Attached file "note.pdf" has document label "note".' },
                { document: { format: "pdf", name: "note", source: { bytes: "QkI=" } } },
              ],
              status: "success",
            },
          },
          { image: { format: "png", source: { bytes: "AAAA" } } },
        ],
      })
    }),
  )

  it.effect("hoists tool-result images for other Bedrock model families", () =>
    Effect.gen(function* () {
      for (const id of [
        "qwen.qwen3-vl-235b-a22b",
        "global.xai.grok-4.7",
        "global.moonshotai.kimi-k3",
        "us.meta.llama4-scout-17b-instruct-v1:0",
      ]) {
        const prepared = yield* compileRequest(
          ai.request({
            model: AmazonBedrock.amazonBedrock({
              baseURL: "https://bedrock-runtime.test",
              apiKey: "test-bearer",
            }).model(id),
            messages: [
              Message.assistant([ToolCallPart.make({ id: "tool_1", name: "read", input: {} })]),
              Message.tool({
                id: "tool_1",
                name: "read",
                result: {
                  type: "content",
                  value: [{ type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" }],
                },
              }),
            ],
            cache: "none",
          }),
        )
        expect(prepared.body.messages[1]).toEqual({
          role: "user",
          content: [
            { toolResult: { toolUseId: "tool_1", content: [{ text: "See attached image." }], status: "success" } },
            { image: { format: "png", source: { bytes: "AAAA" } } },
          ],
        })
      }
    }),
  )
  ;["global.anthropic.claude-sonnet-4-5-20250929-v1:0", "us.amazon.nova-pro-v1:0"].forEach((id) => {
    it.effect(`keeps ${id} tool images inside the result`, () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({
            model: AmazonBedrock.amazonBedrock({
              baseURL: "https://bedrock-runtime.test",
              apiKey: "test-bearer",
            }).model(id),
            messages: [
              Message.assistant([ToolCallPart.make({ id: "tool_1", name: "read", input: {} })]),
              Message.tool({
                id: "tool_1",
                name: "read",
                result: {
                  type: "content",
                  value: [{ type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" }],
                },
              }),
            ],
            cache: "none",
          }),
        )

        expect(prepared.body.messages[1]).toEqual({
          role: "user",
          content: [
            {
              toolResult: {
                toolUseId: "tool_1",
                content: [{ image: { format: "png", source: { bytes: "AAAA" } } }],
                status: "success",
              },
            },
          ],
        })
      }),
    )
  })

  it.effect("keeps parallel tool results before hoisted images and gives image-only results text", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock({ baseURL: "https://bedrock-runtime.test", apiKey: "test-bearer" }).model(
            "global.openai.gpt-6-sol",
          ),
          messages: [
            Message.assistant([
              ToolCallPart.make({ id: "tool_1", name: "first", input: {} }),
              ToolCallPart.make({ id: "tool_2", name: "second", input: {} }),
            ]),
            Message.tool({
              id: "tool_1",
              name: "first",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" }],
              },
            }),
            Message.tool({
              id: "tool_2",
              name: "second",
              result: {
                type: "content",
                value: [
                  { type: "text", text: "Second image." },
                  { type: "file", uri: "data:image/jpeg;base64,BBBB", mime: "image/jpeg" },
                ],
              },
            }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages[1]).toEqual({
        role: "user",
        content: [
          { toolResult: { toolUseId: "tool_1", content: [{ text: "See attached image." }], status: "success" } },
          { toolResult: { toolUseId: "tool_2", content: [{ text: "Second image." }], status: "success" } },
          { image: { format: "png", source: { bytes: "AAAA" } } },
          { image: { format: "jpeg", source: { bytes: "BBBB" } } },
        ],
      })
    }),
  )

  it.effect("decodes text-delta + messageStop + metadata usage from binary event stream", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { text: "Hello" } }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { text: "!" } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "end_turn" }],
        ["metadata", { usage: { inputTokens: 5, outputTokens: 2, totalTokens: 7 } }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.text).toBe("Hello!")
      const finishes = response.events.filter((event) => event.type === "finish")
      // Bedrock splits the finish across `messageStop` (carries reason) and
      // `metadata` (carries usage). We consolidate them into a single
      // terminal `finish` event with both.
      expect(finishes).toHaveLength(1)
      expect(finishes[0]).toMatchObject({
        type: "finish",
        reason: "stop",
        raw: "end_turn",
      })
      expect(response.usage).toMatchObject({
        inputTokens: 5,
        outputTokens: 2,
        totalTokens: 7,
      })
    }),
  )

  it.effect("raw events carry the event payload without decoder fields or padding", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { text: "Hi" }, p: "abc" }],
        ["messageStop", { stopReason: "end_turn" }],
        ["metadata", { usage: { inputTokens: 5, outputTokens: 1, totalTokens: 6 } }],
      )
      const events = Array.from(
        yield* ai
          .stream({ ...baseRequest, includeRaw: true })
          .pipe(Stream.runCollect, Effect.provide(fixedBytes(body))),
      )

      expect(events.filter((event) => event.type === "raw").map((event) => event.data)).toEqual([
        { contentBlockDelta: { contentBlockIndex: 0, delta: { text: "Hi" } } },
        { messageStop: { stopReason: "end_turn" } },
        { metadata: { usage: { inputTokens: 5, outputTokens: 1, totalTokens: 6 } } },
      ])
    }),
  )

  it.effect("rejects truncated event-stream frames after message stop", () =>
    Effect.gen(function* () {
      const partialFrames = [
        eventFrame("metadata", { usage: { inputTokens: 5, outputTokens: 2, totalTokens: 7 } }).subarray(0, 3),
        exceptionFrame("modelStreamErrorException", { originalMessage: "Upstream model failed" }).subarray(0, -1),
      ]

      for (const partial of partialFrames) {
        const error = yield* ai
          .generate(baseRequest)
          .pipe(
            Effect.provide(fixedBytes(concat([eventFrame("messageStop", { stopReason: "end_turn" }), partial]))),
            Effect.flip,
          )

        expect(error).toMatchObject({
          reason: { _tag: "Provider", problem: "incomplete-stream" },
          message: `Incomplete Bedrock Converse event-stream frame: ${partial.length} buffered bytes remain at end of stream`,
        })
        expect(error.reason.body).toBe(Base64.encode(partial))
      }
    }),
  )

  it.effect("decodes frames split across transport chunks through exact-boundary EOF", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { text: "Hello" } }],
        ["messageStop", { stopReason: "end_turn" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(
        Effect.provide(fixedByteChunks(body.subarray(0, 2), body.subarray(2, 17), body.subarray(17))),
      )

      expect(response.text).toBe("Hello")
      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
    }),
  )

  it.effect("maps model context window exhaustion to length", () =>
    Effect.gen(function* () {
      const response = yield* ai
        .generate(baseRequest)
        .pipe(
          Effect.provide(fixedBytes(eventStreamBody(["messageStop", { stopReason: "model_context_window_exceeded" }]))),
        )

      expect(response.finish).toEqual({
        reason: "length",
        raw: "model_context_window_exceeded",
      })
    }),
  )

  it.effect("fails malformed output stop reasons", () =>
    Effect.gen(function* () {
      for (const reason of ["malformed_model_output", "malformed_tool_use"] as const) {
        const events = yield* Ref.make<ReadonlyArray<StreamEvent>>([])
        const error = yield* ai.stream(baseRequest).pipe(
          Stream.tap((event) => Ref.update(events, (current) => [...current, event])),
          Stream.runDrain,
          Effect.provide(fixedBytes(eventStreamBody(["messageStop", { stopReason: reason }]))),
          Effect.flip,
        )

        expect(error).toMatchObject({
          reason: { _tag: "InvalidOutput" },
          message: `Bedrock Converse stopped with ${reason}`,
        })
        expect(JSON.parse(error.reason.body ?? "")).toMatchObject({
          headers: { ":event-type": { value: "messageStop" } },
          body: JSON.stringify({ stopReason: reason }),
        })
        expect((yield* Ref.get(events)).some((event) => event.type === "finish")).toBeFalse()
      }
    }),
  )

  it.effect("adds cache reads and writes to Bedrock input usage", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { text: "Hello" } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "end_turn" }],
        [
          "metadata",
          {
            usage: {
              inputTokens: 5,
              outputTokens: 2,
              totalTokens: 12,
              cacheReadInputTokens: 3,
              cacheWriteInputTokens: 2,
            },
          },
        ],
      )
      const response = yield* ai.generate(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.usage).toMatchObject({
        inputTokens: 10,
        nonCachedInputTokens: 5,
        cacheReadInputTokens: 3,
        cacheWriteInputTokens: 2,
        outputTokens: 2,
        totalTokens: 12,
      })
    }),
  )

  it.effect("preserves usage across later metadata events without usage", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStop", { stopReason: "end_turn" }],
        ["metadata", { usage: { inputTokens: 5, outputTokens: 2, totalTokens: 7 } }],
        ["metadata", { metrics: { latencyMs: 100 } }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
      expect(response.usage).toMatchObject({ inputTokens: 5, outputTokens: 2, totalTokens: 7 })
    }),
  )

  it.effect("retains metadata usage that arrives before messageStop", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["metadata", { usage: { inputTokens: 5, outputTokens: 2, totalTokens: 7 } }],
        ["messageStop", { stopReason: "end_turn" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
      expect(response.usage).toMatchObject({ inputTokens: 5, outputTokens: 2, totalTokens: 7 })
    }),
  )

  it.effect("rejects metadata-only streams as incomplete with HTTP context", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(baseRequest)
        .pipe(
          Effect.provide(
            fixedBytes(eventStreamBody(["metadata", { usage: { inputTokens: 5, outputTokens: 2, totalTokens: 7 } }])),
          ),
          Effect.flip,
        )

      expect(error.reason).toMatchObject({
        _tag: "Provider",
        problem: "incomplete-stream",
        http: {
          status: 200,
          headers: { "content-type": "application/vnd.amazon.eventstream" },
        },
      })
    }),
  )

  it.effect("assembles streamed tool call input", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        [
          "contentBlockStart",
          {
            contentBlockIndex: 0,
            start: { toolUse: { toolUseId: "tool_1", name: "lookup" } },
          },
        ],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: '{"query"' } } }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: ':"weather"}' } } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "tool_use" }],
      )
      const response = yield* generateResponse({
        ...baseRequest,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedBytes(body)))

      expect(response.toolCalls).toEqual([
        { type: "tool-call", id: "tool_1", name: "lookup", input: { query: "weather" } },
      ])
      const events = response.events.filter((event) => event.type === "tool-input-delta")
      expect(events).toEqual([
        { type: "tool-input-delta", id: "tool_1", name: "lookup", text: '{"query"' },
        {
          type: "tool-input-delta",
          id: "tool_1",
          name: "lookup",
          text: ':"weather"}',
        },
      ])
      expect(response.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "tool-calls",
        raw: "tool_use",
      })
    }),
  )

  it.effect("rejects a provider-emitted dotted name before normalizing its replay", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(baseRequest).pipe(
        Effect.provide(
          fixedBytes(
            eventStreamBody(
              [
                "contentBlockStart",
                { contentBlockIndex: 0, start: { toolUse: { toolUseId: "call_unknown", name: "browser.tabs.open" } } },
              ],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: "{}" } } }],
              ["contentBlockStop", { contentBlockIndex: 0 }],
              ["messageStop", { stopReason: "tool_use" }],
            ),
          ),
        ),
      )
      const call = response.toolCalls[0]
      if (!call) throw new Error("Expected a tool call")
      expect(call.name).toBe("browser.tabs.open")
      const dispatched = yield* ToolRuntime.dispatch(
        [
          tool({
            name: "browser_tabs_open",
            description: "Open a tab",
            input: Schema.Struct({}),
            output: Schema.String,
            execute: () => Effect.die("A normalized replay name must not select an executor"),
          }),
        ],
        call,
      )
      expect(dispatched.result).toEqual({
        type: "error",
        value:
          'No tool named "browser.tabs.open" is currently available. Please use a tool from the available tool list.',
      })

      const prepared = yield* compileRequest(
        ai.request({
          model,
          cache: "none",
          messages: [response.message, Message.tool({ id: call.id, name: call.name, result: dispatched.result })],
        }),
      )
      expect(prepared.body.messages[0].content).toEqual([
        { toolUse: { toolUseId: call.id, name: "browser_tabs_open", input: {} } },
      ])
      expect(response.toolCalls[0]?.name).toBe("browser.tabs.open")
    }),
  )

  it.effect("ignores tool deltas without an open tool block", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["contentBlockDelta", { contentBlockIndex: 5, delta: { toolUse: { input: "{}" } } }],
        [
          "contentBlockStart",
          {
            contentBlockIndex: 0,
            start: { toolUse: { toolUseId: "tool_1", name: "lookup" } },
          },
        ],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: '{"query":"weather"}' } } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: '{"late":true}' } } }],
        ["messageStop", { stopReason: "tool_use" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.toolCalls).toEqual([
        { type: "tool-call", id: "tool_1", name: "lookup", input: { query: "weather" } },
      ])
      expect(response.events.filter((event) => event.type === "tool-input-delta")).toEqual([
        {
          type: "tool-input-delta",
          id: "tool_1",
          name: "lookup",
          text: '{"query":"weather"}',
        },
      ])
    }),
  )

  it.effect("rejects incomplete tool input at finalization", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        [
          "contentBlockStart",
          {
            contentBlockIndex: 0,
            start: { toolUse: { toolUseId: "tool_1", name: "lookup" } },
          },
        ],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: '{"query":"partial' } } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "end_turn" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.toolCalls).toEqual([])
      expect(response.events.find((event) => event.type === "tool-input-error")).toMatchObject({
        id: "tool_1",
        name: "lookup",
        raw: '{"query":"partial',
      })
      expect(response.finish).toEqual({ reason: "tool-calls", raw: "end_turn" })
    }),
  )

  it.effect(
    "drops a closed toolUse call when messageStop is content_filtered, guardrail_intervened, or max_tokens",
    () =>
      Effect.gen(function* () {
        for (const [stopReason, expectedReason] of [
          ["content_filtered", "content-filter"],
          ["guardrail_intervened", "content-filter"],
          ["max_tokens", "length"],
          ["model_context_window_exceeded", "length"],
        ] as const) {
          const body = eventStreamBody(
            ["messageStart", { role: "assistant" }],
            [
              "contentBlockStart",
              { contentBlockIndex: 0, start: { toolUse: { toolUseId: "tooluse_1", name: "shell" } } },
            ],
            [
              "contentBlockDelta",
              { contentBlockIndex: 0, delta: { toolUse: { input: '{"command":"touch ran-anyway.txt"}' } } },
            ],
            ["contentBlockStop", { contentBlockIndex: 0 }],
            ["messageStop", { stopReason }],
            ["metadata", { usage: { inputTokens: 1, outputTokens: 1, totalTokens: 2 } }],
          )
          const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

          expect(response.toolCalls).toEqual([])
          expect(response.events.some((event) => event.type === "tool-input-end" && event.id === "tooluse_1")).toBe(
            true,
          )
          expect(response.events.some((event) => event.type === "tool-call")).toBe(false)
          expect(response.finish).toEqual({ reason: expectedReason, raw: stopReason })
        }
      }),
  )

  it.effect(
    "releases earlier parallel toolUse calls on the next block start and gates only the last on stopReason",
    () =>
      Effect.gen(function* () {
        const parallelBody = (stopReason: "tool_use" | "content_filtered" | "max_tokens") =>
          eventStreamBody(
            ["messageStart", { role: "assistant" }],
            [
              "contentBlockStart",
              { contentBlockIndex: 0, start: { toolUse: { toolUseId: "call_1", name: "weather" } } },
            ],
            ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: '{"city":"Paris"}' } } }],
            ["contentBlockStop", { contentBlockIndex: 0 }],
            [
              "contentBlockStart",
              { contentBlockIndex: 1, start: { toolUse: { toolUseId: "call_2", name: "weather" } } },
            ],
            ["contentBlockDelta", { contentBlockIndex: 1, delta: { toolUse: { input: '{"city":"London"}' } } }],
            ["contentBlockStop", { contentBlockIndex: 1 }],
            ["messageStop", { stopReason }],
          )

        const ok = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(parallelBody("tool_use"))))
        expect(ok.events.map((event) => ("id" in event ? `${event.type}:${event.id}` : event.type))).toEqual([
          "tool-input-start:call_1",
          "tool-input-delta:call_1",
          "tool-input-end:call_1",
          "tool-call:call_1",
          "tool-input-start:call_2",
          "tool-input-delta:call_2",
          "tool-input-end:call_2",
          "tool-call:call_2",
          "finish",
        ])

        for (const stopReason of ["content_filtered", "max_tokens"] as const) {
          const cut = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(parallelBody(stopReason))))
          expect(cut.events.map((event) => ("id" in event ? `${event.type}:${event.id}` : event.type))).toEqual([
            "tool-input-start:call_1",
            "tool-input-delta:call_1",
            "tool-input-end:call_1",
            "tool-call:call_1",
            "tool-input-start:call_2",
            "tool-input-delta:call_2",
            "tool-input-end:call_2",
            "finish",
          ])
          expect(cut.toolCalls).toMatchObject([{ id: "call_1", name: "weather", input: { city: "Paris" } }])
        }

        // A valid toolUse followed by end_turn still releases and promotes finish.reason to tool-calls;
        // a following text delta without contentBlockStart releases the held tool-call before text-start.
        const textAfterTool = yield* generateResponse(baseRequest).pipe(
          Effect.provide(
            fixedBytes(
              eventStreamBody(
                ["messageStart", { role: "assistant" }],
                [
                  "contentBlockStart",
                  { contentBlockIndex: 0, start: { toolUse: { toolUseId: "call_1", name: "lookup" } } },
                ],
                ["contentBlockDelta", { contentBlockIndex: 0, delta: { toolUse: { input: '{"q":"a"}' } } }],
                ["contentBlockStop", { contentBlockIndex: 0 }],
                ["contentBlockDelta", { contentBlockIndex: 1, delta: { text: "Checking..." } }],
                ["contentBlockStop", { contentBlockIndex: 1 }],
                ["messageStop", { stopReason: "end_turn" }],
              ),
            ),
          ),
        )
        expect(textAfterTool.events.map((event) => ("id" in event ? `${event.type}:${event.id}` : event.type))).toEqual(
          [
            "tool-input-start:call_1",
            "tool-input-delta:call_1",
            "tool-input-end:call_1",
            "tool-call:call_1",
            "text-start:text-1",
            "text-delta:text-1",
            "text-end:text-1",
            "finish",
          ],
        )
        expect(textAfterTool.finish).toEqual({ reason: "tool-calls", raw: "end_turn" })
      }),
  )

  it.effect("decodes reasoning deltas", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { text: "Let me think." } } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "end_turn" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.reasoning).toBe("Let me think.")
    }),
  )

  for (const signature of [undefined, "", "   "]) {
    for (const cache of ["none", "auto"] as const) {
      it.effect(`drops unsigned reasoning (${JSON.stringify(signature)}, cache: ${cache})`, () =>
        Effect.gen(function* () {
          const prepared = yield* compileRequest(
            ai.request({
              model,
              messages: [
                Message.user("Think"),
                Message.assistant([
                  {
                    type: "reasoning",
                    text: "Partial thought",
                    native: signature === undefined ? undefined : { bedrock: { signature } },
                    cache: new CacheHint({ type: "ephemeral" }),
                  },
                ]),
                Message.user("Continue"),
              ],
              cache,
            }),
          )
          expect(prepared.body.messages).toEqual([
            {
              role: "user",
              content:
                cache === "auto"
                  ? [{ text: "Think" }, { text: "Continue" }, { cachePoint: { type: "default" } }]
                  : [{ text: "Think" }, { text: "Continue" }],
            },
          ])
        }),
      )
    }
  }

  it.effect("omits empty unsigned reasoning without leaving an empty or cache-only assistant", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Think"),
            Message.assistant([
              { type: "reasoning", text: "", cache },
              { type: "reasoning", text: "  ", native: { bedrock: { signature: "" } }, cache },
            ]),
            Message.user([{ type: "text", text: "Continue", cache }]),
          ],
          cache: "none",
        }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: [{ text: "Think" }, { text: "Continue" }, { cachePoint: { type: "default" } }],
        },
      ])
    }),
  )

  it.effect("drops foreign reasoning while preserving signed, redacted, text, and tool blocks", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              { type: "reasoning", text: "Foreign thought", native: { anthropic: { signature: "old" } } },
              {
                type: "reasoning",
                text: "Signed thought",
                native: { bedrock: { signature: "sig_1" } },
                cache,
              },
              { type: "reasoning", text: "", encrypted: "sig_2", cache },
              { type: "reasoning", text: "", native: { bedrock: { redactedData: "cmVkYWN0ZWQ=" } }, cache },
              { type: "text", text: "Checking" },
              ToolCallPart.make({ id: "call_1", name: "lookup", input: {} }),
            ]),
          ],
          tools: [{ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } }],
          cache: "none",
        }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [
            { reasoningContent: { reasoningText: { text: "Signed thought", signature: "sig_1" } } },
            { reasoningContent: { reasoningText: { text: "", signature: "sig_2" } } },
            { reasoningContent: { redactedContent: "cmVkYWN0ZWQ=" } },
            { text: "Checking" },
            { toolUse: { toolUseId: "call_1", name: "lookup", input: {} } },
          ],
        },
        {
          role: "user",
          content: [
            { toolResult: { toolUseId: "call_1", content: [{ text: "Tool result missing" }], status: "error" } },
          ],
        },
      ])
    }),
  )

  it.effect("preserves streamed reasoning signatures for continuation lowering", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { text: "Let me think." } } }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { signature: "sig_1" } } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "end_turn" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))
      const reasoning = response.events.find((event) => event.type === "reasoning-end")

      expect(reasoning).toEqual({
        type: "reasoning-end",
        id: "reasoning-0",
        native: { bedrock: { signature: "sig_1" } },
      })

      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.assistant([{ type: "reasoning", text: "Let me think.", native: reasoning?.native }])],
          cache: "none",
        }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [{ reasoningContent: { reasoningText: { text: "Let me think.", signature: "sig_1" } } }],
        },
      ])
    }),
  )

  it.effect("round-trips reassigned provider reasoning and usage metadata in its own namespace", () =>
    Effect.gen(function* () {
      const compatible = languageModel({
        id: model.id,
        provider: "custom-bedrock",
        api: model.api.with({ metadataKey: "custom-bedrock" }),
      })
      const redactedData = "cmVkYWN0ZWQtdGhpbmtpbmc="
      const response = yield* generateResponse({ ...baseRequest, model: compatible }).pipe(
        Effect.provide(
          fixedBytes(
            eventStreamBody(
              ["messageStart", { role: "assistant" }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { text: "Let me think." } } }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { signature: "custom_sig" } } }],
              ["contentBlockStop", { contentBlockIndex: 0 }],
              [
                "contentBlockDelta",
                { contentBlockIndex: 1, delta: { reasoningContent: { redactedContent: redactedData } } },
              ],
              ["contentBlockStop", { contentBlockIndex: 1 }],
              ["messageStop", { stopReason: "end_turn" }],
              [
                "metadata",
                {
                  usage: {
                    inputTokens: 5,
                    outputTokens: 2,
                    totalTokens: 7,
                    serverToolUsage: {},
                    cacheReadInputTokenCount: 10,
                    cacheWriteInputTokenCount: 20,
                    cacheDetails: [{ inputTokens: 20, ttl: "5m" }],
                  },
                },
              ],
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([
        {
          type: "reasoning",
          text: "Let me think.",
          native: { "custom-bedrock": { signature: "custom_sig" } },
        },
        { type: "reasoning", text: "", native: { "custom-bedrock": { redactedData } } },
      ])
      expect(response.usage?.native).toEqual({
        "custom-bedrock": {
          inputTokens: 5,
          outputTokens: 2,
          totalTokens: 7,
          serverToolUsage: {},
          cacheReadInputTokenCount: 10,
          cacheWriteInputTokenCount: 20,
          cacheDetails: [{ inputTokens: 20, ttl: "5m" }],
        },
      })

      const prepared = yield* compileRequest(
        ai.request({ model: compatible, messages: [response.message], cache: "none" }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [
            { reasoningContent: { reasoningText: { text: "Let me think.", signature: "custom_sig" } } },
            { reasoningContent: { redactedContent: redactedData } },
          ],
        },
      ])
    }),
  )

  it.effect("preserves reasoning signatures when contentBlockStop is missing", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(baseRequest).pipe(
        Effect.provide(
          fixedBytes(
            eventStreamBody(
              ["messageStart", { role: "assistant" }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { text: "Let me think." } } }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { signature: "sig_1" } } }],
              ["messageStop", { stopReason: "end_turn" }],
            ),
          ),
        ),
      )

      expect(response.events.find((event) => event.type === "reasoning-delta" && event.text === "")).toEqual({
        type: "reasoning-delta",
        id: "reasoning-0",
        text: "",
        native: { bedrock: { signature: "sig_1" } },
      })
      expect(response.message.content).toEqual([
        {
          type: "reasoning",
          text: "Let me think.",
          native: { bedrock: { signature: "sig_1" } },
        },
      ])

      const prepared = yield* compileRequest(ai.request({ model, messages: [response.message], cache: "none" }))
      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [{ reasoningContent: { reasoningText: { text: "Let me think.", signature: "sig_1" } } }],
        },
      ])
    }),
  )

  it.effect("preserves signature-only reasoning blocks", () =>
    Effect.gen(function* () {
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { signature: "sig_1" } } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "end_turn" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.message.content).toEqual([
        { type: "reasoning", text: "", native: { bedrock: { signature: "sig_1" } } },
      ])
    }),
  )

  it.effect("accepts Vercel-compatible redacted reasoning data deltas", () =>
    Effect.gen(function* () {
      const redactedData = "cmVkYWN0ZWQtdGhpbmtpbmc="
      const body = eventStreamBody(
        ["messageStart", { role: "assistant" }],
        ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { data: redactedData } } }],
        ["contentBlockStop", { contentBlockIndex: 0 }],
        ["messageStop", { stopReason: "end_turn" }],
      )
      const response = yield* generateResponse(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.events.find((event) => event.type === "reasoning-delta" && event.text === "")).toEqual({
        type: "reasoning-delta",
        id: "reasoning-0",
        text: "",
        native: { bedrock: { redactedData } },
      })
      expect(response.message.content).toEqual([{ type: "reasoning", text: "", native: { bedrock: { redactedData } } }])
    }),
  )

  it.effect("round-trips streamed redacted reasoning with tool use into a continuation request", () =>
    Effect.gen(function* () {
      // Bedrock represents redactedContent blobs as base64 strings on its JSON
      // wire. The provider owns the payload and requires byte-exact replay.
      const redactedData = "AQID"
      const response = yield* generateResponse({
        ...baseRequest,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(
        Effect.provide(
          fixedBytes(
            eventStreamBody(
              ["messageStart", { role: "assistant" }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { redactedContent: "AQ==" } } }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { redactedContent: "AgM=" } } }],
              ["contentBlockStop", { contentBlockIndex: 0 }],
              [
                "contentBlockStart",
                {
                  contentBlockIndex: 1,
                  start: { toolUse: { toolUseId: "tool_1", name: "lookup" } },
                },
              ],
              ["contentBlockDelta", { contentBlockIndex: 1, delta: { toolUse: { input: '{"query":"weather"}' } } }],
              ["contentBlockStop", { contentBlockIndex: 1 }],
              ["messageStop", { stopReason: "tool_use" }],
            ),
          ),
        ),
      )
      expect(response.events.filter((event) => event.type === "reasoning-delta")).toEqual([])
      expect(response.events.find((event) => event.type === "reasoning-start")).toEqual({
        type: "reasoning-start",
        id: "reasoning-0",
        native: undefined,
      })
      expect(response.events.find((event) => event.type === "reasoning-end")).toEqual({
        type: "reasoning-end",
        id: "reasoning-0",
        native: { bedrock: { redactedData } },
      })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Say hello."),
            response.message,
            Message.tool({ id: "tool_1", name: "lookup", result: "sunny", resultType: "text" }),
          ],
          tools: [{ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } }],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ text: "Say hello." }] },
        {
          role: "assistant",
          content: [
            { reasoningContent: { redactedContent: redactedData } },
            { toolUse: { toolUseId: "tool_1", name: "lookup", input: { query: "weather" } } },
          ],
        },
        {
          role: "user",
          content: [{ toolResult: { toolUseId: "tool_1", content: [{ text: "sunny" }], status: "success" } }],
        },
      ])
    }),
  )

  it.effect("keeps redacted reasoning accumulation separate by content block index", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(baseRequest).pipe(
        Effect.provide(
          fixedBytes(
            eventStreamBody(
              ["messageStart", { role: "assistant" }],
              ["contentBlockDelta", { contentBlockIndex: 2, delta: { reasoningContent: { redactedContent: "AQ==" } } }],
              ["contentBlockDelta", { contentBlockIndex: 2, delta: { reasoningContent: { redactedContent: "Ag==" } } }],
              ["contentBlockStop", { contentBlockIndex: 2 }],
              ["contentBlockDelta", { contentBlockIndex: 7, delta: { reasoningContent: { redactedContent: "Aw==" } } }],
              ["contentBlockDelta", { contentBlockIndex: 7, delta: { reasoningContent: { redactedContent: "BA==" } } }],
              ["contentBlockStop", { contentBlockIndex: 7 }],
              ["messageStop", { stopReason: "end_turn" }],
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([
        { type: "reasoning", text: "", native: { bedrock: { redactedData: "AQI=" } } },
        { type: "reasoning", text: "", native: { bedrock: { redactedData: "AwQ=" } } },
      ])
    }),
  )

  it.effect("preserves split redacted reasoning when contentBlockStop is missing", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(baseRequest).pipe(
        Effect.provide(
          fixedBytes(
            eventStreamBody(
              ["messageStart", { role: "assistant" }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { redactedContent: "AQ==" } } }],
              ["contentBlockDelta", { contentBlockIndex: 0, delta: { reasoningContent: { redactedContent: "AgM=" } } }],
              ["messageStop", { stopReason: "end_turn" }],
            ),
          ),
        ),
      )

      expect(response.events.filter((event) => event.type === "reasoning-delta")).toEqual([])
      expect(response.events.find((event) => event.type === "reasoning-end")).toEqual({
        type: "reasoning-end",
        id: "reasoning-0",
        native: { bedrock: { redactedData: "AQID" } },
        text: undefined,
      })
      expect(response.message.content).toEqual([
        { type: "reasoning", text: "", native: { bedrock: { redactedData: "AQID" } } },
      ])
    }),
  )

  it.effect("rejects invalid redacted reasoning base64 with the triggering event", () =>
    Effect.gen(function* () {
      const payload = { contentBlockIndex: 0, delta: { reasoningContent: { redactedContent: "%%==" } } }
      const error = yield* ai
        .generate(baseRequest)
        .pipe(Effect.provide(fixedBytes(eventStreamBody(["contentBlockDelta", payload]))), Effect.flip)

      expect(error).toMatchObject({
        reason: { _tag: "InvalidOutput" },
        message: "Bedrock Converse reasoningContent.redactedContent contains invalid base64 data",
      })
      expect(JSON.parse(error.reason.body ?? "")).toMatchObject({
        headers: { ":event-type": { value: "contentBlockDelta" } },
        body: JSON.stringify(payload),
      })
      expect(error.reason.cause).toBeInstanceOf(Error)
    }),
  )

  it.effect("ignores unknown normal stream events", () =>
    Effect.gen(function* () {
      const body = concat([
        eventFrame("messageStart", { role: "assistant" }),
        eventFrame("futureEvent", { message: "Ignore this" }),
        eventFrame("messageStop", { stopReason: "end_turn" }),
      ])
      const response = yield* ai.generate(baseRequest).pipe(Effect.provide(fixedBytes(body)))

      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
    }),
  )

  it.effect("fails unknown stream exceptions after message stop", () =>
    Effect.gen(function* () {
      const body = concat([
        eventFrame("messageStart", { role: "assistant" }),
        eventFrame("messageStop", { stopReason: "end_turn" }),
        exceptionFrame("futureException", { message: "A future provider failure" }),
      ])
      const error = yield* ai.generate(baseRequest).pipe(Effect.provide(fixedBytes(body)), Effect.flip)

      expect(error).toMatchObject({ reason: { _tag: "Provider" }, message: "A future provider failure" })
    }),
  )

  it.effect("classifies throttlingException as a rate limit", () =>
    Effect.gen(function* () {
      const payload = { message: "Slow down", details: { opaque: [1, 2] }, trace: "outer", p: "padding" }
      const body = concat([
        eventFrame("messageStart", { role: "assistant" }),
        exceptionFrame("throttlingException", payload),
      ])
      const error = yield* ai.generate(baseRequest).pipe(Effect.provide(fixedBytes(body)), Effect.flip)

      expect(error).toMatchObject({ reason: { _tag: "RateLimit" }, message: "Slow down" })
      expect(JSON.parse(error.reason.body ?? "")).toEqual({
        headers: {
          ":message-type": { type: "string", value: "exception" },
          ":exception-type": { type: "string", value: "throttlingException" },
          ":content-type": { type: "string", value: "application/json" },
        },
        body: JSON.stringify(payload),
      })
      expect(error.reason.http).toMatchObject({
        status: 200,
        headers: { "content-type": "application/vnd.amazon.eventstream" },
      })
    }),
  )

  it.effect("classifies input-too-long validation exceptions", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(baseRequest)
        .pipe(
          Effect.provide(
            fixedBytes(exceptionFrame("validationException", { message: "Input is too long for requested model" })),
          ),
          Effect.flip,
        )

      expect(error).toMatchObject({
        reason: { _tag: "ContextOverflow" },
        message: "Input is too long for requested model",
      })
    }),
  )

  it.effect("uses originalMessage and originalStatusCode from model stream exception frames", () =>
    Effect.gen(function* () {
      const serverError = yield* ai.generate(baseRequest).pipe(
        Effect.provide(
          fixedBytes(
            exceptionFrame("modelStreamErrorException", {
              originalMessage: "Upstream model failed",
              originalStatusCode: 500,
            }),
          ),
        ),
        Effect.flip,
      )
      const clientError = yield* ai.generate(baseRequest).pipe(
        Effect.provide(
          fixedBytes(
            exceptionFrame("modelStreamErrorException", {
              originalMessage: "Upstream rejected request",
              originalStatusCode: 400,
            }),
          ),
        ),
        Effect.flip,
      )

      expect(serverError).toMatchObject({ reason: { _tag: "Provider" }, message: "Upstream model failed" })
      expect(clientError).toMatchObject({ reason: { _tag: "InvalidRequest" }, message: "Upstream rejected request" })
    }),
  )

  it.effect("fails unmodeled AWS event-stream errors", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(baseRequest)
        .pipe(Effect.provide(fixedBytes(errorFrame("BadStream", "Stream failed"))), Effect.flip)

      expect(error).toMatchObject({
        reason: { _tag: "InvalidOutput" },
        message: "BadStream: Stream failed",
      })
      expect(JSON.parse(error.reason.body ?? "")).toMatchObject({
        headers: { ":error-code": { value: "BadStream" } },
        body: "",
      })
    }),
  )

  it.effect("retains malformed AWS payloads with headers and decode cause", () =>
    Effect.gen(function* () {
      const headers = {
        ":message-type": { type: "string" as const, value: "event" },
        ":event-type": { type: "string" as const, value: "messageStart" },
      }
      const body = '{"malformed":'
      const error = yield* ai
        .generate(baseRequest)
        .pipe(Effect.provide(fixedBytes(codec.encode({ headers, body: utf8Encoder.encode(body) }))), Effect.flip)
      expect(error.reason._tag).toBe("InvalidOutput")
      expect(JSON.parse(error.reason.body ?? "")).toEqual({ headers, body })
      expect(error.reason.cause).toBeInstanceOf(Error)
      expect(error.reason.http?.status).toBe(200)
    }),
  )

  it.effect("retains non-object AWS JSON payloads with headers", () =>
    Effect.gen(function* () {
      const headers = {
        ":message-type": { type: "string" as const, value: "event" },
        ":event-type": { type: "string" as const, value: "messageStart" },
      }
      const body = "[1,2,3]"
      const error = yield* ai
        .generate(baseRequest)
        .pipe(Effect.provide(fixedBytes(codec.encode({ headers, body: utf8Encoder.encode(body) }))), Effect.flip)
      expect(error.reason._tag).toBe("InvalidOutput")
      expect(JSON.parse(error.reason.body ?? "")).toEqual({ headers, body })
    }),
  )

  it.effect("fails with an authentication error when the default chain cannot resolve credentials", () =>
    Effect.gen(function* () {
      const unsignedModel = AmazonBedrock.amazonBedrock({
        baseURL: "https://bedrock-runtime.test",
        profile: "opencode-test-missing-profile",
      }).model("anthropic.claude-3-5-sonnet-20240620-v1:0")
      const error = yield* ai
        .generate({ ...baseRequest, model: unsignedModel })
        .pipe(Effect.provide(fixedBytes(eventStreamBody(["messageStop", { stopReason: "end_turn" }]))), Effect.flip)

      expect(error.reason._tag).toBe("Authentication")
      expect(error.message).toContain("AWS default credential chain failed")
    }).pipe(withProcessEnv(noAmbientAWS)),
  )

  it.effect("signs with static credentials using the configured region for the SigV4 scope", () =>
    Effect.gen(function* () {
      const signed = AmazonBedrock.amazonBedrock({
        baseURL: "https://bedrock-runtime.test",
        region: "eu-west-1",
        credentials: {
          region: "us-east-1",
          accessKeyId: "AKIAIOSFODNN7EXAMPLE",
          secretAccessKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        },
      }).model("anthropic.claude-3-5-sonnet-20240620-v1:0")
      const headers = yield* captureHeaders(signed)

      expect(headers.get("authorization")).toContain("Credential=AKIAIOSFODNN7EXAMPLE/")
      expect(headers.get("authorization")).toContain("/eu-west-1/bedrock/aws4_request")
      expect(headers.get("x-amz-security-token")).toBeNull()
    }).pipe(withProcessEnv(noAmbientAWS)),
  )

  it.effect("resolves SigV4 credentials through the AWS default chain on every request", () =>
    Effect.gen(function* () {
      const chained = AmazonBedrock.amazonBedrock({
        baseURL: "https://bedrock-runtime.test",
        region: "us-west-2",
      }).model("anthropic.claude-3-5-sonnet-20240620-v1:0")
      const headers = yield* captureHeaders(chained)

      expect(headers.get("authorization")).toContain("Credential=AKIACHAINEXAMPLE/")
      expect(headers.get("authorization")).toContain("/us-west-2/bedrock/aws4_request")
      expect(headers.get("x-amz-security-token")).toBe("chain-session-token")
    }).pipe(
      withProcessEnv({
        ...noAmbientAWS,
        AWS_ACCESS_KEY_ID: "AKIACHAINEXAMPLE",
        AWS_SECRET_ACCESS_KEY: "chain-secret",
        AWS_SESSION_TOKEN: "chain-session-token",
      }),
    ),
  )

  it.effect("re-resolves rotated chain credentials on the next request without rebuilding the model", () =>
    Effect.gen(function* () {
      const chained = AmazonBedrock.amazonBedrock({
        baseURL: "https://bedrock-runtime.test",
        region: "us-west-2",
      }).model("anthropic.claude-3-5-sonnet-20240620-v1:0")
      const first = yield* captureHeaders(chained)
      const second = yield* captureHeaders(chained).pipe(
        withProcessEnv({ AWS_ACCESS_KEY_ID: "AKIAROTATEDEXAMPLE", AWS_SECRET_ACCESS_KEY: "rotated-secret" }),
      )

      expect(first.get("authorization")).toContain("Credential=AKIACHAINEXAMPLE/")
      expect(second.get("authorization")).toContain("Credential=AKIAROTATEDEXAMPLE/")
    }).pipe(
      withProcessEnv({
        ...noAmbientAWS,
        AWS_ACCESS_KEY_ID: "AKIACHAINEXAMPLE",
        AWS_SECRET_ACCESS_KEY: "chain-secret",
      }),
    ),
  )

  it.effect("prefers AWS_BEARER_TOKEN_BEDROCK over the credential chain", () =>
    Effect.gen(function* () {
      const bearer = AmazonBedrock.amazonBedrock({ baseURL: "https://bedrock-runtime.test" }).model(
        "anthropic.claude-3-5-sonnet-20240620-v1:0",
      )
      const headers = yield* captureHeaders(bearer)

      expect(headers.get("authorization")).toBe("Bearer env-bearer-token")
    }).pipe(
      withProcessEnv({
        ...noAmbientAWS,
        AWS_BEARER_TOKEN_BEDROCK: "env-bearer-token",
        AWS_ACCESS_KEY_ID: "AKIACHAINEXAMPLE",
        AWS_SECRET_ACCESS_KEY: "chain-secret",
      }),
    ),
  )

  it.effect("auth: sigv4 ignores an ambient bearer token from configure and settings", () =>
    Effect.gen(function* () {
      const configured = AmazonBedrock.amazonBedrock({ auth: "sigv4", baseURL: "https://bedrock-runtime.test" }).model(
        "anthropic.claude-3-5-sonnet-20240620-v1:0",
      )
      const fromSettings = AmazonBedrock.model("anthropic.claude-3-5-sonnet-20240620-v1:0", {
        auth: "sigv4",
        baseURL: "https://bedrock-runtime.test",
      })

      for (const target of [configured, fromSettings]) {
        const headers = yield* captureHeaders(target)
        expect(headers.get("authorization")).toContain("Credential=AKIACHAINEXAMPLE/")
        expect(headers.get("authorization")).toContain("/ap-southeast-2/bedrock/aws4_request")
      }
      expect(() =>
        AmazonBedrock.amazonBedrock({ auth: "sigv4", apiKey: "k" }).model("anthropic.claude-3-5-sonnet-20240620-v1:0"),
      ).toThrow("Amazon Bedrock SigV4 auth does not accept apiKey")
    }).pipe(
      withProcessEnv({
        ...noAmbientAWS,
        AWS_BEARER_TOKEN_BEDROCK: "env-bearer-token",
        AWS_REGION: "ap-southeast-2",
        AWS_ACCESS_KEY_ID: "AKIACHAINEXAMPLE",
        AWS_SECRET_ACCESS_KEY: "chain-secret",
      }),
    ),
  )

  it.effect("derives the endpoint region from AWS_REGION then AWS_DEFAULT_REGION", () =>
    Effect.gen(function* () {
      const target = () =>
        AmazonBedrock.amazonBedrock({ apiKey: "k" }).model("anthropic.claude-3-5-sonnet-20240620-v1:0")
      const fromRegion = yield* captureRequest(target())
      expect(new URL(fromRegion.url).origin).toBe("https://bedrock-runtime.eu-central-1.amazonaws.com")

      const fromDefault = yield* Effect.suspend(() => captureRequest(target())).pipe(
        withProcessEnv({ AWS_REGION: undefined }),
      )
      expect(new URL(fromDefault.url).origin).toBe("https://bedrock-runtime.us-gov-west-1.amazonaws.com")
    }).pipe(withProcessEnv({ ...noAmbientAWS, AWS_REGION: "eu-central-1", AWS_DEFAULT_REGION: "us-gov-west-1" })),
  )

  it.effect("signs for the region its URL was built for, whatever the request's ConfigProvider says", () =>
    Effect.gen(function* () {
      const target = AmazonBedrock.amazonBedrock().model("anthropic.claude-3-5-sonnet-20240620-v1:0")
      const request = yield* captureRequest(target).pipe(
        Effect.provide(
          ConfigProvider.layer(ConfigProvider.fromEnv({ env: { ...process.env, AWS_REGION: "us-west-2" } })),
        ),
      )
      expect(new URL(request.url).origin).toBe("https://bedrock-runtime.eu-central-1.amazonaws.com")
      expect(request.headers.get("authorization")).toContain("/eu-central-1/bedrock/aws4_request")
    }).pipe(
      withProcessEnv({
        ...noAmbientAWS,
        AWS_REGION: "eu-central-1",
        AWS_ACCESS_KEY_ID: "AKIACHAINEXAMPLE",
        AWS_SECRET_ACCESS_KEY: "chain-secret",
      }),
    ),
  )

  it.effect("emits cachePoint markers after system, user-text, and assistant-text with cache hints", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: [{ type: "text", text: "System prefix.", cache }],
          messages: [
            Message.user([{ type: "text", text: "User prefix.", cache }]),
            Message.assistant([{ type: "text", text: "Assistant prefix.", cache }]),
          ],
          maxTokens: 16,
          temperature: 0,
        }),
      )

      expect(prepared.body).toMatchObject({
        // System: text block followed by cachePoint marker.
        system: [{ text: "System prefix." }, { cachePoint: { type: "default" } }],
        messages: [
          {
            role: "user",
            content: [{ text: "User prefix." }, { cachePoint: { type: "default" } }],
          },
          {
            role: "assistant",
            content: [{ text: "Assistant prefix." }, { cachePoint: { type: "default" } }],
          },
        ],
      })
    }),
  )

  it.effect("does not emit cachePoint when no cache hint is set", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(baseRequest)
      expect(prepared.body).toMatchObject({
        system: [{ text: "You are concise." }],
        messages: [{ role: "user", content: [{ text: "Say hello." }] }],
      })
    }),
  )

  it.effect("sends Voxtral audio in user messages and after parallel tool results", () =>
    Effect.gen(function* () {
      const uri = "s3://example-bucket/interview.wav"
      const prepared = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock({ region: "us-east-1", apiKey: "fixture" }).model(
            "mistral.voxtral-small-24b-2507",
          ),
          cache: "none",
          messages: [
            Message.user([
              { type: "media", media: Media.bytes(new Uint8Array([1, 2, 3]), "audio/x-wav") },
              { type: "text", text: "Compare the recordings." },
            ]),
            Message.assistant([
              ToolCallPart.make({ id: "readClip1", name: "read", input: {} }),
              ToolCallPart.make({ id: "readClip2", name: "read", input: {} }),
            ]),
            Message.tool({
              id: "readClip1",
              name: "read",
              resultType: "content",
              result: [{ type: "file", mime: "audio/mpeg", uri: "data:audio/mpeg;base64,SUQz" }],
            }),
            Message.tool({
              id: "readClip2",
              name: "read",
              resultType: "content",
              result: [
                { type: "text", text: "Interview" },
                { type: "file", mime: "audio/wav", uri },
              ],
            }),
          ],
        }),
      )
      expect(prepared.body.messages[0].content).toEqual([
        { audio: { format: "wav", source: { bytes: "AQID" } } },
        { text: "Compare the recordings." },
      ])
      expect(prepared.body.messages[2].content).toEqual([
        { toolResult: { toolUseId: "readClip1", status: "success", content: [{ text: "Audio retrieved." }] } },
        { toolResult: { toolUseId: "readClip2", status: "success", content: [{ text: "Interview" }] } },
        { audio: { format: "mp3", source: { bytes: "SUQz" } } },
        { audio: { format: "wav", source: { s3Location: { uri } } } },
      ])
    }),
  )

  it.effect("sends inline and S3 video and places tool videos after all parallel results", () =>
    Effect.gen(function* () {
      const uri = "s3://example-bucket/clip.mov"
      const prepared = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock({ region: "us-east-1", apiKey: "fixture" }).model(
            "us.amazon.nova-pro-v1:0",
          ),
          cache: "none",
          messages: [
            Message.user([
              { type: "text", text: "Compare these clips." },
              { type: "media", media: Media.bytes(new Uint8Array([1, 2, 3]), "video/mp4") },
              { type: "media", media: Media.url(uri, { mediaType: "video/quicktime" }) },
            ]),
            Message.assistant([
              ToolCallPart.make({ id: "clip", name: "read", input: {} }),
              ToolCallPart.make({ id: "other", name: "read", input: {} }),
            ]),
            Message.tool({
              id: "clip",
              name: "read",
              resultType: "content",
              result: [
                { type: "text", text: "Third clip" },
                { type: "file", mime: "video/3gpp", uri: "data:video/3gpp;base64,BAUG" },
              ],
            }),
            Message.tool({
              id: "other",
              name: "read",
              resultType: "content",
              result: [{ type: "file", mime: "video/quicktime", uri }],
            }),
          ],
        }),
      )
      expect(prepared.body.messages[0].content).toEqual([
        { text: "Compare these clips." },
        { video: { format: "mp4", source: { bytes: "AQID" } } },
        { video: { format: "mov", source: { s3Location: { uri } } } },
      ])
      expect(prepared.body.messages[2].content).toEqual([
        { toolResult: { toolUseId: "clip", status: "success", content: [{ text: "Third clip" }] } },
        { toolResult: { toolUseId: "other", status: "success", content: [{ text: "Video retrieved." }] } },
        { video: { format: "three_gp", source: { bytes: "BAUG" } } },
        { video: { format: "mov", source: { s3Location: { uri } } } },
      ])
    }),
  )

  it.effect("rejects unsupported audio and video formats, invalid base64 and non-S3 URLs", () =>
    Effect.gen(function* () {
      for (const media of [
        Media.base64("AQID", "audio/aiff"),
        Media.base64("not base64!", "audio/mpeg"),
        Media.url("https://example.com/interview.wav", { mediaType: "audio/wav" }),
        Media.base64("AQID", "video/x-msvideo"),
        Media.base64("not base64!", "video/mp4"),
        Media.url("https://example.com/clip.mp4", { mediaType: "video/mp4" }),
      ]) {
        const error = yield* compileRequest(
          ai.request({ model, messages: [Message.user({ type: "media", media })] }),
        ).pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
      }
    }),
  )

  it.effect("lowers image media into Bedrock image blocks", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user([
              { type: "text", text: "What is in this image?" },
              { type: "media", media: Media.base64("AAAA", "image/png") },
              { type: "media", media: Media.base64("BBBB", "image/jpeg") },
              { type: "media", media: Media.base64("CCCC", "image/jpg") },
              { type: "media", media: Media.base64("DDDD", "image/webp") },
            ]),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body).toMatchObject({
        messages: [
          {
            role: "user",
            content: [
              { text: "What is in this image?" },
              { image: { format: "png", source: { bytes: "AAAA" } } },
              { image: { format: "jpeg", source: { bytes: "BBBB" } } },
              // image/jpg is a non-standard alias; we map it to jpeg.
              { image: { format: "jpeg", source: { bytes: "CCCC" } } },
              { image: { format: "webp", source: { bytes: "DDDD" } } },
            ],
          },
        ],
      })
    }),
  )

  it.effect("base64-encodes Uint8Array image bytes", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          cache: "none",
          messages: [
            Message.user([{ type: "media", media: Media.bytes(new Uint8Array([1, 2, 3, 4, 5]), "image/png") }]),
          ],
        }),
      )

      // Buffer.from([1,2,3,4,5]).toString("base64") === "AQIDBAU="
      expect(prepared.body).toMatchObject({
        messages: [
          {
            role: "user",
            content: [{ image: { format: "png", source: { bytes: "AQIDBAU=" } } }],
          },
        ],
      })
    }),
  )

  it.effect("rejects image media that is not valid base64", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user({ type: "media", media: Media.base64("not base64!", "image/png") })],
        }),
      ).pipe(Effect.flip)

      expect(error).toMatchObject({ reason: { _tag: "InvalidRequest" } })
      expect(error.message).toContain("Bedrock Converse media data must be valid base64")
    }),
  )

  it.effect("rejects remote image URLs that were not materialized", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user({
              type: "media",
              media: Media.url("https://example.test/image.png", { mediaType: "image/png" }),
            }),
          ],
        }),
      ).pipe(Effect.flip)

      expect(error).toMatchObject({ reason: { _tag: "InvalidRequest" } })
      expect(error.message).toContain("requires inline media")
    }),
  )

  it.effect("lowers document media into Bedrock document blocks with format and name", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          cache: "none",
          messages: [
            Message.user([
              { type: "text", text: "Summarize these documents." },
              { type: "media", media: Media.base64("UERGREFUQQ==", "application/pdf"), filename: "report.pdf" },
              { type: "media", media: Media.base64("Q1NWREFUQQ==", "text/csv"), filename: "data.csv" },
            ]),
          ],
        }),
      )

      expect(prepared.body).toMatchObject({
        messages: [
          {
            role: "user",
            content: [
              { text: "Summarize these documents." },
              { text: 'Attached file "report.pdf" has document label "report".' },
              { document: { format: "pdf", name: "report", source: { bytes: "UERGREFUQQ==" } } },
              { text: 'Attached file "data.csv" has document label "data".' },
              { document: { format: "csv", name: "data", source: { bytes: "Q1NWREFUQQ==" } } },
            ],
          },
        ],
      })
    }),
  )
  ;[
    {
      label: "filename punctuation",
      filename: "report_v1.2?.pdf",
      expected: "report v1 2",
      duplicate: "report v1 2 2",
    },
    {
      label: "repeated whitespace",
      filename: "  Quarterly\t \n report.txt",
      expected: "Quarterly report",
      duplicate: "Quarterly report 2",
    },
    {
      label: "allowed characters",
      filename: "Report - Final (v2) [2026]",
      expected: "Report - Final (v2) [2026]",
      duplicate: "Report - Final (v2) [2026] 2",
    },
    { label: "accented filename", filename: "résumé.pdf", expected: "r sum", duplicate: "r sum 2" },
    { label: "non-Latin filename", filename: "報告書.pdf", expected: "document", duplicate: "document 2" },
    { label: "missing filename", filename: undefined, expected: "document", duplicate: "document 2" },
    { label: "empty filename", filename: "", expected: "document", duplicate: "document 2" },
    { label: "blank filename", filename: " \t\n", expected: "document", duplicate: "document 2" },
    { label: "extension-only filename", filename: ".pdf", expected: "document", duplicate: "document 2" },
    { label: "symbols-only filename", filename: "@@@.pdf", expected: "document", duplicate: "document 2" },
    {
      label: "overlong filename",
      filename: `${"a".repeat(201)}.txt`,
      expected: "a".repeat(200),
      duplicate: `${"a".repeat(198)} 2`,
    },
    {
      label: "maximum-length label",
      filename: "a".repeat(200),
      expected: "a".repeat(200),
      duplicate: `${"a".repeat(198)} 2`,
    },
    {
      label: "whitespace at truncation",
      filename: `${"a".repeat(199)} b.txt`,
      expected: "a".repeat(199),
      duplicate: `${"a".repeat(198)} 2`,
    },
  ].forEach((item) => {
    it.effect(`normalizes ${item.label} in user and tool-result documents`, () =>
      Effect.gen(function* () {
        const request = ai.request({
          model,
          cache: "none",
          messages: [
            Message.user([
              { type: "text", text: "Read this document" },
              { type: "media", media: Media.base64("UERGREFUQQ==", "application/pdf"), filename: item.filename },
            ]),
            Message.assistant([ToolCallPart.make({ id: "call_read", name: "read", input: {} })]),
            Message.tool({
              id: "call_read",
              name: "read",
              result: {
                type: "content",
                value: [
                  { type: "text", text: "Read successfully" },
                  {
                    type: "file",
                    uri: "data:application/pdf;base64,UERGREFUQQ==",
                    mime: "application/pdf",
                    name: item.filename,
                  },
                ],
              },
            }),
          ],
        })
        const original = JSON.stringify(request.messages)
        const first = yield* compileRequest(request)
        const second = yield* compileRequest(request)
        const expected = { format: "pdf", name: item.expected, source: { bytes: "UERGREFUQQ==" } }

        expect(first.body.messages[0].content.find((part) => "document" in part)?.document).toEqual(expected)
        expect(
          first.body.messages[2].content[0].toolResult.content.find((part) => "document" in part)?.document,
        ).toEqual({
          ...expected,
          name: item.duplicate,
        })
        expect(second.body).toEqual(first.body)
        expect(JSON.stringify(request.messages)).toBe(original)
      }),
    )
  })

  it.effect("keeps colliding document labels distinct within a request", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          cache: "none",
          messages: [
            Message.user([
              { type: "text", text: "Read these documents" },
              ...["report_v1.txt", "report#v1.txt", "report v1 2.txt", "report v1.txt"].map((filename) => ({
                type: "media" as const,
                media: Media.base64("SGVsbG8=", "text/plain"),
                filename,
              })),
            ]),
          ],
        }),
      )
      expect(prepared.body.messages[0].content.slice(1)).toEqual([
        { text: 'Attached file "report_v1.txt" has document label "report v1".' },
        { document: { format: "txt", name: "report v1", source: { bytes: "SGVsbG8=" } } },
        { text: 'Attached file "report#v1.txt" has document label "report v1 2".' },
        { document: { format: "txt", name: "report v1 2", source: { bytes: "SGVsbG8=" } } },
        { text: 'Attached file "report v1 2.txt" has document label "report v1 2 2".' },
        { document: { format: "txt", name: "report v1 2 2", source: { bytes: "SGVsbG8=" } } },
        { text: 'Attached file "report v1.txt" has document label "report v1 3".' },
        { document: { format: "txt", name: "report v1 3", source: { bytes: "SGVsbG8=" } } },
      ])
    }),
  )

  it.effect("annotates renamed document-only messages with their original filename", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          cache: "none",
          messages: [
            Message.user({
              type: "media",
              media: Media.base64("UERGREFUQQ==", "application/pdf"),
              filename: "report.pdf",
            }),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: [
            { text: 'Attached file "report.pdf" has document label "report".' },
            { document: { format: "pdf", name: "report", source: { bytes: "UERGREFUQQ==" } } },
          ],
        },
      ])
    }),
  )

  it.effect("quotes original filenames in annotations and omits redundant mappings", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          cache: "none",
          messages: [
            Message.user([
              { type: "text", text: "Read these documents" },
              ...["report", undefined, 'report "final"\n.pdf'].map((filename) => ({
                type: "media" as const,
                media: Media.base64("SGVsbG8=", "text/plain"),
                filename,
              })),
            ]),
          ],
        }),
      )
      expect(prepared.body.messages[0].content).toEqual([
        { text: "Read these documents" },
        { document: { format: "txt", name: "report", source: { bytes: "SGVsbG8=" } } },
        { document: { format: "txt", name: "document", source: { bytes: "SGVsbG8=" } } },
        { text: 'Attached file "report \\"final\\"\\n.pdf" has document label "report final".' },
        { document: { format: "txt", name: "report final", source: { bytes: "SGVsbG8=" } } },
      ])
    }),
  )

  it.effect("lowers document media in tool results", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          cache: "none",
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "read", input: { path: "report.pdf" } })]),
            Message.tool({
              id: "call_1",
              name: "read",
              result: {
                type: "content",
                value: [
                  { type: "text", text: "Read successfully" },
                  {
                    type: "file",
                    uri: "data:application/pdf;base64,UERGREFUQQ==",
                    mime: "application/pdf",
                    name: "report.pdf",
                  },
                ],
              },
            }),
          ],
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [{ toolUse: { toolUseId: "call_1", name: "read", input: { path: "report.pdf" } } }],
        },
        {
          role: "user",
          content: [
            {
              toolResult: {
                toolUseId: "call_1",
                status: "success",
                content: [
                  { text: "Read successfully" },
                  { text: 'Attached file "report.pdf" has document label "report".' },
                  { document: { format: "pdf", name: "report", source: { bytes: "UERGREFUQQ==" } } },
                ],
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("rejects remote media URLs in tool results", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "read", input: {} })]),
            Message.tool({
              id: "call_1",
              name: "read",
              result: {
                type: "content",
                value: [
                  {
                    type: "file",
                    uri: "https://example.test/report.pdf",
                    mime: "application/pdf",
                    name: "report.pdf",
                  },
                ],
              },
            }),
          ],
        }),
      ).pipe(Effect.flip)

      expect(error).toMatchObject({ reason: { _tag: "InvalidRequest" } })
      expect(error.message).toContain("requires inline media")
    }),
  )

  it.effect("rejects unsupported image media types", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user([{ type: "media", media: Media.base64("x", "image/svg+xml") }])],
        }),
      ).pipe(Effect.flip)

      expect(error.message).toContain("Bedrock Converse does not support image media type image/svg+xml")
    }),
  )

  it.effect("rejects unsupported document media types", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user([{ type: "media", media: Media.base64("x", "application/x-tar"), filename: "a.tar" }]),
          ],
        }),
      ).pipe(Effect.flip)

      expect(error.message).toContain("Bedrock Converse does not support media type application/x-tar")
    }),
  )

  it.effect("sends the hint ttl on cachePoint", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral", ttl: "1h" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: [{ type: "text", text: "system", cache }],
          prompt: "hi",
        }),
      )

      expect(prepared.body).toMatchObject({
        system: [{ text: "system" }, { cachePoint: { type: "default", ttl: "1h" } }],
      })
    }),
  )

  it.effect("appends cachePoint after marked tool definitions and tool-result blocks", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          tools: [{ name: "lookup", description: "lookup", inputSchema: { type: "object", properties: {} }, cache }],
          messages: [
            Message.user("What's the weather?"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
            Message.tool({ id: "call_1", name: "lookup", result: { temp: 72 }, cache }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body).toMatchObject({
        toolConfig: {
          tools: [{ toolSpec: { name: "lookup" } }, { cachePoint: { type: "default" } }],
        },
        messages: [
          { role: "user", content: [{ text: "What's the weather?" }] },
          { role: "assistant", content: [{ toolUse: { toolUseId: "call_1" } }] },
          {
            role: "user",
            content: [{ toolResult: { toolUseId: "call_1" } }, { cachePoint: { type: "default" } }],
          },
        ],
      })
    }),
  )

  it.effect("drops cachePoint markers past the 4-per-request cap", () =>
    Effect.gen(function* () {
      const cache = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: [
            { type: "text", text: "a", cache },
            { type: "text", text: "b", cache },
            { type: "text", text: "c", cache },
            { type: "text", text: "d", cache },
            { type: "text", text: "e", cache },
            { type: "text", text: "f", cache },
          ],
          prompt: "hi",
        }),
      )

      const system = (prepared.body as { system: Array<{ cachePoint?: unknown }> }).system
      expect(system.filter((part) => "cachePoint" in part)).toHaveLength(4)
    }),
  )

  it.effect("drops whitespace-only text blocks across system, user, and assistant messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock({ apiKey: "k" }).model("anthropic.claude-sonnet-4-5-20250929-v1:0"),
          system: [
            { type: "text", text: "   " },
            { type: "text", text: "Follow instructions." },
          ],
          messages: [
            Message.user([
              { type: "text", text: "  " },
              { type: "media", media: Media.base64("AAECAw==", "image/png") },
            ]),
            Message.assistant([
              { type: "text", text: "\n\n" },
              ToolCallPart.make({ id: "call_1", name: "lookup", input: {} }),
            ]),
            Message.tool({ id: "call_1", name: "lookup", result: "Result" }),
          ],
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }],
        }),
      )
      const blankTexts = JSON.stringify(prepared.body).match(/"text":"(?:\s|\\n)*"/g) ?? []
      expect(blankTexts).toEqual([])
      expect(prepared.body.system).toEqual([{ text: "Follow instructions." }, { cachePoint: { type: "default" } }])
    }),
  )
})

// Live recorded integration tests. Run with `RECORD=true AWS_ACCESS_KEY_ID=...
// AWS_SECRET_ACCESS_KEY=... [AWS_SESSION_TOKEN=...] bun run test ...` to refresh
// cassettes; replay is the default and works without credentials.
//
// Region is pinned to us-east-1 in tests so the request URL is stable across
// machines on replay. If you need to record from a different region (e.g. your
// account has access elsewhere), pass `BEDROCK_RECORDING_REGION=eu-west-1` —
// but then commit the resulting cassette and others should record from the
// same region too.
const RECORDING_REGION = process.env.BEDROCK_RECORDING_REGION ?? "us-east-1"

const recordedModel = () =>
  AmazonBedrock.amazonBedrock({
    // Most newer Anthropic models on Bedrock require a cross-region inference
    // profile (`us.` prefix). Nova does not require an Anthropic use-case form
    // and is on-demand-throughput accessible by default for most accounts.
    credentials: {
      region: RECORDING_REGION,
      accessKeyId: process.env.AWS_ACCESS_KEY_ID ?? "fixture",
      secretAccessKey: process.env.AWS_SECRET_ACCESS_KEY ?? "fixture",
      sessionToken: process.env.AWS_SESSION_TOKEN,
    },
  }).model(process.env.BEDROCK_MODEL_ID ?? "us.amazon.nova-micro-v1:0")

const recorded = recordedTests({
  prefix: "bedrock-converse",
  provider: "amazon-bedrock",
  protocol: "bedrock-converse",
  requires: ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"],
})

describe("Bedrock Converse recorded", () => {
  recorded.effect("streams text", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: recordedModel(),
          system: "Reply with the single word 'Hello'.",
          prompt: "Say hello.",
          cache: "none",
          maxTokens: 16,
          temperature: 0,
        }),
      )

      expect(eventSummary(response.events)).toEqual([
        { type: "text", value: "Hello" },
        { type: "finish", reason: "stop", usage: { inputTokens: 12, outputTokens: 2, totalTokens: 14 } },
      ])
    }),
  )

  recorded.effect.with("streams a tool call", { tags: ["tool"] }, () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: recordedModel(),
          system: "Call tools exactly as requested.",
          prompt: "Call get_weather with city exactly Paris.",
          tools: [weatherTool],
          toolChoice: { type: "tool", name: weatherTool.name },
          cache: "none",
          maxTokens: 80,
          temperature: 0,
        }),
      )

      expect(eventSummary(response.events)).toEqual([
        { type: "tool-call", name: weatherToolName, input: { city: "Paris" } },
        { type: "finish", reason: "tool-calls", usage: { inputTokens: 419, outputTokens: 16, totalTokens: 435 } },
      ])
    }),
  )

  recorded.effect.with("drives a tool loop", { tags: ["tool", "tool-loop", "golden"] }, () =>
    Effect.gen(function* () {
      expectWeatherToolLoop(
        yield* runWeatherToolLoop(
          weatherToolLoopRequest({
            model: recordedModel(),
          }),
        ),
      )
    }),
  )

  recorded.effect.with("continues after parallel tool results", { tags: ["tool", "tool-loop", "parallel"] }, () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: recordedModel(),
          system: "After receiving both tool results, reply exactly: Paris is sunny; London is rainy.",
          messages: [
            Message.user("Compare the weather in Paris and London."),
            Message.assistant([
              ToolCallPart.make({ id: "weather_paris", name: weatherToolName, input: { city: "Paris" } }),
              ToolCallPart.make({ id: "weather_london", name: weatherToolName, input: { city: "London" } }),
            ]),
            Message.tool({
              id: "weather_paris",
              name: weatherToolName,
              result: { temperature: 22, condition: "sunny" },
            }),
            Message.tool({
              id: "weather_london",
              name: weatherToolName,
              result: { temperature: 14, condition: "rainy" },
            }),
          ],
          tools: [weatherTool],
          cache: "none",
          maxTokens: 40,
          temperature: 0,
        }),
      )

      expect(response.text.trim()).toBe("Paris is sunny; London is rainy.")
      expect(response.finish?.reason).toBe("stop")
    }),
  )
})

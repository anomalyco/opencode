import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Logger } from "effect"
import * as TestClock from "effect/testing/TestClock"
import {
  ai,
  AIError,
  StreamEvent,
  Media,
  Message,
  ToolCallPart,
  ToolDefinition,
  Usage,
  MediaPart,
} from "../../src/effect.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/route/client.js"
import * as Gemini from "../../src/protocols/gemini.js"
import { Google } from "../../src/providers/google.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents, sseRaw } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

const geminiApi = Gemini.api.with({
  baseURL: "https://generativelanguage.test/v1beta/",
  auth: Auth.header("x-goog-api-key", "test"),
  metadataKey: "google",
})

const geminiModel = (id: string) => languageModel({ id, provider: "google", api: geminiApi })

const model = geminiModel("gemini-2.5-flash")

const gemini3 = geminiModel("gemini-3-flash-preview")

const request = ai.request({
  model,
  system: "You are concise.",
  prompt: "Say hello.",
  maxTokens: 20,
  temperature: 0,
})

describe("Gemini route", () => {
  it.effect("prepares Gemini target", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(request)

      expect(prepared.body).toEqual({
        contents: [{ role: "user", parts: [{ text: "Say hello." }] }],
        systemInstruction: { parts: [{ text: "You are concise." }] },
        generationConfig: { maxOutputTokens: 20, temperature: 0 },
      })
    }),
  )

  it.effect("normalizes Gemini thinking options", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest({
        ...request,
        native: {
          cachedContent: "cachedContents/example",
          safetySettings: [{ category: "HARM_CATEGORY_HATE_SPEECH", threshold: "BLOCK_ONLY_HIGH" }],
          serviceTier: "priority",
          thinkingConfig: { thinkingBudget: 0, includeThoughts: false },
        },
      })
      const filtered = yield* compileRequest({
        ...request,
        native: { thinkingConfig: { thinkingBudget: "invalid", includeThoughts: false } },
      })
      const defaulted = yield* compileRequest({
        ...request,
        native: { thinkingConfig: { thinkingLevel: "high" } },
      })
      const emptySafetySettings = yield* compileRequest({ ...request, native: { safetySettings: [] } })

      expect(prepared.body.generationConfig?.thinkingConfig).toEqual({
        thinkingBudget: 0,
        includeThoughts: false,
      })
      expect(prepared.body.cachedContent).toBe("cachedContents/example")
      expect(prepared.body.safetySettings).toEqual([
        { category: "HARM_CATEGORY_HATE_SPEECH", threshold: "BLOCK_ONLY_HIGH" },
      ])
      expect(prepared.body.serviceTier).toBe("priority")
      expect(filtered.body.generationConfig?.thinkingConfig).toEqual({ includeThoughts: false })
      expect(defaulted.body.generationConfig?.thinkingConfig).toEqual({
        includeThoughts: true,
        thinkingLevel: "high",
      })
      expect(emptySafetySettings.body.safetySettings).toEqual([])
    }),
  )

  it.effect("omits systemInstruction, tools, and toolConfig when cachedContent is set", () =>
    Effect.gen(function* () {
      const lookup = ToolDefinition.make({
        name: "lookup",
        description: "Lookup data",
        inputSchema: { type: "object" },
      })
      const warnings: string[] = []
      const logger = Logger.make((entry) => {
        if (entry.logLevel !== "Warn") return
        warnings.push(String(Array.isArray(entry.message) ? entry.message[0] : entry.message))
      })
      const compile = (input: Parameters<typeof compileRequest>[0]) =>
        compileRequest(input).pipe(Effect.provide(Logger.layer([logger])))

      const prepared = yield* compile(
        ai.request({
          model,
          system: "You are concise.",
          prompt: "Say hello.",
          tools: [lookup],
          toolChoice: { type: "auto" },
          maxTokens: 20,
          native: { cachedContent: "cachedContents/example" },
        }),
      )
      expect(JSON.parse(JSON.stringify(prepared.body))).toEqual({
        cachedContent: "cachedContents/example",
        contents: [{ role: "user", parts: [{ text: "Say hello." }] }],
        generationConfig: { maxOutputTokens: 20 },
      })
      expect(warnings).toEqual([
        "Gemini: omitted systemInstruction, tools, toolConfig because cachedContent is set; the cached content must already include them.",
      ])

      const vertex = GoogleVertex.googleVertex({
        project: "vertex-project",
        location: "global",
        accessToken: "vertex-token",
      }).model("gemini-3.5-flash", { api: "generate-content" })
      const vertexPrepared = yield* compile(
        ai.request({
          model: vertex,
          system: "You are concise.",
          prompt: "Say hello.",
          tools: [lookup],
          toolChoice: { type: "required" },
          native: {
            cachedContent: "projects/123/locations/global/cachedContents/456",
            labels: { component: "opencode" },
          },
        }),
      )
      expect(JSON.parse(JSON.stringify(vertexPrepared.body))).toEqual({
        cachedContent: "projects/123/locations/global/cachedContents/456",
        contents: [{ role: "user", parts: [{ text: "Say hello." }] }],
        labels: { component: "opencode" },
      })

      warnings.length = 0
      const bare = yield* compile(
        ai.request({
          model,
          prompt: "Say hello.",
          native: { cachedContent: "cachedContents/example" },
        }),
      )
      expect(JSON.parse(JSON.stringify(bare.body))).toEqual({
        cachedContent: "cachedContents/example",
        contents: [{ role: "user", parts: [{ text: "Say hello." }] }],
      })
      expect(warnings).toEqual([])

      const empty = yield* compile(
        ai.request({
          model,
          system: "You are concise.",
          prompt: "Say hello.",
          tools: [lookup],
          toolChoice: { type: "auto" },
          native: { cachedContent: "" },
        }),
      )
      const emptyBody = JSON.parse(JSON.stringify(empty.body))
      expect(emptyBody.cachedContent).toBeUndefined()
      expect(emptyBody.systemInstruction).toEqual({ parts: [{ text: "You are concise." }] })
      expect(emptyBody.tools).toEqual([
        {
          functionDeclarations: [
            { name: "lookup", description: "Lookup data", parametersJsonSchema: { type: "object" } },
          ],
        },
      ])
      expect(emptyBody.toolConfig).toEqual({ functionCallingConfig: { mode: "AUTO" } })
      expect(warnings).toEqual([])
    }),
  )

  it.effect("omits thinkingBudget alongside thinkingLevel and on Gemini 4+ models", () =>
    Effect.gen(function* () {
      const thinkingConfig = (id: string, config: Record<string, unknown>) =>
        compileRequest({
          ...request,
          model: geminiModel(id),
          maxTokens: 32_000,
          native: { thinkingConfig: config },
        }).pipe(Effect.map((prepared) => prepared.body.generationConfig?.thinkingConfig))

      expect(
        yield* thinkingConfig("gemini-2.5-flash", { thinkingBudget: 0, includeThoughts: false, thinkingLevel: "high" }),
      ).toEqual({
        includeThoughts: false,
        thinkingLevel: "high",
      })
      expect(yield* thinkingConfig("gemini-3.5-flash", { thinkingBudget: 1_024, thinkingLevel: "low" })).toEqual({
        includeThoughts: true,
        thinkingLevel: "low",
      })
      expect(yield* thinkingConfig("gemini-4-neon", { thinkingBudget: 1_024, thinkingLevel: "low" })).toEqual({
        includeThoughts: true,
        thinkingLevel: "low",
      })
      expect(yield* thinkingConfig("gemini-4-neon", { thinkingBudget: 0, includeThoughts: false })).toEqual({
        includeThoughts: false,
      })
      expect(yield* thinkingConfig("gemini-4-neon", { thinkingBudget: -1, includeThoughts: true })).toEqual({
        includeThoughts: true,
      })
      expect(yield* thinkingConfig("google/gemini-4-argon", { thinkingBudget: 4_096 })).toEqual({
        includeThoughts: true,
      })
      expect(yield* thinkingConfig("gemini-5-pro", { thinkingBudget: 4_096 })).toEqual({
        includeThoughts: true,
      })
      expect(yield* thinkingConfig("gemini-2.5-flash", { thinkingBudget: 1_024, thinkingLevel: 123 })).toEqual({
        thinkingBudget: 1_024,
        includeThoughts: true,
      })
      expect(yield* thinkingConfig("gemini-3-flash-preview", { thinkingBudget: 4_096 })).toEqual({
        thinkingBudget: 4_096,
        includeThoughts: true,
      })
      expect(yield* thinkingConfig("gemma-4-31b-it", { thinkingBudget: 4_096 })).toEqual({
        thinkingBudget: 4_096,
        includeThoughts: true,
      })
    }),
  )

  it.effect("fits the thinking budget to half the output limit", () =>
    Effect.gen(function* () {
      const thinkingBudget = (budget: number, maxTokens = 32_000) =>
        compileRequest({
          ...request,
          maxTokens,
          native: { thinkingConfig: { thinkingBudget: budget } },
        }).pipe(Effect.map((prepared) => prepared.body.generationConfig?.thinkingConfig?.thinkingBudget))

      expect(yield* thinkingBudget(32_768)).toBe(16_000)
      expect(yield* thinkingBudget(8_000)).toBe(8_000)
      expect(yield* thinkingBudget(-1)).toBe(-1)
      expect(yield* thinkingBudget(8_192, 1_000)).toBe(512)
    }),
  )

  it.effect("forwards standard Gemini generation options", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Say hello.",
          maxTokens: 40,
          temperature: 0.2,
          topP: 0.8,
          topK: 12,
          frequencyPenalty: 0.3,
          presencePenalty: 0.4,
          seed: 42,
          stop: ["done"],
        }),
      )

      expect(prepared.body.generationConfig).toEqual({
        maxOutputTokens: 40,
        temperature: 0.2,
        topP: 0.8,
        topK: 12,
        frequencyPenalty: 0.3,
        presencePenalty: 0.4,
        seed: 42,
        stopSequences: ["done"],
        thinkingConfig: undefined,
      })
    }),
  )

  it.effect("lowers chronological system updates to wrapped user text in order", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user("Before."), Message.system("Update."), Message.assistant("After.")],
        }),
      )

      expect(prepared.body.contents).toEqual([
        { role: "user", parts: [{ text: "Before." }, { text: "<system-update>\nUpdate.\n</system-update>" }] },
        { role: "model", parts: [{ text: "After." }] },
      ])
    }),
  )

  it.effect("keeps system updates separate from function responses", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "call_1", name: "lookup", result: "done", resultType: "text" }),
            Message.system("Update."),
            Message.system("Later update."),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { name: "lookup", args: { query: "weather" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                name: "lookup",
                response: { name: "lookup", content: "done" },
              },
            },
          ],
        },
        {
          role: "user",
          parts: [
            { text: "<system-update>\nUpdate.\n</system-update>" },
            { text: "<system-update>\nLater update.\n</system-update>" },
          ],
        },
      ])
    }),
  )

  it.effect("merges parallel tool results into one function-response turn", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } }),
              ToolCallPart.make({ id: "call_2", name: "lookup", input: { query: "time" } }),
            ]),
            Message.tool({ id: "call_1", name: "lookup", result: "sunny", resultType: "text" }),
            Message.tool({ id: "call_2", name: "lookup", result: "noon", resultType: "text" }),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { name: "lookup", args: { query: "weather" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
            {
              functionCall: { name: "lookup", args: { query: "time" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                name: "lookup",
                response: { name: "lookup", content: "sunny" },
              },
            },
            {
              functionResponse: {
                name: "lookup",
                response: { name: "lookup", content: "noon" },
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("lowers function call ids for gemini 3 models", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: gemini3,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "call_1", name: "lookup", result: "done", resultType: "text" }),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { id: "call_1", name: "lookup", args: { query: "weather" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                id: "call_1",
                name: "lookup",
                response: { name: "lookup", content: "done" },
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("omits function call ids entirely for pre-gemini-3 models", () =>
    Effect.gen(function* () {
      const messages = [
        Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
        Message.tool({ id: "call_1", name: "lookup", result: "done", resultType: "text" }),
      ]
      const legacy = yield* compileRequest(ai.request({ model, messages }))
      const older = yield* compileRequest(
        ai.request({
          model: geminiModel("gemini-1.5-flash"),
          messages,
        }),
      )

      expect(legacy.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { name: "lookup", args: { query: "weather" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
          ],
        },
        {
          role: "user",
          parts: [{ functionResponse: { name: "lookup", response: { name: "lookup", content: "done" } } }],
        },
      ])
      expect(JSON.stringify(legacy.body.contents)).not.toContain('"id"')
      expect(JSON.stringify(older.body.contents)).not.toContain('"id"')
    }),
  )

  it.effect("includes function call ids for non-gemini model ids", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: geminiModel("gemma-3-27b-it"),
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "call_1", name: "lookup", result: "done", resultType: "text" }),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { id: "call_1", name: "lookup", args: { query: "weather" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
          ],
        },
        {
          role: "user",
          parts: [
            { functionResponse: { id: "call_1", name: "lookup", response: { name: "lookup", content: "done" } } },
          ],
        },
      ])
    }),
  )

  it.effect("prepares multimodal user input and tool history", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          tools: [
            {
              name: "lookup",
              description: "Lookup data",
              inputSchema: { type: "object", properties: { query: { type: "string" } } },
            },
          ],
          toolChoice: { type: "tool", name: "lookup" },
          messages: [
            Message.user([
              { type: "text", text: "What is in this image?" },
              { type: "media", media: Media.base64("AAECAw==", "image/png") },
              { type: "media", media: Media.base64("JVBERi0xLjQ=", "application/pdf") },
            ]),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "call_1", name: "lookup", result: { forecast: "sunny" } }),
          ],
        }),
      )

      expect(prepared.body).toEqual({
        contents: [
          {
            role: "user",
            parts: [
              { text: "What is in this image?" },
              { inlineData: { mimeType: "image/png", data: "AAECAw==" } },
              { inlineData: { mimeType: "application/pdf", data: "JVBERi0xLjQ=" } },
            ],
          },
          {
            role: "model",
            parts: [
              {
                functionCall: { name: "lookup", args: { query: "weather" } },
                thoughtSignature: "skip_thought_signature_validator",
              },
            ],
          },
          {
            role: "user",
            parts: [
              {
                functionResponse: {
                  name: "lookup",
                  response: { name: "lookup", content: '{"forecast":"sunny"}' },
                },
              },
            ],
          },
        ],
        tools: [
          {
            functionDeclarations: [
              {
                name: "lookup",
                description: "Lookup data",
                parametersJsonSchema: { type: "object", properties: { query: { type: "string" } } },
              },
            ],
          },
        ],
        toolConfig: { functionCallingConfig: { mode: "ANY", allowedFunctionNames: ["lookup"] } },
      })
    }),
  )

  it.effect("continues media tool results as inline model input without base64 text", () =>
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
                  { type: "file", uri: "data:application/pdf;base64,JVBERi0xLjQ=", mime: "application/pdf" },
                ],
              },
            }),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { name: "read", args: { path: "pixel.png" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                name: "read",
                response: { name: "read", content: "Image read successfully" },
              },
            },
          ],
        },
        {
          role: "user",
          parts: [
            { text: "Attached media from tool result:" },
            { inlineData: { mimeType: "image/png", data: "AAECAw==" } },
            { inlineData: { mimeType: "application/pdf", data: "JVBERi0xLjQ=" } },
          ],
        },
      ])
      expect(JSON.stringify(prepared.body.contents)).not.toContain('"content":"AAECAw=="')
    }),
  )

  it.effect("strips matching data URLs to raw base64 inlineData", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user({ type: "media", media: Media.fromDataUrl("data:image/png;base64,AAEC") }),
            Message.tool({
              id: "call_image",
              name: "read",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/jpeg;base64,/9j/", mime: "image/jpeg" }],
              },
            }),
          ],
        }),
      )
      expect(prepared.body.contents).toEqual([
        { role: "user", parts: [{ inlineData: { mimeType: "image/png", data: "AAEC" } }] },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                name: "read",
                response: { name: "read", content: "" },
              },
            },
          ],
        },
        {
          role: "user",
          parts: [
            { text: "Attached media from tool result:" },
            { inlineData: { mimeType: "image/jpeg", data: "/9j/" } },
          ],
        },
      ])
    }),
  )

  it.effect("nests media inside function responses for gemini 3", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: gemini3,
          messages: [
            Message.assistant([
              ToolCallPart.make({
                id: "call_image",
                name: "read",
                input: { path: "pixel.png" },
                native: { google: { thoughtSignature: "sig_1" } },
              }),
            ]),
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

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { id: "call_image", name: "read", args: { path: "pixel.png" } },
              thoughtSignature: "sig_1",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                id: "call_image",
                name: "read",
                response: { name: "read", content: "Image read successfully" },
                parts: [{ inlineData: { mimeType: "image/png", data: "AAECAw==" } }],
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("forwards native video URLs in user and tool input", () =>
    Effect.gen(function* () {
      const uri = "https://example.test/clip.mp4"
      const messages = [
        Message.user(MediaPart.make(Media.url(uri, { mediaType: "video/mp4" }))),
        Message.assistant([ToolCallPart.make({ id: "call_video", name: "read", input: {} })]),
        Message.tool({
          id: "call_video",
          name: "read",
          result: { type: "content", value: [{ type: "file", uri, mime: "video/mp4" }] },
        }),
      ]
      const gemini = yield* compileRequest(ai.request({ model: gemini3, messages }))
      expect(gemini.body).toEqual({
        contents: [
          { role: "user", parts: [{ fileData: { mimeType: "video/mp4", fileUri: uri } }] },
          {
            role: "model",
            parts: [
              {
                functionCall: { id: "call_video", name: "read", args: {} },
                thoughtSignature: "skip_thought_signature_validator",
              },
            ],
          },
          {
            role: "user",
            parts: [{ functionResponse: { id: "call_video", name: "read", response: { name: "read", content: "" } } }],
          },
          {
            role: "user",
            parts: [
              { text: "Attached media from tool result:" },
              { fileData: { mimeType: "video/mp4", fileUri: uri } },
            ],
          },
        ],
      })

      const interactions = yield* compileRequest(
        ai.request({
          model: Google.google({ apiKey: "test" }).model("gemini-3-flash-preview", { api: "interactions" }),
          messages,
        }),
      )
      expect(interactions.body).toEqual({
        model: "gemini-3-flash-preview",
        input: [
          { type: "user_input", content: [{ type: "video", uri, mime_type: "video/mp4" }] },
          {
            type: "function_call",
            id: "call_video",
            name: "read",
            arguments: {},
            signature: "skip_thought_signature_validator",
          },
          {
            type: "function_result",
            call_id: "call_video",
            name: "read",
            result: [{ type: "video", uri, mime_type: "video/mp4" }],
          },
        ],
        stream: true,
        store: false,
        generation_config: {},
      })

      const error = yield* compileRequest(
        ai.request({
          model: gemini3,
          prompt: MediaPart.make(Media.url("https://example.test/image.png", { mediaType: "image/png" })),
        }),
      ).pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
    }),
  )

  it.effect("flushes pending media before system update text", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "shot", input: {} })]),
            Message.tool({
              id: "call_1",
              name: "shot",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/png;base64,AAEC", mime: "image/png" }],
              },
            }),
            Message.system("Update."),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [{ functionCall: { name: "shot", args: {} }, thoughtSignature: "skip_thought_signature_validator" }],
        },
        {
          role: "user",
          parts: [{ functionResponse: { name: "shot", response: { name: "shot", content: "" } } }],
        },
        {
          role: "user",
          parts: [
            { text: "Attached media from tool result:" },
            { inlineData: { mimeType: "image/png", data: "AAEC" } },
            { text: "<system-update>\nUpdate.\n</system-update>" },
          ],
        },
      ])
    }),
  )

  it.effect("collects legacy tool media into one turn after merged responses", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              ToolCallPart.make({ id: "call_1", name: "shot", input: {} }),
              ToolCallPart.make({ id: "call_2", name: "shot", input: {} }),
            ]),
            Message.tool({
              id: "call_1",
              name: "shot",
              result: {
                type: "content",
                value: [{ type: "file", uri: "data:image/png;base64,AAEC", mime: "image/png" }],
              },
            }),
            Message.tool({
              id: "call_2",
              name: "shot",
              result: {
                type: "content",
                value: [{ type: "text", text: "no image here" }],
              },
            }),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            { functionCall: { name: "shot", args: {} }, thoughtSignature: "skip_thought_signature_validator" },
            { functionCall: { name: "shot", args: {} }, thoughtSignature: "skip_thought_signature_validator" },
          ],
        },
        {
          role: "user",
          parts: [
            { functionResponse: { name: "shot", response: { name: "shot", content: "" } } },
            { functionResponse: { name: "shot", response: { name: "shot", content: "no image here" } } },
          ],
        },
        {
          role: "user",
          parts: [
            { text: "Attached media from tool result:" },
            { inlineData: { mimeType: "image/png", data: "AAEC" } },
          ],
        },
      ])
    }),
  )

  it.effect("passes encoded media through without local validation", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user([
              { type: "media", media: Media.base64("%%%=", "image/png") },
              { type: "media", media: Media.fromDataUrl("data:image/jpeg;base64,/9j/") },
              { type: "media", media: Media.base64("PHN2Zz4=", "image/svg+xml") },
            ]),
          ],
        }),
      )
      expect(prepared.body.contents).toEqual([
        {
          role: "user",
          parts: [
            { inlineData: { mimeType: "image/png", data: "%%%=" } },
            { inlineData: { mimeType: "image/jpeg", data: "/9j/" } },
            { inlineData: { mimeType: "image/svg+xml", data: "PHN2Zz4=" } },
          ],
        },
      ])
    }),
  )

  it.effect("keeps tools and sends function calling mode NONE", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Say hello.",
          tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
          toolChoice: { type: "none" },
        }),
      )

      expect(prepared.body).toMatchObject({
        contents: [{ role: "user", parts: [{ text: "Say hello." }] }],
        tools: [{ functionDeclarations: [{ name: "lookup", description: "Lookup data" }] }],
        toolConfig: { functionCallingConfig: { mode: "NONE" } },
      })
    }),
  )

  it.effect("normalizes the JSON Schema shapes Gemini rejects", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Use the tool.",
          tools: [
            {
              name: "lookup",
              description: "Lookup data",
              inputSchema: {
                type: "object",
                required: ["ttl", "items", "parent", "missing"],
                properties: {
                  ttl: { type: "number", minimum: 0, exclusiveMinimum: true, maximum: 60, exclusiveMaximum: false },
                  pair: { type: "array", items: [{ type: "string" }, { type: "integer" }], additionalItems: false },
                  items: { type: "array", items: { type: "string" } },
                  required: { type: "boolean" },
                  params: { $ref: "#/$defs/Json" },
                  tree: { $ref: "#/$defs/Node" },
                  chain: { $ref: "#/$defs/Link" },
                  batch: { $ref: "#/$defs/Batch" },
                  self: { $ref: "#" },
                  parent: { $ref: "#" },
                  cart: { type: "object", default: { items: ["a"] } },
                },
                dependentRequired: { items: ["ttl"] },
                $defs: {
                  Json: {
                    anyOf: [
                      { type: "string" },
                      { type: "array", items: { $ref: "#/$defs/Json" } },
                      { type: "object", additionalProperties: { $ref: "#/$defs/Json" } },
                    ],
                  },
                  Node: { type: "object", properties: { child: { $ref: "#/$defs/Node" } } },
                  Link: { type: "object", required: ["next"], properties: { next: { $ref: "#/$defs/Link" } } },
                  Batch: { type: "array", minItems: 1, items: { $ref: "#/$defs/Batch" } },
                },
              },
            },
          ],
        }),
      )

      expect(prepared.body.tools?.[0]?.functionDeclarations[0]?.parametersJsonSchema).toEqual({
        type: "object",
        required: ["ttl", "items", "parent"],
        properties: {
          ttl: { type: "number", exclusiveMinimum: 0, maximum: 60 },
          pair: { type: "array", prefixItems: [{ type: "string" }, { type: "integer" }], items: false },
          items: { type: "array", items: { type: "string" } },
          required: { type: "boolean" },
          params: { $ref: "#/$defs/Json" },
          tree: { $ref: "#/$defs/Node" },
          chain: { $ref: "#/$defs/Link" },
          batch: { $ref: "#/$defs/Batch" },
          self: { $ref: "#" },
          parent: {},
          cart: { type: "object", default: { items: ["a"] } },
        },
        dependentRequired: { items: ["ttl"] },
        $defs: {
          Json: {
            anyOf: [
              { type: "string" },
              { type: "array", items: { $ref: "#/$defs/Json" } },
              { type: "object", additionalProperties: {} },
            ],
          },
          Node: { type: "object", properties: { child: { $ref: "#/$defs/Node" } } },
          Link: { type: "object", required: ["next"], properties: { next: {} } },
          Batch: { type: "array", minItems: 1, items: {} },
        },
      })
    }),
  )

  it.effect("preserves nested empty object tool schemas", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Use the tool.",
          tools: [
            {
              name: "configure",
              description: "Configure the operation",
              inputSchema: {
                type: "object",
                required: ["options"],
                properties: {
                  options: { type: "object", description: "Optional provider settings", properties: {} },
                },
              },
            },
          ],
        }),
      )

      expect(prepared.body.tools).toEqual([
        {
          functionDeclarations: [
            {
              name: "configure",
              description: "Configure the operation",
              parametersJsonSchema: {
                type: "object",
                required: ["options"],
                properties: {
                  options: { type: "object", description: "Optional provider settings", properties: {} },
                },
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("sends standard JSON Schema tool parameters unchanged", () =>
    Effect.gen(function* () {
      const inputSchema = {
        type: "object",
        required: ["level"],
        properties: {
          level: { type: "integer", enum: [1, 2, 3] },
          status: { type: ["number", "string"], description: "Status filter" },
          maybe: { anyOf: [{ type: "string" }, { type: "null" }] },
          kind: { const: "fixed" },
          mode: { enum: ["fast", "safe"] },
          tags: { type: "array" },
          env: { type: "object", additionalProperties: { type: "string" } },
          action: {
            oneOf: [
              { type: "object", properties: { type: { const: "move" }, to: { type: "string" } } },
              { type: "object", properties: { type: { const: "delete" } } },
            ],
          },
          item: { $ref: "#/$defs/Item" },
        },
        $defs: { Item: { type: "object", properties: { id: { type: "string" } }, required: ["id"] } },
      }
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Use the tool.",
          tools: [{ name: "filter", description: "Filter values", inputSchema }],
        }),
      )

      expect(prepared.body.tools?.[0]?.functionDeclarations[0]?.parametersJsonSchema).toEqual(inputSchema)
    }),
  )

  it.effect("reports the cost the endpoint billed", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [{ content: { role: "model", parts: [{ text: "Hello" }] }, finishReason: "STOP" }],
        usageMetadata: {
          promptTokenCount: 5,
          toolUsePromptTokenCount: 3,
          candidatesTokenCount: 2,
          cost: 0,
          opencode: { allowance: 0.0042 },
        },
      })
      const response = yield* ai.generate(request).pipe(Effect.provide(fixedResponse(body)))

      expect(response.usage).toMatchObject({ inputTokens: 8, outputTokens: 2, cost: { usd: 0, source: "provider" } })
    }),
  )

  it.effect("counts cumulative tool-use prompts once alongside cached input", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        {
          candidates: [{ content: { role: "model", parts: [{ text: "Working" }] } }],
          usageMetadata: {
            promptTokenCount: 271,
            cachedContentTokenCount: 100,
            toolUsePromptTokenCount: 200,
          },
        },
        {
          candidates: [{ content: { role: "model", parts: [{ text: " done" }] }, finishReason: "STOP" }],
          usageMetadata: {
            promptTokenCount: 271,
            cachedContentTokenCount: 100,
            toolUsePromptTokenCount: 480,
            candidatesTokenCount: 130,
            thoughtsTokenCount: 158,
          },
        },
      )
      const response = yield* ai.generate(request).pipe(Effect.provide(fixedResponse(body)))

      expect(response.usage).toMatchObject({
        inputTokens: 751,
        nonCachedInputTokens: 651,
        cacheReadInputTokens: 100,
        outputTokens: 288,
        reasoningTokens: 158,
        totalTokens: 1039,
        native: { google: { promptTokenCount: 271, toolUsePromptTokenCount: 480 } },
      })
    }),
  )

  it.effect("preserves unmodeled usageMetadata fields in usage.native", () =>
    Effect.gen(function* () {
      const usageMetadata = {
        promptTokenCount: 8,
        candidatesTokenCount: 1,
        totalTokenCount: 9,
        promptTokensDetails: [{ modality: "TEXT", tokenCount: 8 }],
        candidatesTokensDetails: [{ modality: "TEXT", tokenCount: 1 }],
        serviceTier: "STANDARD",
        trafficType: "ON_DEMAND",
        opencode: { billing_source: "balance", list_cost: 0.0000049 },
      }
      const body = sseEvents({
        candidates: [{ content: { role: "model", parts: [{ text: "ok" }] }, finishReason: "STOP" }],
        usageMetadata,
      })
      const response = yield* ai.generate(request).pipe(Effect.provide(fixedResponse(body)))

      expect(response.usage?.native).toEqual({ google: usageMetadata })
    }),
  )

  it.effect("parses text, reasoning, and usage stream fixtures", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        {
          candidates: [
            {
              content: { role: "model", parts: [{ text: "thinking", thought: true }] },
            },
          ],
        },
        {
          candidates: [
            {
              content: { role: "model", parts: [{ text: "Hello" }] },
            },
          ],
        },
        {
          candidates: [
            {
              content: { role: "model", parts: [{ text: "!" }] },
              finishReason: "STOP",
            },
          ],
        },
        {
          usageMetadata: {
            promptTokenCount: 5,
            candidatesTokenCount: 2,
            totalTokenCount: 7,
            thoughtsTokenCount: 1,
            cachedContentTokenCount: 1,
          },
        },
      )
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))

      expect(response.text).toBe("Hello!")
      expect(response.reasoning).toBe("thinking")
      expect(response.usage).toMatchObject({
        inputTokens: 5,
        outputTokens: 3,
        nonCachedInputTokens: 4,
        cacheReadInputTokens: 1,
        reasoningTokens: 1,
        totalTokens: 7,
      })
      const usage = new Usage({
        inputTokens: 5,
        outputTokens: 3,
        nonCachedInputTokens: 4,
        cacheReadInputTokens: 1,
        reasoningTokens: 1,
        totalTokens: 7,
        native: {
          google: {
            promptTokenCount: 5,
            candidatesTokenCount: 2,
            totalTokenCount: 7,
            thoughtsTokenCount: 1,
            cachedContentTokenCount: 1,
          },
        },
      })
      expect(response.events).toEqual([
        { type: "reasoning-start", id: "reasoning-0" },
        { type: "reasoning-delta", id: "reasoning-0", text: "thinking" },
        { type: "reasoning-end", id: "reasoning-0" },
        { type: "text-start", id: "text-0" },
        { type: "text-delta", id: "text-0", text: "Hello" },
        { type: "text-delta", id: "text-0", text: "!" },
        { type: "text-end", id: "text-0" },
        {
          type: "finish",
          reason: "stop",
          raw: "STOP",
          usage,
        },
      ])
    }),
  )

  it.effect("assigns unique ids to separated reasoning blocks", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        {
          candidates: [
            {
              content: {
                role: "model",
                parts: [{ text: "A", thought: true, thoughtSignature: "reasoning_sig_a" }],
              },
            },
          ],
        },
        {
          candidates: [
            {
              content: { role: "model", parts: [{ text: "X", thoughtSignature: "text_sig_x" }] },
            },
          ],
        },
        {
          candidates: [
            {
              content: {
                role: "model",
                parts: [{ text: "B", thought: true, thoughtSignature: "reasoning_sig_b" }],
              },
            },
          ],
        },
        {
          candidates: [
            {
              content: { role: "model", parts: [{ text: "Y", thoughtSignature: "text_sig_y" }] },
              finishReason: "STOP",
            },
          ],
        },
      )
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))
      const starts = response.events.filter((event) => event.type === "reasoning-start")
      const deltas = response.events.filter((event) => event.type === "reasoning-delta")
      const ends = response.events.filter((event) => event.type === "reasoning-end")

      expect(starts.map((event) => event.id)).toEqual(["reasoning-0", "reasoning-1"])
      expect(starts[0]?.id).not.toBe(starts[1]?.id)
      expect(deltas.map((event) => ({ id: event.id, text: event.text }))).toEqual([
        { id: "reasoning-0", text: "A" },
        { id: "reasoning-1", text: "B" },
      ])
      expect(ends.map((event) => event.id)).toEqual(["reasoning-0", "reasoning-1"])
      expect(response.events.filter((event) => event.type === "text-start").map((event) => event.id)).toEqual([
        "text-0",
        "text-1",
      ])
      expect(response.events.filter((event) => event.type === "text-delta").map((event) => event.id)).toEqual([
        "text-0",
        "text-1",
      ])
      expect(response.events.filter((event) => event.type === "text-end").map((event) => event.id)).toEqual([
        "text-0",
        "text-1",
      ])
      expect(response.message.content).toEqual([
        {
          type: "reasoning",
          text: "A",
          native: { google: { thoughtSignature: "reasoning_sig_a" } },
        },
        {
          type: "text",
          text: "X",
          native: { google: { thoughtSignature: "text_sig_x" } },
        },
        {
          type: "reasoning",
          text: "B",
          native: { google: { thoughtSignature: "reasoning_sig_b" } },
        },
        {
          type: "text",
          text: "Y",
          native: { google: { thoughtSignature: "text_sig_y" } },
        },
      ])
    }),
  )

  it.effect("ignores unknown response parts", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              candidates: [
                {
                  content: {
                    role: "model",
                    parts: [
                      { text: "Hello " },
                      { executableCode: { language: "PYTHON", code: "print('ignored')" } },
                      { text: "world" },
                    ],
                  },
                  finishReason: "STOP",
                },
              ],
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello world")
      expect(response.finish).toEqual({ reason: "stop", raw: "STOP" })
    }),
  )

  it.effect("rejects malformed recognized response parts", () =>
    Effect.gen(function* () {
      const error = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              candidates: [{ content: { role: "model", parts: [{ text: 42 }] } }],
            }),
          ),
        ),
        Effect.flip,
      )

      expect(error).toBeInstanceOf(AIError)
      expect(error.reason).toMatchObject({ _tag: "InvalidOutput" })
      expect(error.message).toContain("Invalid google/generate-content stream event")
    }),
  )

  it.effect("preserves thoughtSignature for reasoning and tool-call continuation", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: {
              role: "model",
              parts: [
                { text: "thinking", thought: true },
                { text: "", thought: true, thoughtSignature: "thought_sig" },
                {
                  functionCall: { id: "provider_call", name: "lookup", args: { query: "weather" } },
                  thoughtSignature: "tool_sig",
                },
              ],
            },
            finishReason: "STOP",
          },
        ],
      })
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))
      const reasoning = response.events.find((event) => event.type === "reasoning-start")
      const reasoningEnd = response.events.find((event) => event.type === "reasoning-end")
      const toolCall = response.events.find((event) => event.type === "tool-call")

      expect(reasoning).toEqual({
        type: "reasoning-start",
        id: "reasoning-0",
        native: undefined,
      })
      expect(reasoningEnd).toEqual({
        type: "reasoning-end",
        id: "reasoning-0",
        native: { google: { thoughtSignature: "thought_sig" } },
      })
      expect(toolCall).toMatchObject({
        id: "provider_call",
        native: { google: { thoughtSignature: "tool_sig" } },
      })
      expect(response.events.findIndex((event) => event.type === "reasoning-end")).toBeLessThan(
        response.events.findIndex((event) => event.type === "tool-call"),
      )

      const prepared = yield* compileRequest(
        ai.request({
          model: gemini3,
          messages: [
            Message.assistant([
              { type: "reasoning", text: "thinking", native: reasoningEnd?.native },
              ToolCallPart.make({
                id: "provider_call",
                name: "lookup",
                input: { query: "weather" },
                native: toolCall?.native,
              }),
            ]),
            Message.tool({
              id: "provider_call",
              name: "lookup",
              result: "done",
              resultType: "text",
            }),
          ],
        }),
      )
      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            { text: "thinking", thought: true, thoughtSignature: "thought_sig" },
            {
              functionCall: { id: "provider_call", name: "lookup", args: { query: "weather" } },
              thoughtSignature: "tool_sig",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                id: "provider_call",
                name: "lookup",
                response: { name: "lookup", content: "done" },
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("preserves thoughtSignature on visible text parts", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: { role: "model", parts: [{ text: "All done.", thoughtSignature: "text_sig" }] },
            finishReason: "STOP",
          },
        ],
      })
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))
      const delta = response.events.find((event) => event.type === "text-delta")
      expect(delta).toMatchObject({
        id: "text-0",
        text: "All done.",
        native: { google: { thoughtSignature: "text_sig" } },
      })

      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.assistant([{ type: "text", text: "All done.", native: delta?.native }])],
        }),
      )
      expect(prepared.body.contents).toEqual([
        { role: "model", parts: [{ text: "All done.", thoughtSignature: "text_sig" }] },
      ])
    }),
  )

  it.effect("flushes a trailing empty signed text part at block close", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: {
              role: "model",
              parts: [{ text: "Working." }, { text: "", thoughtSignature: "tail_sig" }],
            },
            finishReason: "STOP",
          },
        ],
      })
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))
      const delta = response.events.find((event) => event.type === "text-delta")
      const end = response.events.find((event) => event.type === "text-end")

      expect(delta).toMatchObject({ id: "text-0", text: "Working.", native: undefined })
      expect(end).toMatchObject({
        id: "text-0",
        native: { google: { thoughtSignature: "tail_sig" } },
      })
    }),
  )

  it.effect("replays unsigned Gemini 3 tool calls with the validator bypass sentinel", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: gemini3,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "tool_0", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "tool_0", name: "lookup", result: "done", resultType: "text" }),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            {
              functionCall: { id: "tool_0", name: "lookup", args: { query: "weather" } },
              thoughtSignature: "skip_thought_signature_validator",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                id: "tool_0",
                name: "lookup",
                response: { name: "lookup", content: "done" },
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("leaves unsigned parallel calls unchanged after a signed Gemini 3 call", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: gemini3,
          messages: [
            Message.assistant([
              ToolCallPart.make({
                id: "tool_0",
                name: "lookup",
                input: { query: "weather" },
                native: { google: { thoughtSignature: "parallel_signature" } },
              }),
              ToolCallPart.make({ id: "tool_1", name: "lookup", input: { query: "news" } }),
              ToolCallPart.make({ id: "tool_2", name: "lookup", input: { query: "sports" } }),
            ]),
          ],
        }),
      )

      expect(prepared.body.contents[0]).toEqual({
        role: "model",
        parts: [
          {
            functionCall: { id: "tool_0", name: "lookup", args: { query: "weather" } },
            thoughtSignature: "parallel_signature",
          },
          {
            functionCall: { id: "tool_1", name: "lookup", args: { query: "news" } },
            thoughtSignature: undefined,
          },
          {
            functionCall: { id: "tool_2", name: "lookup", args: { query: "sports" } },
            thoughtSignature: undefined,
          },
        ],
      })
    }),
  )

  it.effect("adds the validator bypass sentinel to every call in an unsigned Gemini 3 batch", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: gemini3,
          messages: [
            Message.assistant([
              ToolCallPart.make({ id: "tool_0", name: "lookup", input: { query: "weather" } }),
              ToolCallPart.make({ id: "tool_1", name: "lookup", input: { query: "news" } }),
            ]),
          ],
        }),
      )

      expect(prepared.body.contents[0]).toEqual({
        role: "model",
        parts: [
          {
            functionCall: { id: "tool_0", name: "lookup", args: { query: "weather" } },
            thoughtSignature: "skip_thought_signature_validator",
          },
          {
            functionCall: { id: "tool_1", name: "lookup", args: { query: "news" } },
            thoughtSignature: "skip_thought_signature_validator",
          },
        ],
      })
    }),
  )

  it.effect("emits streamed tool calls and maps finish reason", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: {
              role: "model",
              parts: [{ functionCall: { name: "lookup", args: { query: "weather" } } }],
            },
            finishReason: "STOP",
          },
        ],
        usageMetadata: { promptTokenCount: 5, candidatesTokenCount: 1 },
      })
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))
      const usage = new Usage({
        inputTokens: 5,
        outputTokens: 1,
        nonCachedInputTokens: 5,
        cacheReadInputTokens: undefined,
        reasoningTokens: undefined,
        totalTokens: 6,
        native: { google: { promptTokenCount: 5, candidatesTokenCount: 1 } },
      })

      expect(response.toolCalls[0].id).toMatch(/^tool_[0-9a-zA-Z]+$/)
      expect(response.toolCalls[0]).toMatchObject({
        type: "tool-call",
        name: "lookup",
        input: { query: "weather" },
      })
      expect(response.events).toEqual([
        {
          type: "tool-call",
          id: response.toolCalls[0].id,
          name: "lookup",
          input: { query: "weather" },
          providerExecuted: undefined,
          native: undefined,
        },
        {
          type: "finish",
          reason: "tool-calls",
          raw: "STOP",
          usage,
        },
      ])
    }),
  )

  it.effect("separates text blocks around streamed tool calls", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: {
              role: "model",
              parts: [
                { text: "before" },
                { functionCall: { id: "call_1", name: "lookup", args: { query: "weather" } } },
                { text: "after" },
              ],
            },
            finishReason: "STOP",
          },
        ],
      })
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events.slice(0, 7)).toEqual([
        { type: "text-start", id: "text-0" },
        { type: "text-delta", id: "text-0", text: "before" },
        { type: "text-end", id: "text-0" },
        {
          type: "tool-call",
          id: "call_1",
          name: "lookup",
          input: { query: "weather" },
          providerExecuted: undefined,
          native: undefined,
        },
        { type: "text-start", id: "text-1" },
        { type: "text-delta", id: "text-1", text: "after" },
        { type: "text-end", id: "text-1" },
      ])
      const textStarts = response.events.filter((event) => event.type === "text-start")
      expect(textStarts[0]?.id).not.toBe(textStarts[1]?.id)
      expect(response.message.content).toEqual([
        { type: "text", text: "before" },
        { type: "tool-call", id: "call_1", name: "lookup", input: { query: "weather" } },
        { type: "text", text: "after" },
      ])
      expect(response.finish).toEqual({ reason: "tool-calls", raw: "STOP" })
    }),
  )

  it.effect("defaults omitted function call args to an empty object", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "ping", description: "Ping", inputSchema: { type: "object" } })],
      }).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              candidates: [
                {
                  content: { role: "model", parts: [{ functionCall: { name: "ping" } }] },
                  finishReason: "STOP",
                },
              ],
            }),
          ),
        ),
      )

      expect(response.toolCalls[0].id).toMatch(/^tool_[0-9a-zA-Z]+$/)
      expect(response.toolCalls).toMatchObject([{ type: "tool-call", name: "ping", input: {} }])
    }),
  )

  it.effect("maps tool calls without a finish reason", () =>
    Effect.gen(function* () {
      const toolRequest = {
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }
      for (const finishReason of [undefined, "FINISH_REASON_UNSPECIFIED"] as const) {
        const response = yield* ai.generate(toolRequest).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents({
                candidates: [
                  {
                    content: {
                      role: "model",
                      parts: [{ functionCall: { name: "lookup", args: { query: "weather" } } }],
                    },
                    ...(finishReason ? { finishReason } : {}),
                  },
                ],
                usageMetadata: { promptTokenCount: 5, candidatesTokenCount: 1 },
              }),
            ),
          ),
        )
        expect(response.finish).toEqual({ reason: "tool-calls", raw: undefined })
      }
    }),
  )

  it.effect("assigns unique ids to multiple streamed tool calls", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: {
              role: "model",
              parts: [
                { functionCall: { id: "call_0", name: "lookup", args: { query: "weather" } } },
                { functionCall: { name: "lookup", args: { query: "news" } } },
              ],
            },
            finishReason: "STOP",
          },
        ],
      })
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.toolCalls[0]).toMatchObject({
        type: "tool-call",
        id: "call_0",
        name: "lookup",
        input: { query: "weather" },
      })
      expect(response.toolCalls[1]).toMatchObject({
        type: "tool-call",
        name: "lookup",
        input: { query: "news" },
      })
      expect(response.toolCalls[1].id).toMatch(/^tool_[0-9a-zA-Z]+$/)
      expect(response.toolCalls[0].id).not.toBe(response.toolCalls[1].id)
      expect(response.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "tool-calls",
        raw: "STOP",
      })
    }),
  )

  it.effect("replaces repeated supplier ids with fresh fallback ids", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: {
              role: "model",
              parts: [
                { functionCall: { id: "dup_call", name: "lookup", args: { query: "weather" } } },
                { functionCall: { id: "dup_call", name: "lookup", args: { query: "news" } } },
              ],
            },
            finishReason: "STOP",
          },
        ],
      })
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))

      expect(response.toolCalls[0]).toMatchObject({
        id: "dup_call",
        native: undefined,
      })
      expect(response.toolCalls[1].id).toMatch(/^tool_[0-9a-zA-Z]+$/)
      expect(response.toolCalls[1].id).not.toBe(response.toolCalls[0].id)
    }),
  )

  it.effect("assigns distinct unique fallback ids across separate requests", () =>
    Effect.gen(function* () {
      const body = sseEvents({
        candidates: [
          {
            content: {
              role: "model",
              parts: [{ functionCall: { name: "lookup", args: { query: "weather" } } }],
            },
            finishReason: "STOP",
          },
        ],
      })
      const req = {
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }
      const first = yield* generateResponse(req).pipe(Effect.provide(fixedResponse(body)))
      const second = yield* generateResponse(req).pipe(Effect.provide(fixedResponse(body)))

      expect(first.toolCalls[0].id).toMatch(/^tool_[0-9a-zA-Z]+$/)
      expect(second.toolCalls[0].id).toMatch(/^tool_[0-9a-zA-Z]+$/)
      expect(first.toolCalls[0].id).not.toBe(second.toolCalls[0].id)
    }),
  )

  it.effect("maps length and content-filter finish reasons", () =>
    Effect.gen(function* () {
      const length = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({ candidates: [{ content: { role: "model", parts: [] }, finishReason: "MAX_TOKENS" }] }),
          ),
        ),
      )
      const filtered = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(sseEvents({ candidates: [{ content: { role: "model", parts: [] }, finishReason: "SAFETY" }] })),
        ),
      )

      expect(length.events.map((event) => event.type)).toEqual(["finish"])
      expect(length.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "length",
        raw: "MAX_TOKENS",
      })
      expect(filtered.events.map((event) => event.type)).toEqual(["finish"])
      expect(filtered.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "content-filter",
        raw: "SAFETY",
      })
    }),
  )

  it.effect("preserves candidate-less prompt safety blocks as content-filter outcomes", () =>
    Effect.gen(function* () {
      const blocked = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              promptFeedback: {
                blockReason: "FUTURE_SAFETY_REASON",
                blockReasonMessage: "Prompt blocked",
                safetyRatings: [{ category: "HARM_CATEGORY_HARASSMENT", blocked: true }],
              },
            }),
          ),
        ),
      )
      const blockedWithUsage = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { promptFeedback: { blockReason: "SAFETY" } },
                { usageMetadata: { promptTokenCount: 7, totalTokenCount: 7 } },
              ),
            ),
          ),
        )

      expect(blocked.events.map((event) => event.type)).toEqual(["finish"])
      expect(blocked.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "content-filter",
        raw: "FUTURE_SAFETY_REASON",
        native: {
          google: {
            promptFeedback: {
              blockReason: "FUTURE_SAFETY_REASON",
              blockReasonMessage: "Prompt blocked",
              safetyRatings: [{ category: "HARM_CATEGORY_HARASSMENT", blocked: true }],
            },
          },
        },
      })
      expect(blockedWithUsage.finish).toEqual({ reason: "content-filter", raw: "SAFETY" })
      expect(blockedWithUsage.usage).toMatchObject({ inputTokens: 7, totalTokens: 7 })
    }),
  )

  it.effect("preserves blocking finishes and rejects invalid-output finish reasons", () =>
    Effect.gen(function* () {
      const reasons = [
        ["MODEL_ARMOR", "content-filter"],
        ["IMAGE_PROHIBITED_CONTENT", "content-filter"],
        ["IMAGE_RECITATION", "content-filter"],
        ["LANGUAGE", "content-filter"],
        ["IMAGE_OTHER", "unknown"],
      ] as const

      for (const [raw, normalized] of reasons) {
        const response = yield* ai
          .generate(request)
          .pipe(
            Effect.provide(
              fixedResponse(sseEvents({ candidates: [{ content: { role: "model", parts: [] }, finishReason: raw }] })),
            ),
          )
        expect(response.finish).toEqual({ reason: normalized, raw })
      }

      for (const raw of [
        "MALFORMED_FUNCTION_CALL",
        "UNEXPECTED_TOOL_CALL",
        "NO_IMAGE",
        "TOO_MANY_TOOL_CALLS",
        "MISSING_THOUGHT_SIGNATURE",
        "MALFORMED_RESPONSE",
      ]) {
        const event = { candidates: [{ finishReason: raw, finishMessage: "Provider detail" }], responseId: "failure" }
        const error = yield* ai.generate(request).pipe(Effect.provide(fixedResponse(sseEvents(event))), Effect.flip)
        const recoverable =
          raw === "MALFORMED_RESPONSE" || raw === "MALFORMED_FUNCTION_CALL" || raw === "UNEXPECTED_TOOL_CALL"
        expect(error).toMatchObject({
          _tag: "AI.Error",
          reason: {
            _tag: recoverable ? "Provider" : "InvalidOutput",
            body: JSON.stringify(event),
            http: { status: 200 },
          },
          message: `Gemini stopped with ${raw}`,
        })
        expect(error.isRetryable).toBe(recoverable)
      }
    }),
  )

  it.effect("leaves total usage undefined when component counts are missing", () =>
    Effect.gen(function* () {
      const response = yield* ai
        .generate(request)
        .pipe(Effect.provide(fixedResponse(sseEvents({ usageMetadata: { thoughtsTokenCount: 1 } }))))

      expect(response.usage).toMatchObject({ reasoningTokens: 1 })
      expect(response.usage?.totalTokens).toBeUndefined()
    }),
  )

  it.effect("survives explicit null usage counts", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { candidates: [{ content: { role: "model", parts: [{ text: "Hi" }] } }] },
              { usageMetadata: { promptTokenCount: null, toolUsePromptTokenCount: null, candidatesTokenCount: 5 } },
            ),
          ),
        ),
      )

      expect(response.text).toBe("Hi")
      expect(response.usage).toMatchObject({ outputTokens: 5, totalTokens: 5 })
      expect(response.usage?.inputTokens).toBeUndefined()
      expect(response.usage?.nonCachedInputTokens).toBeUndefined()
      expect(response.usage?.cacheReadInputTokens).toBeUndefined()
      expect(response.usage?.reasoningTokens).toBeUndefined()
    }),
  )

  it.effect("survives null candidates, content, parts, and finish reason", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { candidates: null },
              { candidates: [{ content: { role: "model", parts: null } }] },
              { candidates: [{ content: null, finishReason: null }] },
              {
                candidates: [{ content: { role: "model", parts: [{ text: "Hello" }] }, finishReason: "STOP" as const }],
              },
            ),
          ),
        ),
      )

      expect(response.text).toBe("Hello")
      expect(response.finish).toEqual({ reason: "stop", raw: "STOP" })
    }),
  )

  it.effect("treats a null thought flag on a text part as visible output", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              candidates: [
                { content: { role: "model", parts: [{ text: "Visible", thought: null }] }, finishReason: "STOP" },
              ],
            }),
          ),
        ),
      )
      const reasoningStart = response.events.find((event) => event.type === "reasoning-start")

      expect(reasoningStart).toBeUndefined()
      expect(response.reasoning ?? "").toBe("")
      expect(response.text).toBe("Visible")
    }),
  )

  it.effect("fails invalid stream events", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(Effect.provide(fixedResponse(sseRaw("data: {not json}"))), Effect.flip)

      expect(error).toBeInstanceOf(AIError)
      expect(error.reason).toMatchObject({ _tag: "InvalidOutput" })
      expect(error.message).toContain("Invalid google/generate-content stream event")
    }),
  )

  it.effect("replays generated assistant media as model inline data", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Draw a cat"),
            Message.assistant([
              { type: "text", text: "Here you go." },
              {
                type: "media",
                media: Media.base64("AAECAw==", "image/png"),
                native: { google: { thoughtSignature: "sig_1" } },
              },
            ]),
            Message.user("Now make it orange"),
          ],
        }),
      )

      expect(prepared.body.contents[1]).toEqual({
        role: "model",
        parts: [
          { text: "Here you go." },
          { inlineData: { mimeType: "image/png", data: "AAECAw==" }, thoughtSignature: "sig_1" },
        ],
      })
    }),
  )
})

describe("Gemini response continuation", () => {
  const continuedRequest = ai.request({
    model: geminiModel("gemini-test"),
    prompt: "Count.",
    tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
  })

  // Serves one scripted SSE body per request, or a body whose connection drops after it, and records every sent body.
  const scripted = (responses: ReadonlyArray<string | { readonly dropped: string } | ReadableStream<Uint8Array>>) => {
    const bodies: Array<Record<string, unknown>> = []
    const layer = dynamicResponse((input) =>
      Effect.sync(() => {
        bodies.push(JSON.parse(input.text))
        const response = responses[bodies.length - 1]
        if (typeof response === "string" || response instanceof ReadableStream)
          return input.respond(response, { headers: { "content-type": "text/event-stream" } })
        let sent = false
        return input.respond(
          new ReadableStream({
            pull(controller) {
              if (sent) return controller.error(new Error("connection reset"))
              sent = true
              controller.enqueue(new TextEncoder().encode(response.dropped))
            },
          }),
          { headers: { "content-type": "text/event-stream" } },
        )
      }),
    )
    return { bodies, layer }
  }
  const chunks = (...values: ReadonlyArray<unknown>) =>
    values.map((value) => sseRaw(`data: ${JSON.stringify(value)}`)).join("")

  const text = (value: string, extra: Record<string, unknown> = {}) => ({
    candidates: [{ content: { role: "model", parts: [{ text: value }] }, ...extra }],
  })
  const continuation = (token?: string) => ({
    candidates: [
      { content: { role: "model", parts: [{ text: "" }] }, finishReason: "CONTINUATION", continuationToken: token },
    ],
  })

  it.effect("stitches text split across three requests into one block", () =>
    Effect.gen(function* () {
      const server = scripted([
        sseEvents(
          {
            candidates: [
              { content: { role: "model", parts: [{ text: "plan", thought: true, thoughtSignature: "sig_1" }] } },
            ],
          },
          text("THIRTEEN THOUSAND TWO"),
          continuation("token-1"),
        ),
        sseEvents(
          text(" HUNDRED SEVEN"),
          // The finishing chunk's token supersedes an earlier checkpoint's.
          text("TY-TWO", { continuationToken: "checkpoint" }),
          continuation("token-2"),
        ),
        sseEvents(text(" DONE", { finishReason: "STOP" })),
      ])
      const response = yield* generateResponse(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.text).toBe("THIRTEEN THOUSAND TWO HUNDRED SEVENTY-TWO DONE")
      expect(response.reasoning).toBe("plan")
      expect(response.events.filter((event) => event.type !== "text-delta").map((event) => event.type)).toEqual([
        "reasoning-start",
        "reasoning-delta",
        "reasoning-end",
        "text-start",
        "text-end",
        "finish",
      ])
      expect(response.events.find((event) => event.type === "reasoning-end")).toMatchObject({
        native: { google: { thoughtSignature: "sig_1" } },
      })
      expect(response.finish).toEqual({ reason: "stop", raw: "STOP" })
      expect(server.bodies).toHaveLength(3)
      expect(server.bodies[0]).not.toHaveProperty("continuationToken")
      expect(server.bodies[1]).toEqual({ ...server.bodies[0], continuationToken: "token-1" })
      expect(server.bodies[2]).toEqual({ ...server.bodies[0], continuationToken: "token-2" })
    }),
  )

  it.effect("finishes with a signed tool call from a later request", () =>
    Effect.gen(function* () {
      const server = scripted([
        sseEvents(text("Looking"), continuation("token-1")),
        sseEvents({
          candidates: [
            {
              content: {
                role: "model",
                parts: [
                  { text: " it up." },
                  { functionCall: { id: "call_1", name: "lookup", args: {} }, thoughtSignature: "call_sig" },
                ],
              },
              finishReason: "STOP",
            },
          ],
        }),
      ])
      const response = yield* generateResponse(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.text).toBe("Looking it up.")
      expect(response.events.filter((event) => event.type === "text-start")).toHaveLength(1)
      expect(response.events.find((event) => event.type === "tool-call")).toMatchObject({
        id: "call_1",
        native: { google: { thoughtSignature: "call_sig" } },
      })
      expect(response.finish).toEqual({ reason: "tool-calls", raw: "STOP" })
    }),
  )

  it.effect("forgets a block once the resumed request finishes", () =>
    Effect.gen(function* () {
      const server = scripted([
        sseEvents(text("THIRTEEN", { continuationToken: "checkpoint-1" }), {
          promptFeedback: { blockReason: "OTHER" },
        }),
        sseEvents(text(" THOUSAND", { finishReason: "STOP" })),
      ])
      const response = yield* generateResponse(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.text).toBe("THIRTEEN THOUSAND")
      expect(response.finish).toEqual({ reason: "stop", raw: "STOP" })
      expect(response.events.filter((event) => event.type === "finish").map((event) => event.native)).toEqual([
        undefined,
      ])
    }),
  )

  it.effect("resumes a dropped stream from its latest checkpoint", () =>
    Effect.gen(function* () {
      const server = scripted([
        { dropped: chunks(text("THIRTEEN"), text(" THOUSAND", { continuationToken: "checkpoint-1" })) },
        sseEvents(text(" TWO", { finishReason: "STOP" })),
      ])
      const response = yield* generateResponse(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.text).toBe("THIRTEEN THOUSAND TWO")
      expect(response.finish).toEqual({ reason: "stop", raw: "STOP" })
      expect(server.bodies[1]).toEqual({ ...server.bodies[0], continuationToken: "checkpoint-1" })
    }),
  )

  it.effect("counts the usage of a dropped request once resumed", () =>
    Effect.gen(function* () {
      const server = scripted([
        {
          dropped: chunks(
            { ...text("THIRTEEN"), usageMetadata: { promptTokenCount: 120, candidatesTokenCount: 5 } },
            {
              ...text(" THOUSAND", { continuationToken: "checkpoint-1" }),
              usageMetadata: { promptTokenCount: 142, candidatesTokenCount: 32768, totalTokenCount: 32910 },
            },
          ),
        },
        sseEvents({
          ...text(" TWO", { finishReason: "STOP" }),
          usageMetadata: { promptTokenCount: 32910, candidatesTokenCount: 100, totalTokenCount: 33010 },
        }),
      ])
      const response = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.usage).toEqual(
        new Usage({
          inputTokens: 142,
          outputTokens: 32868,
          nonCachedInputTokens: 142,
          totalTokens: 33010,
          native: {
            google: {
              promptTokenCount: 33052,
              candidatesTokenCount: 32868,
              totalTokenCount: 65920,
              requests: 2,
            },
          },
        }),
      )
    }),
  )

  it.effect("continues a stream that ends at a checkpoint without finishing", () =>
    Effect.gen(function* () {
      const server = scripted([
        sseEvents(text("THIRTEEN", { continuationToken: "checkpoint-1" })),
        sseEvents(text(" THOUSAND", { finishReason: "STOP" })),
      ])
      const response = yield* generateResponse(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.text).toBe("THIRTEEN THOUSAND")
      expect(server.bodies[1]).toEqual({ ...server.bodies[0], continuationToken: "checkpoint-1" })
    }),
  )

  it.effect("fails a stream dropped before any checkpoint", () =>
    Effect.gen(function* () {
      const server = scripted([{ dropped: chunks(text("Partial")) }])
      const error = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer), Effect.flip)

      expect(error.reason._tag).toBe("Network")
      expect(server.bodies).toHaveLength(1)
    }),
  )

  it.effect("does not resume a response cut off by its own timeout", () =>
    Effect.gen(function* () {
      const stalled = yield* Deferred.make<void>()
      let sent = false
      const server = scripted([
        new ReadableStream({
          pull(controller) {
            if (sent) return new Promise<void>(() => Deferred.doneUnsafe(stalled, Effect.void))
            sent = true
            controller.enqueue(
              new TextEncoder().encode(chunks(text("THIRTEEN", { continuationToken: "checkpoint-1" }))),
            )
          },
        }),
      ])
      const fiber = yield* ai
        .generate({
          ...continuedRequest,
          http: { ...continuedRequest.http, timeout: 1_000 },
        })
        .pipe(Effect.provide(server.layer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(stalled)
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Timeout" })
      expect(server.bodies).toHaveLength(1)
    }),
  )

  it.effect("fails a continuation without a token", () =>
    Effect.gen(function* () {
      const server = scripted([sseEvents(text("Partial"), continuation())])
      const error = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer), Effect.flip)

      expect(error).toMatchObject({
        reason: { _tag: "InvalidOutput", http: { status: 200 } },
        message: "Gemini continued the response without a token",
      })
      expect(server.bodies).toHaveLength(1)
    }),
  )

  it.effect("ignores an empty continuation token", () =>
    Effect.gen(function* () {
      const emptyContinuation = scripted([
        sseEvents(text("Partial"), continuation("")),
        sseEvents(text(" DONE", { finishReason: "STOP" })),
      ])
      const continuationError = yield* ai
        .generate(continuedRequest)
        .pipe(Effect.provide(emptyContinuation.layer), Effect.flip)

      expect(continuationError).toMatchObject({
        reason: { _tag: "InvalidOutput", http: { status: 200 } },
        message: "Gemini continued the response without a token",
      })
      expect(emptyContinuation.bodies).toHaveLength(1)

      const emptyDrop = scripted([
        { dropped: chunks(text("Partial", { continuationToken: "" })) },
        sseEvents(text(" DONE", { finishReason: "STOP" })),
      ])
      const dropError = yield* ai.generate(continuedRequest).pipe(Effect.provide(emptyDrop.layer), Effect.flip)

      expect(dropError.reason._tag).toBe("Network")
      expect(emptyDrop.bodies).toHaveLength(1)
    }),
  )

  it.effect("stops when a continuation hop repeats its own start token", () =>
    Effect.gen(function* () {
      const server = scripted([
        sseEvents(text("A"), continuation("repeat")),
        sseEvents(continuation("repeat")),
        sseEvents(text("B", { finishReason: "STOP" })),
      ])
      const error = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies.map((body) => body.continuationToken)).toEqual([undefined, "repeat"])
      expect(error.reason).toMatchObject({
        _tag: "Provider",
        problem: "incomplete-stream",
        message: "Gemini continued the response with a repeated token",
      })
      expect(error.isRetryable).toBe(true)
    }),
  )

  it.effect("reconnects three times without progress on drops and surfaces the last disconnect", () =>
    Effect.gen(function* () {
      const stalled = sseEvents(text("", { continuationToken: "repeat" }))
      const server = scripted([
        sseEvents(continuation("repeat")),
        { dropped: chunks(text("", { continuationToken: "repeat" })) },
        stalled,
        { dropped: chunks(text("", { continuationToken: "repeat" })) },
        stalled,
        sseEvents(text("DONE", { finishReason: "STOP" })),
      ])
      const error = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies.map((body) => body.continuationToken)).toEqual([
        undefined,
        "repeat",
        "repeat",
        "repeat",
        "repeat",
      ])
      expect(error.reason).toMatchObject({
        _tag: "Provider",
        problem: "incomplete-stream",
        message: expect.stringContaining("connection reset"),
      })
      expect(error.isRetryable).toBe(true)
    }),
  )

  it.effect("stops after three EOF reconnects without advancing the token", () =>
    Effect.gen(function* () {
      const stalled = sseEvents(text("", { continuationToken: "repeat" }))
      const server = scripted([
        sseEvents(continuation("repeat")),
        stalled,
        stalled,
        stalled,
        stalled,
        sseEvents(text("DONE", { finishReason: "STOP" })),
      ])
      const error = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies.map((body) => body.continuationToken)).toEqual([
        undefined,
        "repeat",
        "repeat",
        "repeat",
        "repeat",
      ])
      expect(error.reason).toMatchObject({
        _tag: "Provider",
        problem: "incomplete-stream",
        message: "Gemini stream ended without advancing its continuation token",
      })
      expect(error.isRetryable).toBe(true)
    }),
  )

  it.effect("resets the reconnect budget after a new checkpoint and keeps advancing tokens", () =>
    Effect.gen(function* () {
      const stall = (token: string) => sseEvents(text("", { continuationToken: token }))
      const server = scripted([
        sseEvents(continuation("t1")),
        stall("t1"),
        { dropped: chunks(text("", { continuationToken: "t1" })) },
        stall("t1"),
        sseEvents(text("A", { continuationToken: "t2" })),
        stall("t2"),
        stall("t2"),
        stall("t2"),
        sseEvents(text("B", { finishReason: "STOP" })),
      ])
      const response = yield* generateResponse(continuedRequest).pipe(Effect.provide(server.layer))

      expect(server.bodies.map((body) => body.continuationToken)).toEqual([
        undefined,
        "t1",
        "t1",
        "t1",
        "t1",
        "t2",
        "t2",
        "t2",
        "t2",
      ])
      expect(response.text).toBe("AB")
      expect(response.finish).toEqual({ reason: "stop", raw: "STOP" })
    }),
  )

  it.effect("does not continue a length finish", () =>
    Effect.gen(function* () {
      const server = scripted([
        sseEvents(text("Partial", { finishReason: "MAX_TOKENS", continuationToken: "token-1" })),
      ])
      const response = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.finish).toEqual({ reason: "length", raw: "MAX_TOKENS" })
      expect(server.bodies).toHaveLength(1)
    }),
  )

  it.effect("reports the first request's input with all output", () =>
    Effect.gen(function* () {
      const usage = [
        { promptTokenCount: 142, toolUsePromptTokenCount: 5, candidatesTokenCount: 32768, totalTokenCount: 32915 },
        { promptTokenCount: 32910, candidatesTokenCount: 32768, totalTokenCount: 65678 },
        {
          promptTokenCount: 65678,
          cachedContentTokenCount: 32911,
          candidatesTokenCount: 32768,
          totalTokenCount: 98446,
        },
        {
          promptTokenCount: 98446,
          cachedContentTokenCount: 65679,
          toolUsePromptTokenCount: 7,
          candidatesTokenCount: 7257,
          totalTokenCount: 105710,
        },
      ]
      const server = scripted([
        sseEvents(
          { ...text("a"), usageMetadata: { promptTokenCount: 120, candidatesTokenCount: 10, totalTokenCount: 130 } },
          { ...continuation("token-1"), usageMetadata: usage[0] },
        ),
        sseEvents({ ...continuation("token-2"), usageMetadata: usage[1] }),
        sseEvents({ ...continuation("token-3"), usageMetadata: usage[2] }),
        sseEvents({ ...text("b", { finishReason: "STOP" }), usageMetadata: usage[3] }),
      ])
      const response = yield* ai.generate(continuedRequest).pipe(Effect.provide(server.layer))

      expect(response.usage).toEqual(
        new Usage({
          inputTokens: 147,
          outputTokens: 105561,
          nonCachedInputTokens: 147,
          totalTokens: 105708,
          native: {
            google: {
              promptTokenCount: 197176,
              toolUsePromptTokenCount: 12,
              cachedContentTokenCount: 98590,
              candidatesTokenCount: 105561,
              totalTokenCount: 302749,
              requests: 4,
            },
          },
        }),
      )
    }),
  )
})

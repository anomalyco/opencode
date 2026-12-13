import { describe, expect } from "bun:test"
import { Effect, Layer, Stream } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { AI, ai, type StreamEvent } from "../src/effect.js"
import * as Anthropic from "../src/providers/anthropic.js"
import * as OpenAICompatible from "../src/providers/openai-compatible.js"
import * as OpenAI from "../src/providers/openai.js"
import * as Google from "../src/providers/google.js"
import * as GoogleInteractions from "../src/providers/google/interactions.js"
import { it } from "./lib/effect.js"

const encoder = new TextEncoder()

interface CassetteFile {
  readonly interactions: ReadonlyArray<{
    readonly transport?: string
    readonly response?: { readonly body?: string }
  }>
}

const loadCassetteBody = async (name: string): Promise<Uint8Array> => {
  const json = (await Bun.file(new URL(`./fixtures/recordings/${name}.json`, import.meta.url)).json()) as CassetteFile
  const http = json.interactions.find((ix) => ix.transport === "http" && typeof ix.response?.body === "string")
  if (!http?.response?.body) throw new Error(`No HTTP body in cassette: ${name}`)
  return encoder.encode(http.response.body)
}

const layerForChunks = (bytes: Uint8Array, chunkSize: number) => {
  const chunks: Uint8Array[] = []
  for (let offset = 0; offset < bytes.byteLength; offset += chunkSize)
    chunks.push(bytes.subarray(offset, Math.min(offset + chunkSize, bytes.byteLength)))
  return AI.layerWith(
    Layer.succeed(
      HttpClient.HttpClient,
      HttpClient.make((request) =>
        Effect.succeed(
          HttpClientResponse.fromWeb(
            request,
            new Response(
              new ReadableStream<Uint8Array>({
                start(controller) {
                  for (const chunk of chunks) controller.enqueue(chunk)
                  controller.close()
                },
              }),
              { status: 200, headers: { "content-type": "text/event-stream; charset=utf-8" } },
            ),
          ),
        ),
      ),
    ),
  )
}

const snapshotEvent = (event: StreamEvent) => ({
  ...(event.type === "tool-input-delta" ? { ...event, input: event.input } : event),
  __keys: Object.keys(event),
})

const cases = [
  {
    name: "anthropic-messages thinking",
    cassette: "alibaba-messages/qwen-3-7-plus-streams-thinking-enabled",
    model: Anthropic.model("claude-sonnet-4-6", { apiKey: "test" }),
    includeRaw: false,
  },
  {
    name: "anthropic-messages thinking with includeRaw",
    cassette: "alibaba-messages/qwen-3-7-plus-streams-thinking-enabled",
    model: Anthropic.model("claude-sonnet-4-6", { apiKey: "test" }),
    includeRaw: true,
  },
  {
    name: "anthropic-messages tool call",
    cassette: "anthropic-compatible-messages/minimax-m3-anthropic-compatible-tool-call",
    model: Anthropic.model("claude-sonnet-4-6", { apiKey: "test" }),
    includeRaw: false,
  },
  {
    name: "openai-chat reasoning",
    cassette: "groq-chat/streams-qwen-parsed-reasoning",
    model: OpenAICompatible.model("qwen/qwen3.6-27b", { apiKey: "test", baseURL: "https://api.groq.com/openai/v1" }),
    includeRaw: false,
  },
  {
    name: "openai-chat reasoning with includeRaw",
    cassette: "groq-chat/streams-qwen-parsed-reasoning",
    model: OpenAICompatible.model("qwen/qwen3.6-27b", { apiKey: "test", baseURL: "https://api.groq.com/openai/v1" }),
    includeRaw: true,
  },
  {
    name: "openai-chat parallel tools",
    cassette: "groq-chat/continues-qwen-parallel-tool-calls",
    model: OpenAICompatible.model("qwen/qwen3.6-27b", { apiKey: "test", baseURL: "https://api.groq.com/openai/v1" }),
    includeRaw: false,
  },
  {
    name: "openai-responses tool loop",
    cassette: "openai-responses/openai-responses-gpt-5-5-tool-loop",
    model: OpenAI.model("gpt-5.5", { apiKey: "test" }),
    includeRaw: false,
  },
  {
    name: "openai-responses reasoning",
    cassette: "openai-responses/openai-responses-gpt-5-5-reasoning",
    model: OpenAI.model("gpt-5.5", { apiKey: "test" }),
    includeRaw: false,
  },
  {
    name: "google-interactions reasoning",
    cassette: "google-interactions/streams-reasoning-and-retains-thought-signatures",
    model: GoogleInteractions.model("gemini-2.5-flash", { apiKey: "test" }),
    includeRaw: false,
  },
  {
    name: "gemini generate-content text",
    cassette: "google-vertex/streams-text",
    model: Google.model("gemini-3.5-flash", { apiKey: "test" }),
    includeRaw: false,
  },
] as const

describe("stream event sequence equivalence", () => {
  for (const item of cases) {
    it.effect(`produces identical event sequences and folded responses across chunk sizes: ${item.name}`, () =>
      Effect.gen(function* () {
        const bytes = yield* Effect.promise(() => loadCassetteBody(item.cassette))
        const collect = (chunkSize: number) => {
          const layer = layerForChunks(bytes, chunkSize)
          return Effect.all({
            events: ai
              .stream({ model: item.model, prompt: "test", includeRaw: item.includeRaw })
              .pipe(
                Stream.runCollect,
                Effect.map((arr) => Array.from(arr, snapshotEvent)),
                Effect.provide(layer),
              ),
            response: ai
              .generate({ model: item.model, prompt: "test", includeRaw: item.includeRaw })
              .pipe(Effect.provide(layer)),
          })
        }

        const small = yield* collect(32)
        const medium = yield* collect(256)
        const whole = yield* collect(bytes.byteLength)

        expect(small.events.length).toBeGreaterThan(0)
        expect(medium.events).toEqual(small.events)
        expect(whole.events).toEqual(small.events)
        expect(medium.response).toEqual(small.response)
        expect(whole.response).toEqual(small.response)
      }),
    )
  }
})
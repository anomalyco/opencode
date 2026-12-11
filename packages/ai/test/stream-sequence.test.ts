import { describe, expect } from "bun:test"
import { Effect, Layer, Schema, Stream } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { AI, ai, type StreamEvent } from "../src/effect.js"
import { Framing } from "../src/route/framing.js"
import { lookupFastDecoder } from "../src/route/fast-stream.js"
import * as Anthropic from "../src/providers/anthropic.js"
import * as OpenAICompatible from "../src/providers/openai-compatible.js"
import * as OpenAI from "../src/providers/openai.js"
import * as Google from "../src/providers/google.js"
import * as GoogleInteractions from "../src/providers/google/interactions.js"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenResponses } from "../src/protocols/open-responses.js"
import { Gemini } from "../src/protocols/gemini.js"
import { GoogleInteractions as GoogleInteractionsProtocol } from "../src/protocols/google-interactions.js"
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
  for (let offset = 0; offset < bytes.byteLength; offset += chunkSize) {
    chunks.push(bytes.subarray(offset, Math.min(offset + chunkSize, bytes.byteLength)))
  }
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
                  for (let i = 0; i < chunks.length; i++) controller.enqueue(chunks[i]!)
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
    it.effect(`produces identical event sequences and folded responses across chunk boundaries: ${item.name}`, () =>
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
            response: ai.generate({ model: item.model, prompt: "test", includeRaw: item.includeRaw }).pipe(
              Effect.provide(layer),
            ),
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

  it.effect("fast decoders match canonical Effect Schema decoding on every cassette frame", () =>
    Effect.gen(function* () {
      const checks = [
        {
          cassette: "alibaba-messages/qwen-3-7-plus-streams-thinking-enabled",
          framing: AnthropicMessages.framing,
          schema: AnthropicMessages.protocol.stream.event,
        },
        {
          cassette: "groq-chat/streams-qwen-parsed-reasoning",
          framing: Framing.sseWithDone,
          schema: OpenAIChat.protocol.stream.event,
        },
        {
          cassette: "openai-responses/openai-responses-gpt-5-5-tool-loop",
          framing: Framing.sse,
          schema: OpenResponses.protocol.stream.event,
        },
        {
          cassette: "google-interactions/streams-reasoning-and-retains-thought-signatures",
          framing: Framing.sse,
          schema: GoogleInteractionsProtocol.protocol.stream.event,
        },
      ] as const

      for (const check of checks) {
        const bytes = yield* Effect.promise(() => loadCassetteBody(check.cassette))
        const frames = yield* check.framing.frame(Stream.fromArray([bytes])).pipe(Stream.runCollect)
        const fast = lookupFastDecoder(check.schema as Schema.Codec<unknown, unknown>)
        const canonical = Schema.decodeUnknownSync(check.schema as Schema.Codec<unknown, unknown>)
        expect(fast).toBeDefined()
        let fastHits = 0
        for (const frame of frames) {
          const fastResult = fast!(frame)
          if (fastResult !== undefined) {
            fastHits += 1
            expect(fastResult.value).toEqual(canonical(frame))
          }
        }
        expect(fastHits).toBeGreaterThan(0)
      }

      // Gemini frames are pre-parsed JSON objects before reaching protocol.stream.event.
      const geminiBytes = yield* Effect.promise(() => loadCassetteBody("google-vertex/streams-text"))
      const geminiFrames = yield* Framing.sse.frame(Stream.fromArray([geminiBytes])).pipe(Stream.runCollect)
      const geminiFast = lookupFastDecoder(Gemini.protocol.stream.event as Schema.Codec<unknown, unknown>)
      const geminiCanonical = Schema.decodeUnknownSync(Gemini.protocol.stream.event as Schema.Codec<unknown, unknown>)
      expect(geminiFast).toBeDefined()
      let geminiHits = 0
      for (const frame of geminiFrames) {
        const parsed = JSON.parse(frame)
        const fastResult = geminiFast!(parsed)
        if (fastResult !== undefined) {
          geminiHits += 1
          expect(fastResult.value).toEqual(geminiCanonical(parsed))
        }
      }
      expect(geminiHits).toBeGreaterThan(0)
    }),
  )
})

import { describe, expect } from "bun:test"
import { Effect, Layer, Schema, Stream } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { AI, ai, type StreamEvent } from "../src/effect.js"
import { Framing } from "../src/route/framing.js"
import { compileSchemaFast } from "../src/route/fast-stream.js"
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
  readonly metadata?: { readonly tags?: ReadonlyArray<string> }
  readonly interactions: ReadonlyArray<{
    readonly transport?: string
    readonly response?: {
      readonly status?: number
      readonly headers?: Readonly<Record<string, string>>
      readonly body?: string
    }
  }>
}

const recordingsDir = new URL("./fixtures/recordings/", import.meta.url).pathname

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

const protocolTargets = [
  {
    tagPrefix: ["protocol:anthropic-messages", "protocol:alibaba-messages", "protocol:meta-messages", "protocol:zai-messages"],
    framing: AnthropicMessages.framing,
    schema: AnthropicMessages.protocol.stream.event as Schema.Codec<unknown, unknown>,
    preParseJson: false,
  },
  {
    tagPrefix: ["protocol:openai-chat", "protocol:openai-compatible-chat", "protocol:alibaba-chat", "protocol:venice-chat", "protocol:zai-chat"],
    framing: Framing.sseWithDone,
    schema: OpenAIChat.protocol.stream.event as Schema.Codec<unknown, unknown>,
    preParseJson: false,
  },
  {
    tagPrefix: ["protocol:open-responses", "protocol:openai-responses", "protocol:alibaba-responses", "protocol:meta-responses", "protocol:xai-responses"],
    framing: Framing.sse,
    schema: OpenResponses.protocol.stream.event as Schema.Codec<unknown, unknown>,
    preParseJson: false,
  },
  {
    tagPrefix: ["protocol:google-interactions"],
    framing: Framing.sse,
    schema: GoogleInteractionsProtocol.protocol.stream.event as Schema.Codec<unknown, unknown>,
    preParseJson: false,
  },
  {
    tagPrefix: ["protocol:gemini"],
    framing: Framing.sse,
    schema: Gemini.protocol.stream.event as Schema.Codec<unknown, unknown>,
    preParseJson: true,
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

  it.effect("SchemaAST-compiled decoder matches canonical Effect Schema across every recorded SSE cassette", () =>
    Effect.gen(function* () {
      const glob = new Bun.Glob("**/*.json")
      const files = Array.from(glob.scanSync({ cwd: recordingsDir })).sort()
      const decoders = protocolTargets.map((target) => ({
        ...target,
        fast: compileSchemaFast(target.schema),
        canonical: Schema.decodeUnknownSync(target.schema),
        hits: 0,
        frames: 0,
      }))

      for (const rel of files) {
        const cassette = (yield* Effect.promise(() => Bun.file(`${recordingsDir}${rel}`).json())) as CassetteFile
        const tags = cassette.metadata?.tags ?? []
        const target = decoders.find((entry) => entry.tagPrefix.some((tag) => tags.includes(tag)))
        if (!target) continue
        expect(target.fast).toBeDefined()

        for (const ix of cassette.interactions) {
          if (ix.transport !== "http" || ix.response?.status !== 200 || typeof ix.response.body !== "string") continue
          const contentType = Object.entries(ix.response.headers ?? {}).find(([k]) => k.toLowerCase() === "content-type")?.[1] ?? ""
          if (!contentType.includes("text/event-stream")) continue

          const rawFrames = yield* target.framing
            .frame(Stream.fromArray([encoder.encode(ix.response.body)]))
            .pipe(Stream.runCollect)
          for (const rawFrame of rawFrames) {
            let input: unknown = rawFrame
            if (target.preParseJson) {
              try {
                input = JSON.parse(rawFrame)
              } catch {
                continue
              }
            }
            target.frames += 1
            const fastResult = target.fast!(input)
            if (fastResult !== undefined) {
              target.hits += 1
              expect(fastResult.value).toEqual(target.canonical(input))
            }
          }
        }
      }

      for (const entry of decoders) {
        expect(entry.frames).toBeGreaterThan(0)
        expect(entry.hits).toBeGreaterThan(0)
      }
    }),
  )

  it.effect("SchemaAST-compiled decoder bails out on strict/malformed inputs so canonical Schema rejects them", () =>
    Effect.sync(() => {
      const geminiFast = compileSchemaFast(Gemini.protocol.stream.event as Schema.Codec<unknown, unknown>)
      expect(geminiFast).toBeDefined()
      // Intentionally strict role literal and explicit null error must bail out to canonical Schema.
      expect(geminiFast!({ candidates: [{ content: { role: "assistant", parts: [] } }] })).toBeUndefined()
      expect(geminiFast!({ error: null })).toBeUndefined()

      const anthropicFast = compileSchemaFast(AnthropicMessages.protocol.stream.event as Schema.Codec<unknown, unknown>)
      expect(anthropicFast).toBeDefined()
      expect(anthropicFast!("not json")).toBeUndefined()
      expect(anthropicFast!('{"type":"content_block_delta","index":"bad"}')).toBeUndefined()

      const responsesFast = compileSchemaFast(OpenResponses.protocol.stream.event as Schema.Codec<unknown, unknown>)
      expect(responsesFast).toBeDefined()
      expect(responsesFast!('{"type":"response.output_text.delta","item_id":null}')).toBeUndefined()

      // Unmodeled Schema options (such as oneOf unions or checked schemas) fall back to canonical Schema.
      expect(compileSchemaFast(Schema.Union([Schema.String, Schema.Literal("a")], { mode: "oneOf" }))).toBeUndefined()
      expect(compileSchemaFast(Schema.Finite)).toBeUndefined()
    }),
  )
})
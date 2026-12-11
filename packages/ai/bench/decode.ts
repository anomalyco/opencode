import { Effect, Layer, Stream } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { AI } from "../src/ai.js"
import { Framing } from "../src/route/framing.js"
import { ResponseFold, StreamEvent } from "../src/schema/index.js"
import * as Anthropic from "../src/providers/anthropic.js"
import * as OpenAICompatible from "../src/providers/openai-compatible.js"
import * as OpenAI from "../src/providers/openai.js"
import * as Google from "../src/providers/google.js"
import * as GoogleInteractions from "../src/providers/google/interactions.js"
import * as text from "../src/text.js"

const encoder = new TextEncoder()

interface CassetteFile {
  readonly interactions: ReadonlyArray<{
    readonly transport?: string
    readonly response?: { readonly body?: string }
  }>
}

const loadCassetteBody = async (name: string): Promise<Uint8Array> => {
  const path = new URL(`../test/fixtures/recordings/${name}.json`, import.meta.url)
  const json = (await Bun.file(path).json()) as CassetteFile
  const http = json.interactions.find((ix) => ix.transport === "http" && typeof ix.response?.body === "string")
  if (!http?.response?.body) throw new Error(`No HTTP body in cassette: ${name}`)
  return encoder.encode(http.response.body)
}

const sliceChunks = (bytes: Uint8Array, chunkSize: number): ReadonlyArray<Uint8Array> => {
  const chunks: Uint8Array[] = []
  for (let offset = 0; offset < bytes.byteLength; offset += chunkSize) {
    chunks.push(bytes.subarray(offset, Math.min(offset + chunkSize, bytes.byteLength)))
  }
  return chunks
}

const staticSseLayer = (chunks: ReadonlyArray<Uint8Array>) =>
  AI.layerWith(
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

const median = (values: ReadonlyArray<number>) => {
  const sorted = [...values].sort((a, b) => a - b)
  const mid = Math.floor(sorted.length / 2)
  return sorted.length % 2 === 0 ? (sorted[mid - 1]! + sorted[mid]!) / 2 : sorted[mid]!
}

const percentile = (values: ReadonlyArray<number>, p: number) => {
  const sorted = [...values].sort((a, b) => a - b)
  const index = Math.min(sorted.length - 1, Math.floor(sorted.length * p))
  return sorted[index]!
}

interface BenchCase {
  readonly name: string
  readonly bytes: number
  readonly run: () => Promise<unknown>
}

const runBench = async (bench: BenchCase, warmup: number, iters: number) => {
  let sink: unknown
  for (let i = 0; i < warmup; i++) sink = await bench.run()
  const samplesUs: number[] = []
  for (let i = 0; i < iters; i++) {
    const start = Bun.nanoseconds()
    sink = await bench.run()
    samplesUs.push((Bun.nanoseconds() - start) / 1000)
  }
  if (!sink && sink !== 0) throw new Error(`Empty result in ${bench.name}`)
  const medUs = median(samplesUs)
  const p95Us = percentile(samplesUs, 0.95)
  const mbps = bench.bytes > 0 ? (bench.bytes / (1024 * 1024)) / (medUs / 1_000_000) : 0
  return { name: bench.name, bytes: bench.bytes, medUs, p95Us, mbps }
}

const args = new Map(
  process.argv.slice(2).map((arg) => {
    const [k, v] = arg.split("=")
    return [k, v ?? "true"] as const
  }),
)
const only = args.get("--only")
const itersArg = args.get("--iters")
const warmupArg = args.get("--warmup")
const iters = itersArg ? Number(itersArg) : 60
const warmup = warmupArg ? Number(warmupArg) : 20

const [anthropicBytes, openaiChatBytes, openaiResponsesBytes, geminiInteractionsBytes, geminiGenerateBytes] =
  await Promise.all([
    loadCassetteBody("alibaba-messages/qwen-3-7-plus-streams-thinking-enabled"),
    loadCassetteBody("groq-chat/streams-qwen-parsed-reasoning"),
    loadCassetteBody("openai-responses/openai-responses-gpt-5-5-tool-loop"),
    loadCassetteBody("google-interactions/streams-reasoning-and-retains-thought-signatures"),
    loadCassetteBody("google-vertex/streams-text"),
  ])

const anthropicChunks = sliceChunks(anthropicBytes, 256)
const openaiChatChunks = sliceChunks(openaiChatBytes, 256)
const openaiResponsesChunks = sliceChunks(openaiResponsesBytes, 256)
const geminiInteractionsChunks = sliceChunks(geminiInteractionsBytes, 256)
const geminiGenerateChunks = sliceChunks(geminiGenerateBytes, 256)

const anthropicModel = Anthropic.model("claude-sonnet-4-6", { apiKey: "bench" })
const openaiChatModel = OpenAICompatible.model("qwen/qwen3.6-27b", {
  apiKey: "bench",
  baseURL: "https://api.groq.com/openai/v1",
})
const openaiResponsesModel = OpenAI.model("gpt-5.5", { apiKey: "bench" })
const geminiInteractionsModel = GoogleInteractions.model("gemini-2.5-flash", { apiKey: "bench" })
const geminiGenerateModel = Google.model("gemini-2.5-flash-image", { apiKey: "bench" })

const anthropicLayer = staticSseLayer(anthropicChunks)
const anthropicWholeLayer = staticSseLayer([anthropicBytes])
const openaiChatLayer = staticSseLayer(openaiChatChunks)
const openaiChatWholeLayer = staticSseLayer([openaiChatBytes])
const openaiResponsesLayer = staticSseLayer(openaiResponsesChunks)
const openaiResponsesWholeLayer = staticSseLayer([openaiResponsesBytes])
const geminiInteractionsLayer = staticSseLayer(geminiInteractionsChunks)
const geminiGenerateLayer = staticSseLayer(geminiGenerateChunks)

const syntheticDeltas: StreamEvent[] = [
  StreamEvent.textStart({ id: "t0" }),
  ...Array.from({ length: 1000 }, (_, i) => StreamEvent.textDelta({ id: "t0", text: `chunk ${i} payload ` })),
  StreamEvent.textEnd({ id: "t0" }),
  StreamEvent.finish({ reason: "stop" }),
]

const cases: BenchCase[] = [
  {
    name: "anthropic_messages/generate_256b",
    bytes: anthropicBytes.byteLength,
    run: () => Effect.runPromise(text.generate({ model: anthropicModel, prompt: "bench" }).pipe(Effect.provide(anthropicLayer))),
  },
  {
    name: "anthropic_messages/generate_1chunk",
    bytes: anthropicBytes.byteLength,
    run: () => Effect.runPromise(text.generate({ model: anthropicModel, prompt: "bench" }).pipe(Effect.provide(anthropicWholeLayer))),
  },
  {
    name: "anthropic_messages/stream",
    bytes: anthropicBytes.byteLength,
    run: () =>
      Effect.runPromise(
        text.stream({ model: anthropicModel, prompt: "bench" }).pipe(Stream.runCount, Effect.provide(anthropicLayer)),
      ),
  },
  {
    name: "openai_chat/generate_256b",
    bytes: openaiChatBytes.byteLength,
    run: () => Effect.runPromise(text.generate({ model: openaiChatModel, prompt: "bench" }).pipe(Effect.provide(openaiChatLayer))),
  },
  {
    name: "openai_chat/generate_1chunk",
    bytes: openaiChatBytes.byteLength,
    run: () => Effect.runPromise(text.generate({ model: openaiChatModel, prompt: "bench" }).pipe(Effect.provide(openaiChatWholeLayer))),
  },
  {
    name: "openai_chat/stream",
    bytes: openaiChatBytes.byteLength,
    run: () =>
      Effect.runPromise(
        text.stream({ model: openaiChatModel, prompt: "bench" }).pipe(Stream.runCount, Effect.provide(openaiChatLayer)),
      ),
  },
  {
    name: "openai_responses/generate_256b",
    bytes: openaiResponsesBytes.byteLength,
    run: () =>
      Effect.runPromise(text.generate({ model: openaiResponsesModel, prompt: "bench" }).pipe(Effect.provide(openaiResponsesLayer))),
  },
  {
    name: "openai_responses/generate_1chunk",
    bytes: openaiResponsesBytes.byteLength,
    run: () =>
      Effect.runPromise(text.generate({ model: openaiResponsesModel, prompt: "bench" }).pipe(Effect.provide(openaiResponsesWholeLayer))),
  },
  {
    name: "openai_responses/stream",
    bytes: openaiResponsesBytes.byteLength,
    run: () =>
      Effect.runPromise(
        text.stream({ model: openaiResponsesModel, prompt: "bench" }).pipe(Stream.runCount, Effect.provide(openaiResponsesLayer)),
      ),
  },
  {
    name: "gemini_interactions/generate",
    bytes: geminiInteractionsBytes.byteLength,
    run: () =>
      Effect.runPromise(
        text.generate({ model: geminiInteractionsModel, prompt: "bench" }).pipe(Effect.provide(geminiInteractionsLayer)),
      ),
  },
  {
    name: "gemini_generate/generate",
    bytes: geminiGenerateBytes.byteLength,
    run: () =>
      Effect.runPromise(
        text.generate({ model: geminiGenerateModel, prompt: "bench" }).pipe(Effect.provide(geminiGenerateLayer)),
      ),
  },
  {
    name: "response_fold/1000_deltas",
    bytes: 0,
    run: async () => {
      let state = ResponseFold.empty()
      for (let i = 0; i < syntheticDeltas.length; i++) state = ResponseFold.reduce(state, syntheticDeltas[i]!)
      return ResponseFold.complete(state)
    },
  },
  {
    name: "sse_framing/openai_chat_256b",
    bytes: openaiChatBytes.byteLength,
    run: () => Effect.runPromise(Framing.sse.frame(Stream.fromIterable(openaiChatChunks)).pipe(Stream.runCount)),
  },
]

const selected = only ? cases.filter((c) => c.name.includes(only)) : cases
if (selected.length === 0) throw new Error(`No benchmarks match --only=${only}`)

const rows = []
for (const c of selected) {
  const r = await runBench(c, warmup, iters)
  rows.push(r)
  const kb = r.bytes > 0 ? `${(r.bytes / 1024).toFixed(1)} KiB` : "1000 deltas"
  const tp = r.bytes > 0 ? `${r.mbps.toFixed(1)} MB/s` : "-"
  console.log(
    `${r.name.padEnd(36)} ${kb.padStart(11)}  median ${r.medUs.toFixed(1).padStart(9)} µs  p95 ${r.p95Us.toFixed(1).padStart(9)} µs  ${tp.padStart(10)}`,
  )
}

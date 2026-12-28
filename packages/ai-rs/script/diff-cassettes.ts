#!/usr/bin/env bun
/**
 * Differential cassette parity check between `@opencode/ai` (TS) and `opencode-ai` (Rust).
 * Replays every shared recording in `packages/ai/test/fixtures/recordings/` (skipping only
 * `examples/providers/custom-api.json`) through both SDKs via stub transports with zero network
 * calls and no golden files.
 *
 * Usage (from `packages/ai-rs`): bun script/diff-cassettes.ts
 */
import path from "node:path"
import { AI, AIError, Media, tool } from "../../ai/src/index.js"
import { cloudflareWorkersAIExtractionModel, Extraction } from "../../ai/src/experimental.js"
import { RequestExecutor } from "../../ai/src/route/executor.js"
import {
  alibaba,
  amazonBedrock,
  anthropic,
  anthropicCompatible,
  assemblyai,
  azure,
  baseten,
  cartesia,
  cerebras,
  cloudflareAIGateway,
  cloudflareWorkersAI,
  cohere,
  deepgram,
  deepinfra,
  digitalocean,
  elevenlabs,
  google,
  googleVertex,
  groq,
  meta,
  minimax,
  mistral,
  moonshot,
  openai,
  openaiCompatible,
  opencode,
  openrouter,
  typesafeAI,
  venice,
  vercelAIGateway,
  xai,
  zai,
} from "../../ai/src/providers.js"

const aiRsRoot = path.resolve(import.meta.dir, "..")
const aiRoot = path.resolve(aiRsRoot, "../ai")
const recordingsDir = path.join(aiRoot, "test/fixtures/recordings")
const { Effect, Schema } = await import(Bun.resolveSync("effect", aiRoot))

const SKIPPED_CASSETTES = new Set(["examples/providers/custom-api.json"])
const STRIP_HEADERS = new Set(["content-encoding", "transfer-encoding", "content-length"])

type HttpIx = {
  transport: "http"
  request: { method: string; url: string; body: string }
  response: { status: number; headers: Record<string, string>; body: string; bodyEncoding?: "text" | "base64" }
}
type WsIx = {
  transport: "websocket"
  events: Array<{ kind: "text" | "binary"; direction: "client" | "server"; body: string }>
}
type Cassette = { version: number; interactions: Array<HttpIx | WsIx> }
type Stub = { status: number; headers: Record<string, string>; body: Uint8Array }
type CallSpec = {
  id: string
  cassette: string
  index: number
  wsTurn?: number
  kind: string
  provider: string
  api?: string
  model: string
  includeRaw?: boolean
  freeformTool?: string
  jobId?: string
  voice?: string
  exampleDecision?: boolean
}

const HOST_PROVIDER: Record<string, string> = {
  "dashscope-intl.aliyuncs.com": "alibaba",
  "api.anthropic.com": "anthropic",
  "api.eu.assemblyai.com": "assemblyai",
  "inference.baseten.co": "baseten",
  "api.cartesia.ai": "cartesia",
  "api.cerebras.ai": "cerebras",
  "api.cohere.ai": "cohere",
  "api.cohere.com": "cohere",
  "api.deepgram.com": "deepgram",
  "api.deepinfra.com": "deepinfra",
  "inference.do-ai.run": "digitalocean",
  "api.elevenlabs.io": "elevenlabs",
  "generativelanguage.googleapis.com": "google",
  "aiplatform.googleapis.com": "google-vertex",
  "api.groq.com": "groq",
  "api.meta.ai": "meta",
  "api.minimax.io": "minimax",
  "api.mistral.ai": "mistral",
  "api.moonshot.ai": "moonshot",
  "api.openai.com": "openai",
  "opencode.ai": "opencode",
  "openrouter.ai": "openrouter",
  "api.typesafe.ai": "typesafe-ai",
  "api.venice.ai": "venice",
  "ai-gateway.vercel.sh": "vercel-ai-gateway",
  "api.x.ai": "xai",
  "api.z.ai": "zai",
}

const key = { apiKey: "fixture" }
const PROVIDERS = {
  alibaba: alibaba({ region: "ap-southeast-1", ...key }),
  "amazon-bedrock": amazonBedrock({ region: "us-east-1", ...key }),
  anthropic: anthropic(key),
  "anthropic-compatible": anthropicCompatible({ baseURL: "https://example.test/v1", ...key }),
  assemblyai: assemblyai(key),
  azure: azure({ resourceName: "fixture", ...key }),
  baseten: baseten(key),
  cartesia: cartesia(key),
  cerebras: cerebras(key),
  "cloudflare-ai-gateway": cloudflareAIGateway({ accountId: "fixture", gatewayId: "fixture", ...key }),
  "cloudflare-workers-ai": cloudflareWorkersAI({ accountId: "fixture", ...key }),
  cohere: cohere(key),
  deepgram: deepgram(key),
  deepinfra: deepinfra(key),
  digitalocean: digitalocean(key),
  elevenlabs: elevenlabs(key),
  google: google(key),
  "google-vertex": googleVertex({ project: "fixture", location: "us-central1", ...key }),
  groq: groq(key),
  meta: meta(key),
  minimax: minimax(key),
  mistral: mistral(key),
  moonshot: moonshot(key),
  openai: openai(key),
  "openai-compatible": openaiCompatible({ baseURL: "https://example.test/v1", ...key }),
  opencode: opencode(key),
  openrouter: openrouter(key),
  "typesafe-ai": typesafeAI(key),
  venice: venice(key),
  "vercel-ai-gateway": vercelAIGateway(key),
  xai: xai(key),
  zai: zai(key),
} as Record<string, Record<string, (...args: unknown[]) => unknown>>

const EXAMPLE_QUESTIONS = [
  { name: "refund", type: "predicate", instructions: "Is the customer asking for a refund?" },
  {
    name: "department",
    type: "choice",
    instructions: "Which team should handle this?",
    choices: [{ value: "billing", description: "Payments and refunds" }, { value: "technical" }],
  },
  {
    name: "urgency",
    type: "score",
    instructions: "How urgent is this?",
    levels: [{ label: "Can wait" }, { label: "Needs prompt attention" }, { label: "Blocking revenue" }],
  },
] as const

const RECORDED_QUESTIONS = [
  {
    name: "department",
    type: "choice",
    instructions: "Which team should handle this support request?",
    choices: [
      { value: "billing", description: "Payments, invoices, refunds, or failed charges" },
      { value: "technical", description: "Bugs, outages, or integrations" },
      { value: "sales", description: "Pricing, upgrades, or new accounts" },
    ],
  },
  {
    name: "urgency",
    type: "score",
    instructions: "How urgent is this support request?",
    levels: [
      { label: "Can wait for normal support" },
      { label: "Needs prompt attention" },
      { label: "Actively blocking revenue" },
    ],
  },
  { name: "refund", type: "predicate", instructions: "Is the customer asking for a refund?" },
] as const

function providerFor(file: string, host: string): string | undefined {
  if (file.startsWith("openai-compatible-chat/")) return "openai-compatible"
  if (file.startsWith("anthropic-compatible-messages/")) return "anthropic-compatible"
  if (file.startsWith("cloudflare-ai-gateway") || host === "gateway.ai.cloudflare.com") return "cloudflare-ai-gateway"
  if (file.startsWith("cloudflare-workers-ai") || host === "api.cloudflare.com") return "cloudflare-workers-ai"
  if (host.endsWith(".azure.com")) return "azure"
  if (host.startsWith("bedrock-runtime.") || host.startsWith("bedrock-mantle.")) return "amazon-bedrock"
  return HOST_PROVIDER[host]
}

function parseModel(ix: HttpIx, pathname: string): string {
  const m =
    pathname.match(/\/models\/([^/:]+)/) ??
    pathname.match(/\/model\/([^/]+)\/converse-stream/) ??
    pathname.match(/\/ai\/run\/(.+)$/)
  if (m) return decodeURIComponent(m[1])
  if (ix.request.body.startsWith("{")) {
    const parsed = JSON.parse(ix.request.body) as { model?: unknown }
    if (typeof parsed.model === "string" && parsed.model.length > 0) return parsed.model
  }
  return "fixture-model"
}

function wsTurns(ix: WsIx): string[][] {
  const turns: string[][] = []
  for (const ev of ix.events) {
    if (ev.direction === "client") {
      turns.push([])
      continue
    }
    if (ev.kind !== "text") continue
    if (turns.length === 0) turns.push([])
    turns[turns.length - 1].push(ev.body)
  }
  return turns.filter((t) => t.length > 0)
}

function classifyHttp(file: string, cassette: string, index: number, ix: HttpIx): CallSpec[] | "skip" {
  const url = new URL(ix.request.url)
  const p = url.pathname
  const method = ix.request.method
  const ct = (ix.response.headers["content-type"] ?? ix.response.headers["Content-Type"] ?? "").split(";")[0].trim()
  if (method === "DELETE" || p === "/v2/upload" || (method === "GET" && ct === "video/mp4")) return "skip"

  const provider = providerFor(file, url.host)
  if (!provider) throw new Error(`Unmapped host ${url.host} in ${file}#${index}`)
  const base = { id: `${file}#${index}`, cassette, index, provider, model: parseModel(ix, p) }
  const jobId = decodeURIComponent(p.split("/").filter(Boolean).pop() ?? "job-1")
  const poll = (prefix: string, api?: string): CallSpec[] => [
    { ...base, id: `${base.id}:status`, kind: `${prefix}-status`, api, jobId },
    { ...base, id: `${base.id}:result`, kind: `${prefix}-result`, api, jobId },
  ]
  const isSse = ct === "text/event-stream"

  if (file.startsWith("cloudflare-workers-ai-extraction/")) return [{ ...base, kind: "extraction" }]
  if (file.startsWith("cloudflare-workers-ai-images/") || file.startsWith("google-images/"))
    return [{ ...base, kind: "image" }]
  if (p.endsWith("/decisions") || p.endsWith("/systemone") || p.endsWith("/ai/run")) {
    return [{ ...base, kind: "decision", exampleDecision: file === "examples/media/decisions.json" }]
  }
  if (p.endsWith("/embeddings") || p.endsWith(":batchEmbedContents") || p.endsWith(":predict"))
    return [{ ...base, kind: "embedding" }]
  if (p.endsWith("/responses/compact")) return [{ ...base, kind: "compact", api: "responses" }]
  if (file === "examples/compaction/checkpoint.json" && index === 0)
    return [{ ...base, kind: "compact-checkpoint", api: "responses" }]
  if (
    p.endsWith("/images/generations") ||
    p.endsWith("/images/edits") ||
    p.endsWith("/image_generation") ||
    p.includes("/services/aigc/")
  ) {
    return [{ ...base, kind: isSse ? "image-stream" : "image" }]
  }
  if (file.startsWith("google-interactions-images/") || file === "examples/media/google-interactions-image.json") {
    const api = "interactions-images"
    if (p.endsWith("/cancel")) return [{ ...base, kind: "image-cancel", api, jobId: p.split("/").at(-2) }]
    return method === "POST" ? [{ ...base, kind: "image-start", api }] : poll("image", api)
  }
  if (file.startsWith("google-interactions-video/") || p.includes("/videos") || p.includes("video_generation")) {
    return method === "POST" ? [{ ...base, kind: "video-start" }] : poll("video")
  }
  if (p.startsWith("/v2/transcript")) {
    return method === "POST" ? [{ ...base, kind: "transcription-start" }] : poll("transcription")
  }
  if (
    p.endsWith("/audio/speech") ||
    p.startsWith("/tts/") ||
    p === "/v1/speak" ||
    p.startsWith("/v1/text-to-speech/") ||
    file.startsWith("google-speech/")
  ) {
    const streaming = isSse || p.includes("/stream") || ct === "audio/l16"
    return [
      { ...base, kind: streaming ? "speech-stream" : "speech", voice: provider === "deepgram" ? undefined : "alloy" },
    ]
  }
  if (
    p.endsWith("/audio/transcriptions") ||
    p === "/v1/listen" ||
    p === "/v1/speech-to-text" ||
    file.startsWith("google-transcription/")
  ) {
    return [{ ...base, kind: isSse ? "transcription-stream" : "transcription" }]
  }

  const api = p.endsWith("/converse-stream")
    ? "converse"
    : p.endsWith("/v2/chat")
      ? "cohere-chat"
      : p.endsWith("/chat/completions")
        ? provider === "mistral"
          ? "mistral-chat"
          : "chat-completions"
        : p.endsWith("/responses")
          ? "responses"
          : p.endsWith("/messages")
            ? "messages"
            : p.endsWith(":streamGenerateContent")
              ? "generate-content"
              : p.endsWith("/interactions")
                ? "interactions"
                : undefined
  if (!api) throw new Error(`Unclassified interaction ${file}#${index}: ${method} ${ix.request.url} (${ct})`)

  const calls: CallSpec[] = [{ ...base, kind: "language", api, includeRaw: file === "examples/basics/raw-events.json" }]
  if (file.includes("freeform") && ix.request.body.startsWith("{")) {
    const body = JSON.parse(ix.request.body) as { tools?: Array<{ type?: string; name?: string }> }
    const custom = body.tools?.find((t) => t.type === "custom" && t.name)
    if (custom?.name)
      calls.push({ ...base, id: `${base.id}:freeform`, kind: "language", api, freeformTool: custom.name })
  }
  return calls
}

function stubFor(cassette: Cassette, spec: CallSpec): Stub {
  const ix = cassette.interactions[spec.index]
  if (ix.transport === "websocket") {
    const sse = wsTurns(ix)
      [spec.wsTurn ?? 0].map(
        (f) =>
          `${f
            .split("\n")
            .map((l) => `data: ${l}\n`)
            .join("")}\n`,
      )
      .join("")
    return { status: 200, headers: { "content-type": "text/event-stream" }, body: new TextEncoder().encode(sse) }
  }
  const headers = Object.fromEntries(
    Object.entries(ix.response.headers).filter(([k]) => !STRIP_HEADERS.has(k.toLowerCase())),
  )
  const body =
    ix.response.bodyEncoding === "base64"
      ? Uint8Array.from(Buffer.from(ix.response.body, "base64"))
      : new TextEncoder().encode(ix.response.body)
  return { status: ix.response.status, headers, body }
}

function serError(err: unknown): Record<string, unknown> {
  if (!(err instanceof AIError)) throw err
  const r = err.reason as unknown as Record<string, unknown>
  const out: Record<string, unknown> = {
    tag: err.reason._tag,
    message: err.message,
    isRetryable: err.isRetryable,
    isContextOverflow: err.reason._tag === "ContextOverflow",
    status: err.status,
    code: r.code,
    body: r.body,
    retryAfterMs: err.retryAfterMs,
    parameter: r.parameter,
    problem: r.problem,
    route: r.route,
    rateLimit: r.rateLimit,
    partial: err.partial,
    state: r.state,
    jobId: r.jobId,
  }
  return Object.fromEntries(Object.entries(out).filter(([, v]) => v !== undefined))
}

const serStatus = (v: unknown) => {
  const s = v as Record<string, unknown>
  return s.status === "failed" ? { status: "failed", error: serError(s.error) } : s
}

async function drain(iter: AsyncIterable<unknown>): Promise<unknown> {
  const events: unknown[] = []
  try {
    for await (const ev of iter) events.push(ev)
    return { events }
  } catch (err) {
    return { events, error: serError(err) }
  }
}

async function wrap(p: Promise<unknown>, map?: (v: unknown) => unknown): Promise<unknown> {
  try {
    const v = await p
    return { ok: map ? map(v) : v }
  } catch (err) {
    return { error: serError(err) }
  }
}

async function runTsCall(
  client: ReturnType<typeof AI.make>,
  stubFetch: typeof globalThis.fetch,
  spec: CallSpec,
): Promise<unknown> {
  if (spec.kind === "extraction") {
    const eff = Extraction.generate({
      model: cloudflareWorkersAIExtractionModel(spec.model, { accountId: "fixture", apiKey: "fixture" }),
      input: "hi",
      fields: {
        invoiceNumber: { type: "text" },
        dueDate: { type: "date" },
        total: { type: "number" },
        contacts: { type: "list", items: "text" },
        poNumber: { type: "text" },
      },
    }).pipe(Effect.provide(RequestExecutor.fetchHttpWith(stubFetch)))
    return wrap(Effect.runPromise(eff))
  }
  const opts = spec.api ? { api: spec.api } : undefined
  const job = spec.jobId ?? "job-1"
  const pick = (method: string) => PROVIDERS[spec.provider][method](spec.model, opts) as never
  const audio = Media.bytes(new Uint8Array(4), "audio/mpeg")
  switch (spec.kind) {
    case "language": {
      const tools = spec.freeformTool
        ? [
            tool({
              name: spec.freeformTool,
              description: "freeform",
              input: Schema.Struct({ input: Schema.String }),
              freeform: { type: "text" },
            }),
          ]
        : undefined
      return drain(client.stream({ model: pick("model"), prompt: "hi", includeRaw: spec.includeRaw, tools }))
    }
    case "compact":
      return wrap(client.compact(client.request({ model: pick("model"), prompt: "hi" })))
    case "compact-checkpoint":
      return wrap(client.compact(client.request({ model: pick("model"), prompt: "hi" }), { mechanism: "trigger" }))
    case "embedding":
      return wrap(client.embedding.generate({ model: pick("embedding"), values: ["hi"] }))
    case "decision":
      return wrap(
        client.decision.generate({
          model: pick("decision"),
          input: [{ type: "text", text: "hi" }],
          questions: spec.exampleDecision ? EXAMPLE_QUESTIONS : RECORDED_QUESTIONS,
        }),
      )
    case "image":
      return wrap(client.image.generate({ model: pick("image"), prompt: "hi" }))
    case "image-stream":
      return drain(client.image.stream({ model: pick("image"), prompt: "hi" }))
    case "image-start":
      return wrap(client.image.start({ model: pick("image"), prompt: "hi" }))
    case "image-status":
      return wrap(client.image.status(pick("image"), job), serStatus)
    case "image-result":
      return wrap(client.image.result(pick("image"), job))
    case "image-cancel":
      return wrap(client.image.cancel(pick("image"), job), () => null)
    case "video-start":
      return wrap(client.video.start({ model: pick("video"), prompt: "hi" }))
    case "video-status":
      return wrap(client.video.status(pick("video"), job), serStatus)
    case "video-result":
      return wrap(client.video.result(pick("video"), job))
    case "speech":
      return wrap(client.speech.generate({ model: pick("speech"), text: "hi", voice: spec.voice }))
    case "speech-stream":
      return drain(client.speech.stream({ model: pick("speech"), text: "hi", voice: spec.voice }))
    case "transcription":
      return wrap(client.transcription.generate({ model: pick("transcription"), audio }))
    case "transcription-stream":
      return drain(client.transcription.stream({ model: pick("transcription"), audio }))
    case "transcription-start":
      return wrap(
        client.transcription.start({ model: pick("transcription"), audio: Media.url("https://example.test/a.mp3") }),
      )
    case "transcription-status":
      return wrap(client.transcription.status(pick("transcription"), job), serStatus)
    case "transcription-result":
      return wrap(client.transcription.result(pick("transcription"), job))
    default:
      throw new Error(`Unknown kind: ${spec.kind}`)
  }
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v)
const isEmptyObj = (v: unknown) => isObj(v) && Object.keys(v).length === 0
const toPlainJson = (value: unknown): unknown =>
  JSON.parse(JSON.stringify(value, (_k, v) => (v instanceof Uint8Array ? Buffer.from(v).toString("base64") : v)))

function dropEmptyNative(copy: Record<string, unknown>, ns: string) {
  if (!isObj(copy.native) || !isEmptyObj(copy.native[ns])) return
  const native = { ...copy.native }
  delete native[ns]
  if (isEmptyObj(native)) {
    delete copy.native
    return
  }
  copy.native = native
}

// Normalize only harmless serde/representation differences (standalone enum tags on
// FinishEvent.message and CompactionPart, MediaAsset/MediaSource layout and Rust's default
// application/octet-stream on untyped URL assets, and transport-chunked speech audio-delta
// events) plus the three known empty-`{}`-vs-omitted fields: venice-chat `native.venice`,
// google-interactions `finish.native.google`, and openai-images `image.info`.
function normalize(value: unknown, spec: CallSpec, keyPath = ""): unknown {
  if (Array.isArray(value)) {
    const items = value.map((v, i) => normalize(v, spec, `${keyPath}[${i}]`))
    if (spec.kind !== "speech-stream" || keyPath !== ".events") return items
    return items.reduce<unknown[]>((acc, item) => {
      const prev = acc.at(-1)
      if (isObj(item) && item.type === "audio-delta" && isObj(prev) && prev.type === "audio-delta") {
        prev.chunk = Buffer.concat([
          Buffer.from(String(prev.chunk), "base64"),
          Buffer.from(String(item.chunk), "base64"),
        ]).toString("base64")
        return acc
      }
      acc.push(item)
      return acc
    }, [])
  }
  if (!isObj(value)) return value

  const copy: Record<string, unknown> = { ...value }
  if (copy.type === "finish" && isObj(copy.message) && copy.message.role === undefined)
    copy.message = { ...copy.message, role: "assistant" }
  if (spec.kind === "compact-checkpoint" && isObj(copy.checkpoint) && copy.checkpoint.type === undefined)
    copy.checkpoint = { ...copy.checkpoint, type: "compaction" }
  if (isObj(copy.source) && (typeof copy.source.kind === "string" || typeof copy.source.type === "string")) {
    const src: Record<string, unknown> = { ...copy.source }
    if (typeof src.kind === "string") {
      src.type = src.kind
      delete src.kind
    }
    if (src.mediaType !== undefined && copy.mediaType === undefined) copy.mediaType = src.mediaType
    if (src.expiresAt !== undefined && copy.expiresAt === undefined) copy.expiresAt = src.expiresAt
    delete src.mediaType
    delete src.expiresAt
    if (src.type === "url" && copy.mediaType === "application/octet-stream") delete copy.mediaType
    copy.source = src
  }
  if (spec.provider === "venice") dropEmptyNative(copy, "venice")
  if (spec.api === "interactions" && copy.type === "finish") dropEmptyNative(copy, "google")
  if (spec.kind === "image" && isEmptyObj(copy.info) && isObj(copy.source)) delete copy.info

  const out: Record<string, unknown> = {}
  for (const k of Object.keys(copy).sort()) {
    if (copy[k] !== undefined) out[k] = normalize(copy[k], spec, `${keyPath}.${k}`)
  }
  return out
}

const preview = (v: unknown) => {
  const s = JSON.stringify(v) ?? "undefined"
  return s.length > 200 ? `${s.slice(0, 200)}...` : s
}

function firstDiff(a: unknown, b: unknown, p = "$"): string | undefined {
  if (Object.is(a, b)) return undefined
  if (typeof a === "number" && typeof b === "number") {
    if (a === b) return undefined
    if (p.endsWith(".expiresAt") && Math.abs(a - b) <= 30_000) return undefined
    // serde_json parses floats without float_roundtrip (up to 1 ULP); keep usage.cost exact.
    if (!p.includes(".usage.cost.") && Math.abs(a - b) <= 2 * Number.EPSILON * Math.max(Math.abs(a), Math.abs(b)))
      return undefined
    return `${p}: ts=${a} rs=${b}`
  }
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return `${p}.length: ts=${a.length} rs=${b.length}`
    for (let i = 0; i < a.length; i++) {
      const d = firstDiff(a[i], b[i], `${p}[${i}]`)
      if (d) return d
    }
    return undefined
  }
  if (isObj(a) && isObj(b)) {
    for (const k of [...new Set([...Object.keys(a), ...Object.keys(b)])].sort()) {
      if (!(k in a)) return `${p}.${k}: ts=<absent> rs=${preview(b[k])}`
      if (!(k in b)) return `${p}.${k}: ts=${preview(a[k])} rs=<absent>`
      const d = firstDiff(a[k], b[k], `${p}.${k}`)
      if (d) return d
    }
    return undefined
  }
  return `${p}: ts=${preview(a)} rs=${preview(b)}`
}

async function main() {
  const files = [...new Bun.Glob("**/*.json").scanSync(recordingsDir)].sort()
  const cassettes = new Map<string, Cassette>()
  const specs: CallSpec[] = []
  let checkedCassettes = 0
  let totalIx = 0
  let checkedIx = 0

  for (const file of files) {
    const data = (await Bun.file(path.join(recordingsDir, file)).json()) as Cassette
    totalIx += data.interactions.length
    if (SKIPPED_CASSETTES.has(file)) continue
    checkedCassettes++
    const name = file.slice(0, -".json".length)
    cassettes.set(name, data)
    for (let i = 0; i < data.interactions.length; i++) {
      const ix = data.interactions[i]
      if (ix.transport === "websocket") {
        checkedIx++
        wsTurns(ix).forEach((_t, t) =>
          specs.push({
            id: `${file}#${i}:ws${t}`,
            cassette: name,
            index: i,
            wsTurn: t,
            kind: "language",
            provider: "openai",
            api: "responses",
            model: "gpt-5.4-mini",
          }),
        )
        continue
      }
      const res = classifyHttp(file, name, i, ix)
      if (res === "skip") continue
      checkedIx++
      specs.push(...res)
    }
  }

  const build = Bun.spawn(
    ["cargo", "build", "--quiet", "--locked", "-p", "opencode-ai-replay", "--all-features", "--bin", "diff_dump"],
    {
      cwd: aiRsRoot,
      stdout: "inherit",
      stderr: "inherit",
    },
  )
  if ((await build.exited) !== 0) process.exit(1)

  const started = performance.now()
  const targetDir = process.env.CARGO_TARGET_DIR ?? path.join(aiRsRoot, "target")
  const rsProc = Bun.spawn([path.join(targetDir, "debug", "diff_dump")], {
    cwd: aiRsRoot,
    stdin: new Blob([JSON.stringify(specs)]),
    stdout: "pipe",
    stderr: "inherit",
  })
  const rsOutPromise = new Response(rsProc.stdout).text()

  let currentStub: Stub | undefined
  const stubFetch = (async () => {
    if (!currentStub) throw new Error("stubFetch called without an active cassette stub")
    return new Response(currentStub.body.length === 0 ? null : currentStub.body, {
      status: currentStub.status,
      headers: currentStub.headers,
    })
  }) as unknown as typeof globalThis.fetch

  const client = AI.make({ fetch: stubFetch })
  const tsResults = new Map<string, unknown>()
  for (const spec of specs) {
    currentStub = stubFor(cassettes.get(spec.cassette)!, spec)
    tsResults.set(spec.id, toPlainJson(await runTsCall(client, stubFetch, spec)))
  }
  await client.dispose()

  const rsOut = await rsOutPromise
  if ((await rsProc.exited) !== 0) process.exit(1)
  const rsResults = new Map<string, unknown>(
    rsOut
      .trim()
      .split("\n")
      .filter(Boolean)
      .map((line) => {
        const row = JSON.parse(line) as { id: string; result: unknown }
        return [row.id, row.result]
      }),
  )

  const mismatches: string[] = []
  const mismatchedCassettes = new Set<string>()
  for (const spec of specs) {
    const diff = firstDiff(normalize(tsResults.get(spec.id), spec), normalize(rsResults.get(spec.id), spec))
    if (!diff) continue
    mismatches.push(`  ${spec.id} (${spec.kind} ${spec.provider}/${spec.api ?? "default"}): ${diff}`)
    mismatchedCassettes.add(spec.cassette)
  }

  const elapsed = ((performance.now() - started) / 1000).toFixed(2)
  console.log(
    `Checked ${checkedCassettes}/${files.length} cassettes (${checkedIx}/${totalIx} interactions, ${specs.length} calls) in ${elapsed}s: ${mismatches.length} mismatch(es) across ${mismatchedCassettes.size} cassette(s).`,
  )
  if (mismatches.length > 0) {
    console.error(mismatches.join("\n"))
    process.exit(1)
  }
  process.exit(0)
}

await main()

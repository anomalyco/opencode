#!/usr/bin/env bun
/**
 * Differential cassette parity runner between `@opencode/ai` (TypeScript) and `blood-ai` (`ai_replay`).
 *
 * Replays every indexed streaming interaction — the 4 core protocols (`OpenAiChat`, `OpenAiResponses`,
 * `Anthropic`, `Google`) plus the 4 non-core streaming protocols (`unsupported:bedrock-converse`,
 * `unsupported:cohere-chat`, `unsupported:google-interactions`, `unsupported:transport-websocket`) —
 * and the 4 structured non-SSE families (`unsupported:embeddings`, `unsupported:decisions`,
 * `unsupported:responses-compact`, `unsupported:extraction`) from `@opencode/http-recorder` v1
 * cassettes through the real `@opencode/ai` SDK using an in-memory stub `fetch` (zero network calls,
 * no golden files) and compares against `ai_replay`'s JSONL output.
 *
 * Usage:
 *   bun tools/diff_cassettes.ts \
 *     --ai-dir <path/to/packages/ai> \
 *     --oracle <path/to/oracle-out.jsonl> \
 *     --index oracle/index.jsonl \
 *     [--recordings-dir <dir>] [--max-diffs <n>] [--json] [--strict-block-ids] [--report-only]
 */
import crypto from "node:crypto"
import fs from "node:fs"
import path from "node:path"
import { pathToFileURL } from "node:url"

type HttpIx = {
  transport: "http"
  request: { method: string; url: string; body: string }
  response: { status: number; headers: Record<string, string>; body: string; bodyEncoding?: string | null }
}
type WsIx = {
  transport: "websocket"
  connection?: { url?: string }
  events: Array<{ kind: "text" | "binary"; direction: "client" | "server"; body: string }>
}
type Cassette = { version: number; interactions: Array<HttpIx | WsIx> }

type IndexRow = {
  path: string
  protocol: string
  interaction: number
  chunks: number[]
  status?: number
  is_http_error?: boolean
}

type BloodUsage = {
  input: number
  output: number
  reasoning: number
  cache_read: number
  cache_write: number
  total: number
  has_cost: boolean
  cost: number | null
}

type BloodEvent = Record<string, unknown> & { kind: string }

type BloodRow = {
  path: string
  protocol: string
  interaction: number
  ws_turn?: number
  status: number
  is_http_error: boolean
  ok: boolean
  chunk_invariant: boolean
  events: number
  finish: string | null
  raw_finish: string | null
  error: string | null
  error_kind: string | null
  error_status: number | null
  retryable: boolean | null
  retry_after_ms: number | null
  tool_calls: number
  usage: BloodUsage
  text_len: number
  text_sha: string
  reasoning_len: number
  reasoning_sha: string
  tools: Array<{ id: string; name: string; args_len: number; args_sha: string; has_sig: boolean; sig_sha?: string }>
  event_seq: BloodEvent[]
  payload?: Record<string, unknown>
}

type NormEvent =
  | { type: "text-start"; block: string }
  | { type: "text-delta"; block: string; text: string }
  | { type: "text-end"; block: string }
  | { type: "reasoning-start"; block: string }
  | { type: "reasoning-delta"; block: string; text: string }
  | { type: "reasoning-end"; block: string }
  | { type: "tool-input-start"; id: string; name: string }
  | { type: "tool-input-delta"; id: string; name: string; text: string }
  | { type: "tool-input-end"; id: string; name: string }
  | { type: "tool-input-error"; id: string; name: string; raw: string }
  | { type: "tool-call"; id: string; name: string; input: unknown }
  | { type: "finish"; reason: string; raw: string | null }
  | { type: string; [k: string]: unknown }

type TsErr = { tag: string; status: number; retryable: boolean; retryAfterMs: number | null; message: string }

type Mismatch = {
  id: string
  path: string
  protocol: string
  provider: string
  categories: string[]
  details: string[]
}

const CORE_PROTOCOLS = new Set(["OpenAiChat", "OpenAiResponses", "Anthropic", "Google"])
const NONCORE_STREAM_PROTOCOLS = new Set([
  "unsupported:bedrock-converse",
  "unsupported:cohere-chat",
  "unsupported:google-interactions",
  "unsupported:transport-websocket",
])
const NON_SSE_DIFF_PROTOCOLS = new Set([
  "unsupported:embeddings",
  "unsupported:decisions",
  "unsupported:responses-compact",
  "unsupported:extraction",
])
const STRIP_HEADERS = new Set(["content-encoding", "transfer-encoding", "content-length"])
const SKIPPED_CASSETTES = new Set(["examples/providers/custom-api.json"])
// Audited non-streaming cleanup interaction inside a google-interactions cassette (DELETE 200 {}).
const AUDITED_STREAM_SKIPS = new Set([
  "google-interactions/continues-tool-results-with-previous-interaction-id.json#2",
])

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

function parseArgs(argv: string[]) {
  let aiDir = ""
  let recordingsDir = ""
  let oraclePath = ""
  let indexPath = ""
  let maxDiffs = 50
  let jsonOut = false
  let strictBlockIds = false
  let reportOnly = false
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === "--ai-dir") aiDir = argv[++i] ?? ""
    else if (a === "--recordings-dir") recordingsDir = argv[++i] ?? ""
    else if (a === "--oracle") oraclePath = argv[++i] ?? ""
    else if (a === "--index") indexPath = argv[++i] ?? ""
    else if (a === "--max-diffs") maxDiffs = Number(argv[++i] ?? "50")
    else if (a === "--json") jsonOut = true
    else if (a === "--strict-block-ids") strictBlockIds = true
    else if (a === "--report-only") reportOnly = true
    else throw new Error(`Unknown argument: ${a}`)
  }
  if (!aiDir || !oraclePath || !indexPath) {
    throw new Error("Required: --ai-dir <dir> --oracle <jsonl> --index <jsonl>")
  }
  aiDir = path.resolve(aiDir)
  if (!recordingsDir) recordingsDir = path.join(aiDir, "test/fixtures/recordings")
  return {
    aiDir,
    recordingsDir: path.resolve(recordingsDir),
    oraclePath: path.resolve(oraclePath),
    indexPath: path.resolve(indexPath),
    maxDiffs,
    jsonOut,
    strictBlockIds,
    reportOnly,
  }
}

function providerFor(file: string, host: string): string | undefined {
  if (file.startsWith("openai-compatible-chat/")) return "openai-compatible"
  if (file.startsWith("anthropic-compatible-messages/")) return "anthropic-compatible"
  if (file.startsWith("cloudflare-ai-gateway") || host === "gateway.ai.cloudflare.com") return "cloudflare-ai-gateway"
  if (file.startsWith("cloudflare-workers-ai") || host === "api.cloudflare.com") return "cloudflare-workers-ai"
  if (host.endsWith(".azure.com")) return "azure"
  if (host.startsWith("bedrock-runtime.") || host.startsWith("bedrock-mantle.")) return "amazon-bedrock"
  if (host === "127.0.0.1" || host.startsWith("127.0.0.1:") || host.startsWith("localhost:")) return "openai-compatible"
  return HOST_PROVIDER[host]
}

function parseModel(ix: HttpIx, pathname: string): string {
  const m =
    pathname.match(/\/models\/([^/:]+)/) ??
    pathname.match(/\/model\/([^/]+)\/converse-stream/) ??
    pathname.match(/\/ai\/run\/(.+)$/)
  if (m) return decodeURIComponent(m[1])
  if (typeof ix.request.body === "string" && ix.request.body.startsWith("{")) {
    try {
      const parsed = JSON.parse(ix.request.body) as { model?: unknown }
      if (typeof parsed.model === "string" && parsed.model.length > 0) return parsed.model
    } catch {
      // ignore malformed request body
    }
  }
  return "fixture-model"
}

function apiFor(protocol: string, provider: string, pathname: string): string {
  if (protocol === "OpenAiChat") return provider === "mistral" ? "mistral-chat" : "chat-completions"
  if (protocol === "OpenAiResponses") return "responses"
  if (protocol === "Anthropic") return "messages"
  if (protocol === "Google") return pathname.endsWith("/interactions") ? "interactions" : "generate-content"
  if (protocol === "unsupported:bedrock-converse") return "converse"
  if (protocol === "unsupported:cohere-chat") return "cohere-chat"
  if (protocol === "unsupported:google-interactions") return "interactions"
  throw new Error(`Unsupported streaming protocol: ${protocol}`)
}

function wsTurns(ix: WsIx): Array<{ model: string; frames: string[] }> {
  const turns: Array<{ model: string; frames: string[] }> = []
  for (const ev of ix.events) {
    if (ev.direction === "client") {
      let model = "fixture-model"
      try {
        const parsed = JSON.parse(ev.body) as { model?: unknown }
        if (typeof parsed.model === "string" && parsed.model.length > 0) model = parsed.model
      } catch {
        // ignore
      }
      turns.push({ model, frames: [] })
      continue
    }
    if (ev.kind !== "text") continue
    if (turns.length === 0) turns.push({ model: "fixture-model", frames: [] })
    turns[turns.length - 1].frames.push(ev.body)
  }
  return turns.filter((t) => t.frames.length > 0)
}

function wsFrameErrorStatus(frames: string[]): number {
  for (const f of frames) {
    try {
      const ev = JSON.parse(f) as Record<string, unknown>
      if (ev.type === "error" || ev.type === "response.failed") {
        if (typeof ev.status === "number") return ev.status
        if (typeof ev.status_code === "number") return ev.status_code
      }
    } catch {
      // ignore non-JSON frame
    }
  }
  return 0
}

function embedInputCount(ix: HttpIx): number {
  if (typeof ix.request.body !== "string" || !ix.request.body.startsWith("{")) return 1
  const b = JSON.parse(ix.request.body) as Record<string, unknown>
  if (Array.isArray(b.requests)) return b.requests.length
  if (Array.isArray(b.instances)) return b.instances.length
  if (Array.isArray(b.texts)) return b.texts.length
  if (Array.isArray(b.inputs)) return b.inputs.length
  if (Array.isArray(b.input)) {
    if (b.input.length > 0 && typeof b.input[0] === "number") return 1
    return b.input.length
  }
  return 1
}

function sha256Hex(s: string): string {
  return crypto.createHash("sha256").update(Buffer.from(s, "utf8")).digest("hex")
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v)
}

function approxEq(a: number, b: number, tol = 1e-12): boolean {
  return Math.abs(a - b) <= tol * Math.max(1, Math.abs(a), Math.abs(b))
}

function preview(v: unknown, max = 160): string {
  const s = JSON.stringify(v) ?? "undefined"
  return s.length > max ? `${s.slice(0, max)}...` : s
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true
  if (typeof a === "number" && typeof b === "number") return a === b
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return false
    for (let i = 0; i < a.length; i++) if (!deepEqual(a[i], b[i])) return false
    return true
  }
  if (isObj(a) && isObj(b)) {
    const ka = Object.keys(a)
    const kb = Object.keys(b)
    if (ka.length !== kb.length) return false
    for (const k of ka) {
      if (!(k in b) || !deepEqual(a[k], b[k])) return false
    }
    return true
  }
  return false
}

function makeBlockMapper(strict: boolean) {
  const seen = new Map<string, string>()
  let next = 0
  return (ns: string, id: string) => {
    if (strict) return id
    const key = `${ns}:${id}`
    let mapped = seen.get(key)
    if (!mapped) {
      mapped = `${ns}#${next++}`
      seen.set(key, mapped)
    }
    return mapped
  }
}

function normalizeTsEvents(events: Array<Record<string, unknown>>, strictBlockIds: boolean): NormEvent[] {
  const mapBlock = makeBlockMapper(strictBlockIds)
  const out: NormEvent[] = []
  for (const ev of events) {
    const t = String(ev.type)
    if (t === "step-start" || t === "step-finish") continue
    if (t === "text-start") out.push({ type: t, block: mapBlock("t", String(ev.id)) })
    else if (t === "text-delta") out.push({ type: t, block: mapBlock("t", String(ev.id)), text: String(ev.text) })
    else if (t === "text-end") out.push({ type: t, block: mapBlock("t", String(ev.id)) })
    else if (t === "reasoning-start") out.push({ type: t, block: mapBlock("r", String(ev.id)) })
    else if (t === "reasoning-delta") out.push({ type: t, block: mapBlock("r", String(ev.id)), text: String(ev.text) })
    else if (t === "reasoning-end") out.push({ type: t, block: mapBlock("r", String(ev.id)) })
    else if (t === "tool-input-start")
      out.push({
        type: t,
        id: String(ev.id),
        name: String(ev.name),
        ...(ev.providerExecuted ? { providerExecuted: true } : {}),
      })
    else if (t === "tool-input-delta")
      out.push({ type: t, id: String(ev.id), name: String(ev.name), text: String(ev.text) })
    else if (t === "tool-input-end") out.push({ type: t, id: String(ev.id), name: String(ev.name) })
    else if (t === "tool-input-error")
      out.push({ type: t, id: String(ev.id), name: String(ev.name), raw: String(ev.raw) })
    else if (t === "tool-call")
      out.push({
        type: t,
        id: String(ev.id),
        name: String(ev.name),
        input: ev.input,
        ...(ev.providerExecuted ? { providerExecuted: true } : {}),
      })
    else if (t === "tool-result")
      out.push({
        type: t,
        id: String(ev.id),
        name: String(ev.name),
        result: ev.result,
        isError: isObj(ev.result) && ev.result.type === "error",
        ...(ev.providerExecuted ? { providerExecuted: true } : {}),
      })
    else if (t === "compaction")
      out.push({ type: t, id: String(ev.id ?? ""), encrypted: String(ev.encrypted ?? "") })
    else if (t === "finish")
      out.push({
        type: "finish",
        reason: String(ev.reason),
        raw: typeof ev.raw === "string" && ev.raw.length > 0 ? ev.raw : null,
      })
    else out.push({ type: t })
  }
  return out
}

function normalizeBloodEvents(
  events: BloodEvent[],
  strictBlockIds: boolean,
): { norm: NormEvent[]; lifecycleErrors: string[] } {
  const mapBlock = makeBlockMapper(strictBlockIds)
  const out: NormEvent[] = []
  const lifecycleErrors: string[] = []
  if (events.length < 3) {
    lifecycleErrors.push(`expected >= 3 events (StepStart, StepFinish, Finish), got ${events.length}`)
  } else {
    if (events[0].kind !== "StepStart" || events[0].index !== 0)
      lifecycleErrors.push(`first event is ${preview(events[0])}, expected StepStart(0)`)
    const prev = events[events.length - 2]
    const last = events[events.length - 1]
    if (prev.kind !== "StepFinish" || prev.index !== 0)
      lifecycleErrors.push(`second-to-last event is ${preview(prev)}, expected StepFinish(0)`)
    if (last.kind !== "Finish") lifecycleErrors.push(`last event is ${preview(last)}, expected Finish`)
    if (prev.kind === "StepFinish" && last.kind === "Finish") {
      if (prev.finish !== last.finish || prev.raw_finish !== last.raw_finish)
        lifecycleErrors.push(`StepFinish/Finish mismatch: ${preview(prev)} vs ${preview(last)}`)
    }
  }
  for (const ev of events) {
    const k = ev.kind
    if (k === "StepStart" || k === "StepFinish") continue
    if (k === "TextStart") out.push({ type: "text-start", block: mapBlock("t", String(ev.id)) })
    else if (k === "TextDelta") out.push({ type: "text-delta", block: mapBlock("t", String(ev.id)), text: String(ev.text) })
    else if (k === "TextEnd") out.push({ type: "text-end", block: mapBlock("t", String(ev.id)) })
    else if (k === "ReasoningStart") out.push({ type: "reasoning-start", block: mapBlock("r", String(ev.id)) })
    else if (k === "ReasoningDelta")
      out.push({ type: "reasoning-delta", block: mapBlock("r", String(ev.id)), text: String(ev.text) })
    else if (k === "ReasoningEnd") out.push({ type: "reasoning-end", block: mapBlock("r", String(ev.id)) })
    else if (k === "ToolInputStart")
      out.push({
        type: "tool-input-start",
        id: String(ev.id),
        name: String(ev.name),
        ...(ev.provider_executed ? { providerExecuted: true } : {}),
      })
    else if (k === "ToolInputDelta")
      out.push({ type: "tool-input-delta", id: String(ev.id), name: String(ev.name), text: String(ev.text) })
    else if (k === "ToolInputEnd") out.push({ type: "tool-input-end", id: String(ev.id), name: String(ev.name) })
    else if (k === "ToolInputError")
      out.push({ type: "tool-input-error", id: String(ev.id), name: String(ev.name), raw: String(ev.raw_input) })
    else if (k === "ToolCall") {
      const rawArgs = String(ev.args ?? "")
      let parsed: unknown
      try {
        parsed = JSON.parse(rawArgs === "" ? "{}" : rawArgs)
      } catch {
        parsed = { __invalid_json__: rawArgs }
      }
      out.push({
        type: "tool-call",
        id: String(ev.id),
        name: String(ev.name),
        input: parsed,
        ...(ev.provider_executed ? { providerExecuted: true } : {}),
      })
    } else if (k === "ToolResult") {
      const rawRes = String(ev.result_json ?? "")
      let parsed: unknown
      try {
        parsed = JSON.parse(rawRes)
      } catch {
        parsed = { __invalid_json__: rawRes }
      }
      out.push({
        type: "tool-result",
        id: String(ev.id),
        name: String(ev.name),
        result: parsed,
        isError: Boolean(ev.is_error),
        ...(ev.provider_executed ? { providerExecuted: true } : {}),
      })
    } else if (k === "Compaction") {
      out.push({ type: "compaction", id: String(ev.id ?? ""), encrypted: String(ev.encrypted ?? "") })
    } else if (k === "Finish") {
      out.push({
        type: "finish",
        reason: String(ev.finish),
        raw: typeof ev.raw_finish === "string" && ev.raw_finish.length > 0 ? ev.raw_finish : null,
      })
    } else {
      out.push({ type: `blood:${k}` })
    }
  }
  return { norm: out, lifecycleErrors }
}

function normalizeTsUsage(u: Record<string, unknown> | undefined): BloodUsage {
  const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0)
  const costObj = isObj(u?.cost) ? u.cost : undefined
  const hasProviderCost = costObj?.source === "provider" && typeof costObj.usd === "number" && Number.isFinite(costObj.usd)
  return {
    input: num(u?.inputTokens),
    output: num(u?.outputTokens),
    reasoning: num(u?.reasoningTokens),
    cache_read: num(u?.cacheReadInputTokens),
    cache_write: num(u?.cacheWriteInputTokens),
    total: num(u?.totalTokens),
    has_cost: hasProviderCost,
    cost: hasProviderCost ? (costObj!.usd as number) : null,
  }
}

function compareUsage(tsUsage: BloodUsage, blUsage: BloodUsage, add: (cat: string, msg: string) => void, prefix = "") {
  for (const k of ["input", "output", "reasoning", "cache_read", "cache_write", "total"] as const) {
    if (tsUsage[k] !== blUsage[k]) add(`usage.${k}`, `${prefix}usage.${k}: ts=${tsUsage[k]} blood=${blUsage[k]}`)
  }
  if (tsUsage.has_cost !== blUsage.has_cost) {
    add(
      "usage.cost",
      `${prefix}usage.has_cost: ts=${tsUsage.has_cost} (${tsUsage.cost}) blood=${blUsage.has_cost} (${blUsage.cost})`,
    )
  } else if (tsUsage.has_cost && tsUsage.cost !== null && blUsage.cost !== null) {
    if (!approxEq(tsUsage.cost, blUsage.cost)) {
      add("usage.cost", `${prefix}usage.cost: ts=${tsUsage.cost} blood=${blUsage.cost}`)
    }
  }
}

function firstEventDiff(tsEvs: NormEvent[], blEvs: NormEvent[]): string | undefined {
  const n = Math.min(tsEvs.length, blEvs.length)
  for (let i = 0; i < n; i++) {
    if (!deepEqual(tsEvs[i], blEvs[i])) {
      return `events[${i}] (len ts=${tsEvs.length} blood=${blEvs.length}): ts=${preview(tsEvs[i])} blood=${preview(blEvs[i])}`
    }
  }
  if (tsEvs.length !== blEvs.length) {
    const extra = tsEvs.length > blEvs.length ? `ts[${n}]=${preview(tsEvs[n])}` : `blood[${n}]=${preview(blEvs[n])}`
    return `events.length: ts=${tsEvs.length} blood=${blEvs.length} (${extra})`
  }
  return undefined
}

function compareStream(
  expectedStatus: number,
  bl: BloodRow,
  tsEvents: Array<Record<string, unknown>>,
  tsErr: TsErr | null,
  tsCrash: string | null,
  strictBlockIds: boolean,
  add: (cat: string, msg: string) => void,
  prefix = "",
) {
  if (tsCrash) {
    add("ts_runner_error", `${prefix}${tsCrash}`)
    return
  }
  if (!bl.chunk_invariant) add("chunk_invariant", `${prefix}blood chunk_invariant=false`)
  if (bl.status !== expectedStatus) add("status", `${prefix}status: rec=${expectedStatus} blood=${bl.status}`)

  const tsOk = tsErr === null
  if (tsOk !== bl.ok) {
    add(
      "ok",
      `${prefix}ok: ts=${tsOk}${tsErr ? ` (${tsErr.tag}: ${tsErr.message.slice(0, 120)})` : ""} blood=${bl.ok}${
        !bl.ok ? ` (${bl.error_kind}: ${String(bl.error ?? "").slice(0, 120)})` : ""
      }`,
    )
    return
  }
  if (!tsOk && tsErr) {
    const blKind = (bl.error_kind ?? "").replace(/^HttpError:/, "")
    if (tsErr.tag !== blKind) add("error_kind", `${prefix}error_kind: ts=${tsErr.tag} blood=${bl.error_kind}`)
    if (tsErr.status !== (bl.error_status ?? 0))
      add("error_status", `${prefix}error_status: ts=${tsErr.status} blood=${bl.error_status}`)
    if (tsErr.retryable !== bl.retryable)
      add("error_retryable", `${prefix}retryable: ts=${tsErr.retryable} blood=${bl.retryable}`)
    if (tsErr.retryAfterMs !== bl.retry_after_ms)
      add("error_retry_after", `${prefix}retry_after_ms: ts=${tsErr.retryAfterMs} blood=${bl.retry_after_ms}`)
    return
  }

  const tsFinish = tsEvents.findLast((e) => e.type === "finish")
  const tsReason = tsFinish ? String(tsFinish.reason) : null
  const tsRaw = tsFinish && typeof tsFinish.raw === "string" ? tsFinish.raw : ""
  const blRaw = bl.raw_finish ?? ""
  if (tsReason !== bl.finish) add("finish", `${prefix}finish: ts=${tsReason} blood=${bl.finish}`)
  if (tsRaw !== blRaw) add("raw_finish", `${prefix}raw_finish: ts=${JSON.stringify(tsRaw)} blood=${JSON.stringify(blRaw)}`)

  const tsUsage = normalizeTsUsage(isObj(tsFinish?.usage) ? tsFinish.usage : undefined)
  compareUsage(tsUsage, bl.usage, add, prefix)

  const tsNorm = normalizeTsEvents(tsEvents, strictBlockIds)
  const { norm: blNorm, lifecycleErrors } = normalizeBloodEvents(bl.event_seq, strictBlockIds)
  for (const le of lifecycleErrors) add("lifecycle", `${prefix}${le}`)

  const tsText = tsNorm.filter((e) => e.type === "text-delta").map((e) => e.text as string).join("")
  const blText = blNorm.filter((e) => e.type === "text-delta").map((e) => e.text as string).join("")
  if (tsText !== blText) {
    add(
      "text",
      `${prefix}text: ts_len=${Buffer.byteLength(tsText)} blood_len=${Buffer.byteLength(blText)} ts=${preview(tsText, 80)} blood=${preview(blText, 80)}`,
    )
  }
  if (bl.text_len !== Buffer.byteLength(blText) || bl.text_sha !== sha256Hex(blText)) {
    add("text_digest", `${prefix}blood text_len/text_sha does not match its own event_seq`)
  }

  const tsReasonText = tsNorm.filter((e) => e.type === "reasoning-delta").map((e) => e.text as string).join("")
  const blReasonText = blNorm.filter((e) => e.type === "reasoning-delta").map((e) => e.text as string).join("")
  if (tsReasonText !== blReasonText) {
    add(
      "reasoning",
      `${prefix}reasoning: ts_len=${Buffer.byteLength(tsReasonText)} blood_len=${Buffer.byteLength(blReasonText)} ts=${preview(tsReasonText, 80)} blood=${preview(blReasonText, 80)}`,
    )
  }
  if (bl.reasoning_len !== Buffer.byteLength(blReasonText) || bl.reasoning_sha !== sha256Hex(blReasonText)) {
    add("reasoning_digest", `${prefix}blood reasoning_len/reasoning_sha does not match its own event_seq`)
  }

  const tsTools = tsNorm.filter((e) => e.type === "tool-call")
  const blTools = blNorm.filter((e) => e.type === "tool-call")
  if (!deepEqual(tsTools, blTools)) {
    add("tool_calls", `${prefix}tool_calls: ts=${preview(tsTools, 160)} blood=${preview(blTools, 160)}`)
  }

  const evDiff = firstEventDiff(tsNorm, blNorm)
  if (evDiff) add("event_seq", `${prefix}${evDiff}`)
}

function httpStub(ix: HttpIx) {
  const headers = Object.fromEntries(
    Object.entries(ix.response.headers).filter(([k]) => !STRIP_HEADERS.has(k.toLowerCase())),
  )
  const body =
    ix.response.bodyEncoding === "base64"
      ? Uint8Array.from(Buffer.from(ix.response.body, "base64"))
      : new TextEncoder().encode(ix.response.body)
  return { status: ix.response.status, headers, body }
}

async function main() {
  const args = parseArgs(process.argv.slice(2))
  const load = (rel: string) => import(pathToFileURL(path.join(args.aiDir, rel)).href)
  const [{ AI, AIError, tool }, providersMod, expMod, execMod, { Effect, Schema }] = await Promise.all([
    load("src/index.ts"),
    load("src/providers.ts"),
    load("src/experimental.ts"),
    load("src/route/executor.ts"),
    import(Bun.resolveSync("effect", args.aiDir)),
  ])

  const key = { apiKey: "fixture" }
  const PROVIDERS: Record<string, Record<string, (...a: unknown[]) => unknown>> = {
    alibaba: providersMod.alibaba({ region: "ap-southeast-1", ...key }),
    "amazon-bedrock": providersMod.amazonBedrock({ region: "us-east-1", ...key }),
    anthropic: providersMod.anthropic(key),
    "anthropic-compatible": providersMod.anthropicCompatible({ baseURL: "https://example.test/v1", ...key }),
    azure: providersMod.azure({ resourceName: "fixture", ...key }),
    baseten: providersMod.baseten(key),
    cerebras: providersMod.cerebras(key),
    "cloudflare-ai-gateway": providersMod.cloudflareAIGateway({ accountId: "fixture", gatewayId: "fixture", ...key }),
    "cloudflare-workers-ai": providersMod.cloudflareWorkersAI({ accountId: "fixture", ...key }),
    cohere: providersMod.cohere(key),
    deepinfra: providersMod.deepinfra(key),
    digitalocean: providersMod.digitalocean(key),
    google: providersMod.google(key),
    "google-vertex": providersMod.googleVertex({ project: "fixture", location: "us-central1", ...key }),
    groq: providersMod.groq(key),
    meta: providersMod.meta(key),
    minimax: providersMod.minimax(key),
    mistral: providersMod.mistral(key),
    moonshot: providersMod.moonshot(key),
    openai: providersMod.openai(key),
    "openai-compatible": providersMod.openaiCompatible({ baseURL: "https://example.test/v1", ...key }),
    opencode: providersMod.opencode(key),
    openrouter: providersMod.openrouter(key),
    "typesafe-ai": providersMod.typesafeAI(key),
    venice: providersMod.venice(key),
    "vercel-ai-gateway": providersMod.vercelAIGateway(key),
    xai: providersMod.xai(key),
    zai: providersMod.zai(key),
  }
  if (providersMod.fireworks) PROVIDERS.fireworks = providersMod.fireworks(key)
  if (providersMod.togetherai) PROVIDERS.togetherai = providersMod.togetherai(key)
  if (providersMod.deepseek) PROVIDERS.deepseek = providersMod.deepseek(key)

  const indexRows: IndexRow[] = fs
    .readFileSync(args.indexPath, "utf8")
    .split("\n")
    .filter((l) => l.trim().length > 0)
    .map((l) => JSON.parse(l))

  const oracleRows: BloodRow[] = fs
    .readFileSync(args.oraclePath, "utf8")
    .split("\n")
    .filter((l) => l.trim().length > 0)
    .map((l) => JSON.parse(l))

  const oracleMap = new Map<string, BloodRow>()
  for (const r of oracleRows) {
    const k = typeof r.ws_turn === "number" ? `${r.path}#${r.interaction}:ws${r.ws_turn}` : `${r.path}#${r.interaction}`
    oracleMap.set(k, r)
  }

  const allCassettes = new Set(indexRows.map((r) => r.path))
  const coreRows = indexRows.filter((r) => CORE_PROTOCOLS.has(r.protocol))
  const noncoreStreamRows = indexRows.filter((r) => NONCORE_STREAM_PROTOCOLS.has(r.protocol))
  const nonSseDiffRows = indexRows.filter((r) => NON_SSE_DIFF_PROTOCOLS.has(r.protocol))
  const remainingRows = indexRows.filter(
    (r) =>
      !CORE_PROTOCOLS.has(r.protocol) &&
      !NONCORE_STREAM_PROTOCOLS.has(r.protocol) &&
      !NON_SSE_DIFF_PROTOCOLS.has(r.protocol),
  )
  const coreCassettes = new Set(coreRows.map((r) => r.path))

  const cassetteCache = new Map<string, Cassette>()
  const getCassette = (rel: string): Cassette => {
    let c = cassetteCache.get(rel)
    if (!c) {
      c = JSON.parse(fs.readFileSync(path.join(args.recordingsDir, rel), "utf8")) as Cassette
      cassetteCache.set(rel, c)
    }
    return c
  }

  let currentStub: { status: number; headers: Record<string, string>; body: Uint8Array } | undefined
  const stubFetch = (async () => {
    if (!currentStub) throw new Error("stubFetch called without active stub")
    return new Response(currentStub.body.length === 0 ? null : currentStub.body, {
      status: currentStub.status,
      headers: currentStub.headers,
    })
  }) as unknown as typeof globalThis.fetch

  const client = AI.make({ fetch: stubFetch, retry: false })
  const mismatches: Mismatch[] = []
  const skippedRows: string[] = []
  const catCounts: Record<string, number> = {}
  const protoTotals: Record<string, { checked: number; passed: number }> = {}
  const bucket = {
    core: { checked: 0, passed: 0 },
    noncore_stream: { checked: 0, passed: 0 },
    non_sse: { checked: 0, passed: 0 },
  }
  const mismatchedCoreCassettes = new Set<string>()
  let wsTurnsChecked = 0
  let wsTurnsPassed = 0
  const started = performance.now()

  const runTsStream = async (provider: string, modelId: string, api: string, tools?: unknown[]) => {
    const tsEvents: Array<Record<string, unknown>> = []
    let tsErr: TsErr | null = null
    let tsCrash: string | null = null
    try {
      const model = PROVIDERS[provider].model(modelId, { api })
      for await (const ev of client.stream({ model, prompt: "hi", tools })) {
        tsEvents.push(JSON.parse(JSON.stringify(ev)))
      }
    } catch (err) {
      if (err instanceof AIError) {
        tsErr = {
          tag: String(err.reason._tag),
          status: typeof err.status === "number" ? err.status : 0,
          retryable: Boolean(err.isRetryable),
          retryAfterMs: typeof err.retryAfterMs === "number" ? err.retryAfterMs : null,
          message: String(err.message),
        }
      } else {
        tsCrash = err instanceof Error ? `${err.name}: ${err.message}` : String(err)
      }
    }
    return { tsEvents, tsErr, tsCrash }
  }

  const recordOutcome = (
    row: IndexRow,
    group: keyof typeof bucket,
    provider: string,
    categories: string[],
    details: string[],
  ) => {
    const pt = (protoTotals[row.protocol] ??= { checked: 0, passed: 0 })
    pt.checked++
    bucket[group].checked++
    if (categories.length === 0) {
      pt.passed++
      bucket[group].passed++
    } else {
      mismatches.push({ id: `${row.path}#${row.interaction}`, path: row.path, protocol: row.protocol, provider, categories, details })
      if (group === "core") mismatchedCoreCassettes.add(row.path)
      for (const c of categories) catCounts[c] = (catCounts[c] ?? 0) + 1
    }
  }

  for (const row of [...coreRows, ...noncoreStreamRows]) {
    const id = `${row.path}#${row.interaction}`
    const group: keyof typeof bucket = CORE_PROTOCOLS.has(row.protocol) ? "core" : "noncore_stream"
    if (SKIPPED_CASSETTES.has(row.path) || AUDITED_STREAM_SKIPS.has(id)) {
      skippedRows.push(id)
      continue
    }

    const categories: string[] = []
    const details: string[] = []
    const add = (cat: string, msg: string) => {
      if (!categories.includes(cat)) categories.push(cat)
      details.push(msg)
    }

    const cassette = getCassette(row.path)
    const ix = cassette.interactions[row.interaction]

    if (row.protocol === "unsupported:transport-websocket") {
      if (!ix || ix.transport !== "websocket") throw new Error(`Expected WebSocket interaction for ${id}`)
      const turns = wsTurns(ix)
      if (turns.length === 0) {
        add("missing_oracle_row", "no WebSocket turns in cassette")
      }
      for (let ti = 0; ti < turns.length; ti++) {
        wsTurnsChecked++
        const before = details.length
        const bl = oracleMap.get(`${id}:ws${ti}`)
        if (!bl) {
          add("missing_oracle_row", `turn ${ti}: missing from ai_replay output`)
          continue
        }
        const sse = turns[ti].frames
          .map((f) => `${f.split("\n").map((l) => `data: ${l}\n`).join("")}\n`)
          .join("")
        currentStub = { status: 200, headers: { "content-type": "text/event-stream" }, body: new TextEncoder().encode(sse) }
        const { tsEvents, tsErr, tsCrash } = await runTsStream("openai", turns[ti].model, "responses")
        // Over a synthetic HTTP 200 SSE stub, TS's AIError.status reports the stub's http.status (200)
        // rather than the in-band WS frame status (open-responses.ts:1586-1591, errors.ts:336-338).
        // Extract the frame's embedded status/status_code (0 when absent) to match the WS contract.
        const wsErr = tsErr ? { ...tsErr, status: wsFrameErrorStatus(turns[ti].frames) } : null
        compareStream(200, bl, tsEvents, wsErr, tsCrash, args.strictBlockIds, add, `turn ${ti}: `)
        if (details.length === before) wsTurnsPassed++
      }
      recordOutcome(row, group, "openai", categories, details)
      continue
    }

    const bl = oracleMap.get(id)
    if (!bl) {
      recordOutcome(row, group, "?", ["missing_oracle_row"], ["missing from ai_replay output"])
      continue
    }
    if (!ix || ix.transport !== "http") throw new Error(`Expected HTTP interaction for ${id}`)
    const url = new URL(ix.request.url)
    const provider = providerFor(row.path, url.host)
    if (!provider || !PROVIDERS[provider]) {
      recordOutcome(row, group, provider ?? url.host, ["unmapped_provider"], [`unmapped host ${url.host}`])
      continue
    }

    currentStub = httpStub(ix)
    const api = apiFor(row.protocol, provider, url.pathname)
    const modelId = parseModel(ix, url.pathname)

    let tools: unknown[] | undefined
    if (row.path.includes("freeform") && typeof ix.request.body === "string" && ix.request.body.startsWith("{")) {
      try {
        const reqBody = JSON.parse(ix.request.body) as { tools?: Array<{ type?: string; name?: string }> }
        const custom = reqBody.tools?.filter((t) => t.type === "custom" && t.name) ?? []
        if (custom.length > 0) {
          tools = custom.map((c) =>
            tool({
              name: c.name!,
              description: "freeform",
              input: Schema.Struct({ input: Schema.String }),
              freeform: { type: "text" },
            }),
          )
        }
      } catch {
        // ignore
      }
    }

    const { tsEvents, tsErr, tsCrash } = await runTsStream(provider, modelId, api, tools)
    compareStream(ix.response.status, bl, tsEvents, tsErr, tsCrash, args.strictBlockIds, add)
    recordOutcome(row, group, provider, categories, details)
  }

  // Structured non-SSE families: embeddings, decisions, responses-compact, extraction.
  for (const row of nonSseDiffRows) {
    const id = `${row.path}#${row.interaction}`
    const bl = oracleMap.get(id)
    if (!bl) {
      recordOutcome(row, "non_sse", "?", ["missing_oracle_row"], ["missing from ai_replay output"])
      continue
    }
    const cassette = getCassette(row.path)
    const ix = cassette.interactions[row.interaction]
    if (!ix || ix.transport !== "http") throw new Error(`Expected HTTP interaction for ${id}`)
    const url = new URL(ix.request.url)
    const provider = providerFor(row.path, url.host)
    if (!provider || !PROVIDERS[provider]) {
      recordOutcome(row, "non_sse", provider ?? url.host, ["unmapped_provider"], [`unmapped host ${url.host}`])
      continue
    }
    currentStub = httpStub(ix)
    const modelId = parseModel(ix, url.pathname)
    const categories: string[] = []
    const details: string[] = []
    const add = (cat: string, msg: string) => {
      if (!categories.includes(cat)) categories.push(cat)
      details.push(msg)
    }

    if (!bl.ok || !bl.payload) {
      add("ok", `blood failed: ${bl.error_kind}: ${bl.error}`)
      recordOutcome(row, "non_sse", provider, categories, details)
      continue
    }

    try {
      if (row.protocol === "unsupported:embeddings") {
        const n = embedInputCount(ix)
        const model = PROVIDERS[provider].embedding(modelId)
        const ts = JSON.parse(
          JSON.stringify(await client.embed({ model, values: Array.from({ length: n }, () => "hi") })),
        ) as { embeddings: number[][]; usage?: Record<string, unknown> }
        const p = bl.payload as { vectors: number[][]; usage: { input: number; total: number } }
        if (ts.embeddings.length !== p.vectors.length) {
          add("embed.count", `vectors: ts=${ts.embeddings.length} blood=${p.vectors.length}`)
        } else {
          for (let i = 0; i < ts.embeddings.length; i++) {
            const tv = ts.embeddings[i]
            const bv = p.vectors[i]
            if (tv.length !== bv.length) {
              add("embed.dim", `vec[${i}].len: ts=${tv.length} blood=${bv.length}`)
              break
            }
            for (let j = 0; j < tv.length; j++) {
              if (!approxEq(tv[j], bv[j])) {
                add("embed.value", `vec[${i}][${j}]: ts=${tv[j]} blood=${bv[j]}`)
                break
              }
            }
          }
        }
        const tsIn = typeof ts.usage?.inputTokens === "number" ? ts.usage.inputTokens : 0
        const tsTot = typeof ts.usage?.totalTokens === "number" ? ts.usage.totalTokens : 0
        if (tsIn !== p.usage.input) add("usage.input", `usage.input: ts=${tsIn} blood=${p.usage.input}`)
        if (tsTot !== p.usage.total) add("usage.total", `usage.total: ts=${tsTot} blood=${p.usage.total}`)
      } else if (row.protocol === "unsupported:decisions") {
        const model = PROVIDERS[provider].decision(modelId)
        const questions = row.path === "examples/media/decisions.json" ? EXAMPLE_QUESTIONS : RECORDED_QUESTIONS
        const ts = JSON.parse(
          JSON.stringify(await client.decide({ model, input: [{ type: "text", text: "hi" }], questions })),
        ) as { answers: Array<Record<string, unknown>>; usage?: Record<string, unknown> }
        const p = bl.payload as {
          answers: Array<{
            id: string
            kind: string
            label: string
            value: number
            probability: number
            confidence: number | null
            verdict: boolean | null
            choice_bool: boolean | null
            distribution: Array<{ label: string; prob: number; level: number | null; bool_value: boolean | null }>
          }>
          usage: BloodUsage | null
        }
        if (ts.answers.length !== p.answers.length) {
          add("decision.count", `answers: ts=${ts.answers.length} blood=${p.answers.length}`)
        } else {
          for (let i = 0; i < ts.answers.length; i++) {
            const ta = ts.answers[i]
            const ba = p.answers[i]
            if (ta.name !== ba.id || ta.type !== ba.kind) {
              add("decision.answer", `answers[${i}] id/kind: ts=${ta.name}/${ta.type} blood=${ba.id}/${ba.kind}`)
              continue
            }
            const tc = typeof ta.confidence === "number" ? ta.confidence : null
            if ((tc === null) !== (ba.confidence === null) || (tc !== null && ba.confidence !== null && !approxEq(tc, ba.confidence, 1e-9))) {
              add("decision.confidence", `answers[${i}].confidence: ts=${tc} blood=${ba.confidence}`)
            }
            if (ta.type === "predicate") {
              if (!approxEq(Number(ta.probability), ba.probability, 1e-9)) {
                add("decision.prob", `answers[${i}].probability: ts=${ta.probability} blood=${ba.probability}`)
              }
            } else if (ta.type === "choice") {
              const blChoice = ba.choice_bool !== null ? ba.choice_bool : ba.label
              if (ta.choice !== blChoice) {
                add("decision.choice", `answers[${i}].choice: ts=${JSON.stringify(ta.choice)} blood=${JSON.stringify(blChoice)}`)
              }
              const tp = (ta.probabilities as Array<{ value: unknown; probability: number }>) ?? []
              if (tp.length !== ba.distribution.length) {
                add("decision.dist", `answers[${i}].dist.len: ts=${tp.length} blood=${ba.distribution.length}`)
              } else {
                for (let j = 0; j < tp.length; j++) {
                  const bv = ba.distribution[j].bool_value !== null ? ba.distribution[j].bool_value : ba.distribution[j].label
                  if (tp[j].value !== bv || !approxEq(tp[j].probability, ba.distribution[j].prob, 1e-9)) {
                    add("decision.dist", `answers[${i}].dist[${j}]: ts=${preview(tp[j])} blood=${preview(ba.distribution[j])}`)
                    break
                  }
                }
              }
            } else if (ta.type === "score") {
              if (!approxEq(Number(ta.score), ba.value, 1e-9)) {
                add("decision.score", `answers[${i}].score: ts=${ta.score} blood=${ba.value}`)
              }
              const tp = (ta.probabilities as Array<{ value: number; label?: string; probability: number }>) ?? []
              if (tp.length !== ba.distribution.length) {
                add("decision.dist", `answers[${i}].dist.len: ts=${tp.length} blood=${ba.distribution.length}`)
              } else {
                for (let j = 0; j < tp.length; j++) {
                  if (tp[j].value !== ba.distribution[j].level || !approxEq(tp[j].probability, ba.distribution[j].prob, 1e-9)) {
                    add("decision.dist", `answers[${i}].dist[${j}]: ts=${preview(tp[j])} blood=${preview(ba.distribution[j])}`)
                    break
                  }
                }
              }
            }
          }
        }
        const tsUsage = normalizeTsUsage(ts.usage)
        const blUsage: BloodUsage = p.usage ?? {
          input: 0,
          output: 0,
          reasoning: 0,
          cache_read: 0,
          cache_write: 0,
          total: 0,
          has_cost: false,
          cost: null,
        }
        compareUsage(tsUsage, blUsage, add)
      } else if (row.protocol === "unsupported:responses-compact") {
        const model = PROVIDERS[provider].model(modelId, { api: "responses" })
        const ts = JSON.parse(
          JSON.stringify(await client.compact(client.request({ model, prompt: "hi" }))),
        ) as { replacement: Array<Record<string, unknown>>; usage?: Record<string, unknown> }
        const p = bl.payload as {
          id: string
          output: Array<{ id: string; item_type: string; role: string; status: string; encrypted_content: string }>
          usage: BloodUsage
        }
        const tsCompactions: Array<{ id: string; encrypted: string }> = []
        for (const msg of ts.replacement) {
          const content = Array.isArray(msg.content) ? msg.content : []
          for (const part of content) {
            if (isObj(part) && part.type === "compaction") {
              tsCompactions.push({ id: String(part.id ?? ""), encrypted: String(part.encrypted ?? "") })
            }
          }
        }
        const blCompactions = p.output
          .filter((o) => o.item_type === "compaction")
          .map((o) => ({ id: o.id, encrypted: o.encrypted_content }))
        if (!deepEqual(tsCompactions, blCompactions)) {
          add("compact.compaction", `compactions: ts=${preview(tsCompactions)} blood=${preview(blCompactions)}`)
        }
        if (ts.replacement.length !== p.output.length) {
          add("compact.count", `items: ts=${ts.replacement.length} blood=${p.output.length}`)
        }
        compareUsage(normalizeTsUsage(ts.usage), p.usage, add)
      } else if (row.protocol === "unsupported:extraction") {
        const eff = expMod.Extraction.generate({
          model: expMod.cloudflareWorkersAIExtractionModel(modelId, { accountId: "fixture", apiKey: "fixture" }),
          input: "hi",
          fields: {
            invoiceNumber: { type: "text" },
            dueDate: { type: "date" },
            total: { type: "number" },
            contacts: { type: "list", items: "text" },
            poNumber: { type: "text" },
          },
        }).pipe(Effect.provide(execMod.RequestExecutor.fetchHttpWith(stubFetch)))
        const ts = JSON.parse(JSON.stringify(await Effect.runPromise(eff))) as {
          answers: Record<string, Record<string, unknown>>
        }
        const p = bl.payload as {
          answers: Array<{
            name: string
            value_json: string
            guess_json: string
            confidence: number | null
            p_null: number | null
            span_start: number | null
            span_end: number | null
            is_null: boolean
          }>
        }
        const tsKeys = Object.keys(ts.answers).sort()
        const blByName = new Map(p.answers.map((a) => [a.name, a]))
        const blKeys = [...blByName.keys()].sort()
        if (!deepEqual(tsKeys, blKeys)) {
          add("extract.keys", `keys: ts=${preview(tsKeys)} blood=${preview(blKeys)}`)
        } else {
          for (const k of tsKeys) {
            const ta = ts.answers[k]
            const ba = blByName.get(k)!
            const bv = ba.value_json === "" ? null : JSON.parse(ba.value_json)
            if (!deepEqual(ta.value, bv)) {
              add("extract.value", `${k}.value: ts=${preview(ta.value)} blood=${preview(bv)}`)
            }
            const tg = ta.guess === undefined ? null : ta.guess
            const bg = ba.guess_json === "" ? null : JSON.parse(ba.guess_json)
            if (!deepEqual(tg, bg)) {
              add("extract.guess", `${k}.guess: ts=${preview(tg)} blood=${preview(bg)}`)
            }
            const tc = typeof ta.confidence === "number" ? ta.confidence : null
            if ((tc === null) !== (ba.confidence === null) || (tc !== null && ba.confidence !== null && !approxEq(tc, ba.confidence, 1e-9))) {
              add("extract.confidence", `${k}.confidence: ts=${tc} blood=${ba.confidence}`)
            }
            const tpn = typeof ta.nullProbability === "number" ? ta.nullProbability : null
            if ((tpn === null) !== (ba.p_null === null) || (tpn !== null && ba.p_null !== null && !approxEq(tpn, ba.p_null, 1e-9))) {
              add("extract.p_null", `${k}.p_null: ts=${tpn} blood=${ba.p_null}`)
            }
            const tsSpan = Array.isArray(ta.span) ? ta.span : null
            const blSpan = ba.span_start !== null && ba.span_end !== null ? [ba.span_start, ba.span_end] : null
            if (!deepEqual(tsSpan, blSpan)) {
              add("extract.span", `${k}.span: ts=${preview(tsSpan)} blood=${preview(blSpan)}`)
            }
          }
        }
      }
    } catch (err) {
      add("ts_runner_error", err instanceof Error ? `${err.name}: ${err.message}` : String(err))
    }
    recordOutcome(row, "non_sse", provider, categories, details)
  }

  await client.dispose()
  const elapsed = ((performance.now() - started) / 1000).toFixed(2)
  const totalChecked = bucket.core.checked + bucket.noncore_stream.checked + bucket.non_sse.checked
  const totalPassed = bucket.core.passed + bucket.noncore_stream.passed + bucket.non_sse.passed
  const remainingByProto: Record<string, number> = {}
  for (const r of remainingRows) remainingByProto[r.protocol] = (remainingByProto[r.protocol] ?? 0) + 1

  const summary = {
    total_cassettes: allCassettes.size,
    total_index_rows: indexRows.length,
    core_cassettes_checked: coreCassettes.size,
    core_cassettes_passed: coreCassettes.size - mismatchedCoreCassettes.size,
    core_rows_checked: bucket.core.checked,
    core_rows_passed: bucket.core.passed,
    noncore_stream_rows_checked: bucket.noncore_stream.checked,
    noncore_stream_rows_passed: bucket.noncore_stream.passed,
    ws_turns_checked: wsTurnsChecked,
    ws_turns_passed: wsTurnsPassed,
    non_sse_rows_checked: bucket.non_sse.checked,
    non_sse_rows_passed: bucket.non_sse.passed,
    total_rows_checked: totalChecked,
    total_rows_passed: totalPassed,
    total_rows_mismatched: mismatches.length,
    audited_skipped_rows: skippedRows,
    remaining_non_sse_rows: remainingRows.length,
    remaining_by_protocol: Object.fromEntries(Object.entries(remainingByProto).sort()),
    by_protocol: protoTotals,
    by_category: Object.fromEntries(Object.entries(catCounts).sort((a, b) => b[1] - a[1])),
    elapsed_s: Number(elapsed),
  }

  if (args.jsonOut) {
    console.log(JSON.stringify({ summary, mismatches }, null, 2))
  } else {
    console.log(
      `TS<->Blood diff: ${totalPassed}/${totalChecked} rows passed ` +
        `(core ${bucket.core.passed}/${bucket.core.checked}, ` +
        `non-core stream ${bucket.noncore_stream.passed}/${bucket.noncore_stream.checked} [ws turns ${wsTurnsPassed}/${wsTurnsChecked}], ` +
        `non-SSE ${bucket.non_sse.passed}/${bucket.non_sse.checked}; ` +
        `${skippedRows.length} audited skip, ${remainingRows.length} remaining media/custom-api rows of ${indexRows.length} total) in ${elapsed}s`,
    )
    if (skippedRows.length > 0) console.log(`Audited skips: ${skippedRows.join(", ")}`)
    for (const [p, s] of Object.entries(protoTotals).sort()) {
      console.log(`  ${p}: ${s.passed}/${s.checked}`)
    }
    if (remainingRows.length > 0) {
      const rem = Object.entries(remainingByProto)
        .sort()
        .map(([p, n]) => `${p}=${n}`)
        .join(", ")
      console.log(`Remaining (not TS-diffed): ${rem}`)
    }
    if (Object.keys(summary.by_category).length > 0) {
      console.log("Mismatch categories:")
      for (const [c, n] of Object.entries(summary.by_category)) console.log(`  ${c}: ${n}`)
    }
    const shown = args.maxDiffs === 0 ? mismatches : mismatches.slice(0, args.maxDiffs)
    for (const m of shown) {
      console.log(`FAIL ${m.id} [${m.protocol}/${m.provider}] (${m.categories.join(", ")})`)
      for (const d of m.details) console.log(`    ${d}`)
    }
    if (mismatches.length > shown.length) {
      console.log(`... and ${mismatches.length - shown.length} more mismatch(es) (pass --max-diffs 0 for all)`)
    }
  }

  const infraErrors =
    (catCounts.ts_runner_error ?? 0) + (catCounts.unmapped_provider ?? 0) + (catCounts.missing_oracle_row ?? 0)
  if (infraErrors > 0) process.exit(2)
  if (args.reportOnly) process.exit(0)
  process.exit(mismatches.length === 0 ? 0 : 1)
}

await main()

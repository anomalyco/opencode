import { Tool } from "@opencode/schema/tool"
import { Effect, Option, Predicate, Schema, SchemaGetter, SchemaTransformation } from "effect"
import { Headers, HttpClientRequest } from "effect/http"
import { Api } from "../api.js"
import { Media } from "../media.js"
import {
  InvalidProviderOutputError,
  InvalidRequestError,
  UnsupportedOperationError,
  AIError,
  AssistantMessage,
  type LanguageModel,
  type LLMRequest,
  SystemMessage,
  ToolDefinition,
  ToolMessage,
  type ContentPart,
  MediaPart,
  type OpenString,
  type ProviderID,
  type RequestEncoding,
  type TextPart,
  type ToolCallPart,
  type ToolEntry,
  type ToolResultPart,
  Usage,
} from "../schema/index.js"
import { Json, decodeJson, encodeJson } from "../utils/json.js"
import { isRecord } from "../utils/record.js"
import { foldTools, toolsUpdate, withdrawnTools } from "../tool-updates.js"
export { Json, decodeJson, encodeJson, isRecord }

const isJson = Schema.is(Schema.Json)
export const JsonObject = Schema.Record(Schema.String, Schema.Unknown)
export const optionalArray = <const S extends Schema.Top>(schema: S) => Schema.optional(Schema.Array(schema))
export const optionalNull = <const S extends Schema.Top>(schema: S) => Schema.optional(Schema.NullOr(schema))
/** Optional provider field where an explicit `null` means absent, so decoding never yields `null`. */
export const optionalNullish = <const S extends Schema.Top>(schema: S) =>
  Schema.optional(Schema.NullOr(schema)).pipe(
    Schema.decodeTo(
      Schema.optional(Schema.toType(schema)),
      SchemaTransformation.transformOptional({
        decode: Option.filter(Predicate.isNotNullish),
        encode: (value) => value,
      }),
    ),
  )
/** Optional field whose malformed value decodes to `undefined` instead of failing the enclosing struct. */
export const lenient = <const S extends Schema.Top>(schema: S) =>
  Schema.optionalKey(
    Schema.UndefinedOr(schema).pipe(Schema.catchDecoding(() => Effect.succeed(Option.some(undefined)))),
  )
/** A billed amount in USD; a malformed or negative one decodes as absent. */
const billedAmount = lenient(Schema.Finite.check(Schema.isGreaterThanOrEqualTo(0)))

/** Billing an endpoint reports beside its token usage: `cost` is the USD it charged (OpenRouter, LiteLLM, OpenCode Zen). */
export const ReportedBilling = Schema.Struct({
  cost: billedAmount,
})

/**
 * GitHub Copilot reports its charge beside usage on the frame that carries it, as `copilot_usage.total_nano_aiu`:
 * billionths of an AI credit, which costs $0.01.
 */
const CopilotBilling = Schema.Struct({
  copilot_usage: Schema.Struct({ total_nano_aiu: Schema.Finite.check(Schema.isGreaterThanOrEqualTo(0)) }),
})
const decodeCopilotBilling = Schema.decodeUnknownOption(CopilotBilling)

/**
 * Reads `ReportedBilling` from a raw usage object, which provider metadata keeps as the endpoint sent it, or
 * Copilot's billing from the frames that carry the usage.
 */
export const reportedBilling = (usage: unknown, ...frames: ReadonlyArray<unknown>) => {
  const reported = Option.getOrUndefined(Schema.decodeUnknownOption(ReportedBilling)(usage))?.cost
  if (reported !== undefined) return { cost: reported }
  const nanoAiu = frames
    .map((frame) => Option.getOrUndefined(decodeCopilotBilling(frame))?.copilot_usage.total_nano_aiu)
    .find((value) => value !== undefined)
  return nanoAiu === undefined ? {} : { cost: nanoAiu / 100_000_000_000 }
}

/**
 * The filter that blocked a response, from maps keyed by filter name: Azure's `content_filter_results`
 * (`{ hate: { filtered: true } }`) or GitHub Copilot's `copilot_annotations` (`{ TextCopyright: [...] }`).
 */
export const contentFilterCategory = (...sources: ReadonlyArray<unknown>) =>
  sources
    .flatMap((source) => (isRecord(source) ? Object.entries(source) : []))
    .find(([, value]) => (isRecord(value) && "filtered" in value ? value.filtered === true : Boolean(value)))?.[0]

/**
 * Accepts stream frames that carry no `type`, alongside the typed event schema. Gateways inject such frames as
 * keep-alives, so they decode as an ignored event; one with an `error` still decodes as an error event.
 */
export const withUntypedFrames = <const S extends Schema.Codec<{ readonly type: string }, { readonly type: string }>>(
  event: S,
) =>
  Schema.Union([
    event,
    JsonObject.check(Schema.makeFilter((frame) => !("type" in frame))).pipe(
      Schema.decodeTo(event, {
        decode: SchemaGetter.transform((frame) => ({ ...frame, type: frame.error != null ? "error" : "ignored" })),
        encode: SchemaGetter.forbidden(() => "Untyped stream frames are decode-only"),
      }),
    ),
  ])
/** Provider-defined string enum: known values for autocomplete, any string accepted at runtime. */
export const knownString = <Known extends string>() =>
  Schema.declare<OpenString<Known>>((value): value is OpenString<Known> => typeof value === "string", {
    expected: "string",
  })

export const OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH = 64

// Whether the model accepts request affinity in the body; undefined leaves it to the protocol's default.
export const acceptsAffinity = (model: LLMRequest["model"]) => {
  const cache = model.capabilities?.cache
  return cache === false ? undefined : cache?.affinity
}

// Body-level `prompt_cache_key` is off when caching is disabled or the model
// explicitly rejects the field. Header-based affinity is unaffected.
export const sendsPromptCacheKey = (request: LLMRequest) =>
  request.cache !== "none" && acceptsAffinity(request.model) !== false

// OpenAI limits `prompt_cache_key` to 64 chars; DeepSeek and Zai inherit the same
// limit via their OpenAI-compatible APIs. Clamp with unicode-aware slicing.
export const promptCacheKey = (request: LLMRequest): string | undefined => {
  if (!sendsPromptCacheKey(request) || request.affinity === undefined) return undefined
  const chars = Array.from(request.affinity)
  if (chars.length <= OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH) return request.affinity
  return chars.slice(0, OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH).join("")
}

/**
 * Streaming tool-call accumulator. Adapters that build a tool call across
 * multiple `tool-input-delta` chunks store the partial JSON input string here
 * and finalize it with `parseToolInput` once the call completes.
 */
export interface ToolAccumulator {
  readonly id: string
  readonly name: string
  readonly namespace?: string
  readonly input: string
}

/**
 * `Usage.totalTokens` policy shared by every route. Honors a provider-
 * supplied total; otherwise falls back to `inputTokens + outputTokens` only
 * when at least one is defined. Returns `undefined` when neither input nor
 * output is known so routes don't publish a misleading `0`.
 *
 * Under the inclusive `AI.Usage` contract, `inputTokens` includes cached input
 * and `outputTokens` includes reasoning. Protocol mappers normalize those
 * inclusive values before calling this helper. The provider-supplied total is
 * the source of truth when present; otherwise their sum is the canonical total.
 */
export const totalTokens = (
  inputTokens: number | undefined,
  outputTokens: number | undefined,
  total: number | undefined,
) => {
  if (total !== undefined) return total
  if (inputTokens === undefined && outputTokens === undefined) return undefined
  return (inputTokens ?? 0) + (outputTokens ?? 0)
}

/**
 * Subtract `subtrahend` from `total`, clamping to zero if the provider
 * reports a non-sensical breakdown (e.g. `cached_tokens > prompt_tokens`).
 * Used by protocol mappers when deriving a non-overlapping breakdown field
 * from a provider's inclusive total — `nonCachedInputTokens` from
 * `inputTokens - cacheReadInputTokens - cacheWriteInputTokens`.
 *
 * If `total` is `undefined`, returns `undefined` (we don't fabricate
 * counts). If `subtrahend` is `undefined`, returns `total` unchanged. The
 * provider-native breakdown stays available on `Usage.providerMetadata` for debugging.
 */
export const subtractTokens = (total: number | undefined, subtrahend: number | undefined): number | undefined => {
  if (total === undefined) return undefined
  if (subtrahend === undefined) return total
  return Math.max(0, total - subtrahend)
}

/**
 * An image, audio or video flow of token meters from the counts a provider reported. A missing or zero count gets no
 * meter, so a modality the request didn't use leaves no empty entry.
 */
export const tokenFlow = (input: number | undefined, output: number | undefined) => {
  const meter = (tokens: number | undefined) => (tokens === undefined || tokens <= 0 ? undefined : { tokens })
  return meter(input) === undefined && meter(output) === undefined
    ? undefined
    : { input: meter(input), output: meter(output) }
}

/** Image, audio and video token flows from per-modality counts, as Gemini and Interactions report them. */
export const modalityUsage = (
  input: ReadonlyArray<ModalityTokens> | undefined,
  output: ReadonlyArray<ModalityTokens> | undefined,
) => {
  const count = (counts: ReadonlyArray<ModalityTokens> | undefined, modality: string) =>
    (counts ?? [])
      .filter((item) => item.modality.toLowerCase() === modality)
      .reduce((sum, item) => sum + (item.tokens ?? 0), 0)
  const flow = (modality: string) => tokenFlow(count(input, modality), count(output, modality))
  return { image: flow("image"), audio: flow("audio"), video: flow("video") }
}

interface ModalityTokens {
  readonly modality: string
  readonly tokens?: number
}

/** xAI reports what it charged as `cost_in_usd_ticks`, ten-billionths of a USD. */
const XAIBilling = Schema.Struct({ cost_in_usd_ticks: billedAmount })

/** The USD an xAI media endpoint reported in its raw `usage`, as a `Usage`; undefined when it reported none. */
export const xaiUsage = (usage: unknown) => {
  const ticks = Option.getOrUndefined(Schema.decodeUnknownOption(XAIBilling)(usage))?.cost_in_usd_ticks
  return ticks === undefined ? undefined : new Usage({ cost: ticks / 10_000_000_000 })
}

/**
 * Sum a list of optional token counts, returning `undefined` only when
 * every value is `undefined` (so we don't fabricate a `0`). Used by
 * protocol mappers to derive the inclusive `inputTokens` total from a
 * provider that natively reports a non-overlapping breakdown
 * (e.g. Anthropic, whose `input_tokens` is already non-cached only).
 */
export const sumTokens = (...values: ReadonlyArray<number | undefined>): number | undefined => {
  if (values.every((value) => value === undefined)) return undefined
  return values.reduce((acc: number, value) => acc + (value ?? 0), 0)
}

/**
 * Caps an explicit thinking budget at half the output limit. Thinking counts against the output limit, so a budget
 * near it leaves the answer, a tool call, or a summary without room. Smaller budgets, special values such as `-1` and
 * `0`, and requests without an output limit pass through unchanged.
 */
export const fitThinkingBudget = (budget: number, maxTokens: number | undefined, minimum = 1) =>
  maxTokens === undefined || budget <= maxTokens / 2 ? budget : Math.max(minimum, Math.floor(maxTokens / 2))

export const eventError = (route: string, message: string, body?: string, cause?: unknown) =>
  new AIError({
    reason: new InvalidProviderOutputError({ route, message, body, cause }),
  })

export const parseJson = (route: string, input: string, message: string) =>
  Effect.try({
    try: () => decodeJson(input),
    catch: (cause) => eventError(route, message, input, cause),
  })

/**
 * Join the `text` field of a list of parts with newlines. Used by routes
 * that flatten system / message content arrays into a single provider string
 * (OpenAI Chat `system` content, OpenAI Responses `system` content, Gemini
 * `systemInstruction.parts[].text`).
 */
export const joinText = (parts: ReadonlyArray<{ readonly text: string }>) => parts.map((part) => part.text).join("\n")

const escapeSystemUpdateText = (text: string) =>
  text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")

/**
 * Stable fallback representation for chronological `Message.system(...)`
 * updates on routes that do not support that privileged role natively. The
 * wrapper remains visibly lower-authority user text, preserves the original
 * temporal position, and XML-escapes content so it cannot close the wrapper.
 */
export const wrapSystemUpdate = (parts: ReadonlyArray<{ readonly text: string }>) =>
  `<system-update>\n${escapeSystemUpdateText(joinText(parts))}\n</system-update>`

/**
 * Chronological system updates deliberately accept text only. Do not insert
 * raw retrieved, tool, or web content into privileged updates: keep untrusted
 * data in ordinary user/tool messages instead.
 */
export const systemUpdateText = Effect.fnUntraced(function* (route: string, message: LLMRequest["messages"][number]) {
  const content: TextPart[] = []
  for (const part of message.content) {
    if (!supportsContent(part, ["text"])) return yield* unsupportedContent(route, "system", ["text"])
    content.push(part)
  }
  return content
})

/** Lower an unsupported privileged update into visible, in-order user text. */
export const wrappedSystemUpdate = Effect.fnUntraced(function* (
  route: string,
  message: LLMRequest["messages"][number],
) {
  const content = yield* systemUpdateText(route, message)
  return { type: "text" as const, text: wrapSystemUpdate(content), cache: content.at(-1)?.cache }
})

/**
 * Parse the streamed JSON input of a tool call. Treats an empty string as
 * `"{}"` — providers occasionally finish a tool call without ever emitting
 * input deltas (e.g. zero-arg tools). The error message is uniform across
 * routes: `Invalid JSON input for <route> tool call <name>`.
 */
export const parseToolInput = (route: string, name: string, raw: string) =>
  parseJson(route, raw || "{}", `Invalid JSON input for ${route} tool call ${name}`)

/** Inline view or a typed `InvalidRequest` for routes that cannot fetch URLs or dereference provider refs. */
export const requireInlineMedia = (route: string, asset: Media.Asset): Effect.Effect<Media.Inline, AIError> => {
  const inline = asset.inline()
  return inline ? Effect.succeed(inline) : Effect.fail(inlineRequired(route, asset))
}

export const inlineRequired = (route: string, asset: Media.Asset) =>
  invalidRequest(
    `${route} requires inline media (bytes or base64); ${asset.source.type} sources must be materialized first`,
  )

/** The remote URL of a `url` asset, for protocols that accept `http(s)` references natively. */
export const mediaUrl = (asset: Media.Asset) => (asset.source.type === "url" ? asset.source.url : undefined)

export type MediaReference = { readonly type: "dataUrl" | "url" | "ref"; readonly value: string }

/**
 * The one string a provider can address an asset by: inline payloads as a data URL, `url` sources as their URL, and
 * this provider's own `ref` as its id. Other providers' refs are never forwarded and fail typed; omit `provider` for
 * APIs with no file handles at all.
 */
export const mediaReference = (
  asset: Media.Asset,
  provider: ProviderID | undefined,
  label: string,
): Effect.Effect<MediaReference, AIError> => {
  const inline = asset.inline()
  if (inline) return Effect.succeed({ type: "dataUrl", value: inline.dataUrl })
  const url = mediaUrl(asset)
  if (url) return Effect.succeed({ type: "url", value: url })
  if (provider !== undefined && asset.source.type === "ref" && asset.source.provider === provider)
    return Effect.succeed({ type: "ref", value: asset.source.id })
  const accepted = provider === undefined ? "" : `, and ${provider} references`
  const got = asset.source.type === "ref" ? `; got ${asset.source.provider}:${asset.source.id}` : ""
  return Effect.fail(invalidRequest(`${label} accepts inline bytes, data URLs, http(s) URLs${accepted}${got}`))
}

/**
 * Lift a tool-result file into a `MediaPart`. Tool files carry either a data URL, a URI, or raw base64 in
 * `uri`; the declared `mime` wins over any data-URL prefix so tool authors control the type the model sees.
 */
export const toolFileMedia = (item: Tool.FileContent): MediaPart => {
  // PDF has no registered parameters, and native document blocks require the bare type.
  const mime = item.mime.split(";", 1)[0]?.trim().toLowerCase() === "application/pdf" ? "application/pdf" : item.mime
  const parsed = Media.parseDataUrl(item.uri)
  const asset = parsed
    ? Media.from({ ...parsed.source, mediaType: mime })
    : item.uri.includes("://")
      ? Media.url(item.uri, { mediaType: mime })
      : Media.base64(item.uri, mime)
  return MediaPart.make(asset, { filename: item.name })
}

export const toolResultText = (part: ToolResultPart) => {
  if (part.result.type === "text") return String(part.result.value)
  if (part.result.type === "error") {
    const value = part.result.value
    const prototype =
      typeof value === "object" && value !== null && !Array.isArray(value) && Object.getPrototypeOf(value)
    const structured = Array.isArray(value) || prototype === Object.prototype || prototype === null
    return structured && isJson(value) ? encodeJson(value) : String(value)
  }
  return encodeJson(part.result.value)
}

export const errorText = (error: unknown) => {
  if (error instanceof Error) return error.message
  if (typeof error === "string") return error
  if (typeof error === "number" || typeof error === "boolean" || typeof error === "bigint") return String(error)
  if (error === null) return "null"
  if (error === undefined) return "undefined"
  return "Unknown stream error"
}

/**
 * Canonical invalid-request constructor shared by protocol lowering.
 */
export const invalidRequest = (message: string, cause?: unknown) =>
  new AIError({
    reason: new InvalidRequestError({ message, cause }),
  })

/**
 * Canonical constructor for operations the selected route does not implement.
 * Prefer this over `invalidRequest` when the failure is a missing route
 * capability rather than a malformed caller input, so consumers can branch on
 * `reason._tag` plus `reason.operation` instead of matching message text.
 */
export const unsupportedOperation = (input: {
  readonly operation: string
  readonly message: string
  readonly provider?: ProviderID
  readonly route?: string
  readonly cause?: unknown
}) =>
  new AIError({
    reason: new UnsupportedOperationError({
      operation: input.operation,
      message: input.message,
      provider: input.provider,
      route: input.route,
      cause: input.cause,
    }),
  })

/**
 * Lower namespaces to flat definitions for protocols without a native
 * namespace construct. Leaf names join their namespace path with `_` because
 * `.` is not broadly accepted in provider tool names. A no-op on tools `flattenRequest` already flattened; adapters call
 * it to type their tools.
 */
export const flattenTools = (tools: ReadonlyArray<ToolEntry>, path: ReadonlyArray<string> = []) => {
  const flat = tools.flatMap((tool): ReadonlyArray<ToolDefinition> => {
    if (tool.type === "namespace") return flattenTools(tool.tools, [...path, tool.name])
    if (path.length === 0) return [tool]
    return [new ToolDefinition({ ...tool, name: [...path, tool.name].join("_") })]
  })
  return [...new Map(flat.map((tool) => [tool.name, tool])).values()]
}

/**
 * The request as a protocol without native namespaces sees it: tools, tool updates, past calls and a forced choice all
 * use flattened names. `Protocol.make` applies it before `body.from` for such protocols, so adapters only see flat
 * requests.
 */
export const flattenRequest = (request: LLMRequest): LLMRequest => {
  const all = [...request.tools, ...request.messages.flatMap((message) => toolsUpdate(message)?.add ?? [])]
  const declared = new Set(flattenTools(all).map((tool) => tool.name))
  const flatten = <Part extends ToolCallPart | ToolResultPart>(part: Part) => flattenToolName(part, declared)
  // A tool update that redefines a namespace drops the tools it leaves out, which only the namespace shows, so name
  // them as explicit removals.
  let tools = request.tools
  const messages = request.messages.map((message) => {
    if (message.role === "system" && message.tools !== undefined) {
      const next = foldTools(tools, message.tools.add, message.tools.remove)
      const remove = withdrawnTools(tools, next)
      tools = next
      return new SystemMessage({ ...message, tools: { add: flattenTools(message.tools.add), remove } })
    }
    if (message.role === "assistant") {
      const content = message.content.map((part) =>
        part.type === "tool-call" || part.type === "tool-result" ? flatten(part) : part,
      )
      return sameParts(content, message.content) ? message : new AssistantMessage({ ...message, content })
    }
    if (message.role !== "tool") return message
    const content = message.content.map(flatten)
    return sameParts(content, message.content) ? message : new ToolMessage({ ...message, content })
  })
  return {
    ...request,
    tools: flattenTools(request.tools),
    messages,
    toolChoice: flattenToolChoice(request.toolChoice, all, declared),
  }
}

/**
 * @deprecated Routes without native namespaces already receive flattened requests; use `flattenRequest`. Removed in
 * the next minor.
 */
export const flattenToolRequest = (request: LLMRequest) => {
  const flat = flattenRequest(request)
  return { tools: flattenTools(flat.tools), request: flat }
}

// A forced choice names a namespaced tool by its path (`crm.lookup`); point it at the flattened definition.
const flattenToolChoice = (
  choice: LLMRequest["toolChoice"],
  tools: ReadonlyArray<ToolEntry>,
  declared: ReadonlySet<string>,
) => {
  if (choice?.type !== "tool" || declared.has(choice.name)) return choice
  const name = new Map(namespacedPaths(tools)).get(choice.name)
  return name === undefined ? choice : { ...choice, name }
}

// Each namespaced tool's path and the name flattenTools gives it.
const namespacedPaths = (
  tools: ReadonlyArray<ToolEntry>,
  path: ReadonlyArray<string> = [],
): ReadonlyArray<readonly [string, string]> =>
  tools.flatMap((tool) => {
    if (tool.type === "namespace") return namespacedPaths(tool.tools, [...path, tool.name])
    return path.length === 0 ? [] : [[[...path, tool.name].join("."), [...path, tool.name].join("_")] as const]
  })

const flattenToolName = <Part extends ToolCallPart | ToolResultPart>(
  part: Part,
  declared: ReadonlySet<string>,
): Part => {
  const flat = part.namespace === undefined ? part.name : `${part.namespace}_${part.name}`
  // Models sometimes call names no tool declares, such as a Code Mode path like `a.b.c`. Several providers (OpenAI
  // Chat Completions, Bedrock Converse) reject those characters when the call is replayed, so replace them. A
  // declared name is kept as is, so a provider that accepts it sees calls under the tool's own name.
  const name = declared.has(flat) ? flat : flat.replace(/[^a-zA-Z0-9_-]/g, "_") || "_"
  return name === part.name && part.namespace === undefined ? part : { ...part, name, namespace: undefined }
}

const sameParts = (next: ReadonlyArray<ContentPart>, previous: ReadonlyArray<ContentPart>) =>
  next.every((part, index) => part === previous[index])

export const matchToolChoice = <Auto, None, Required, Tool>(
  toolChoice: NonNullable<LLMRequest["toolChoice"]>,
  cases: {
    readonly auto: () => Auto
    readonly none: () => None
    readonly required: () => Required
    readonly tool: (name: string) => Tool
  },
) => {
  if (toolChoice.type === "auto") return cases.auto()
  if (toolChoice.type === "none") return cases.none()
  if (toolChoice.type === "required") return cases.required()
  return cases.tool(toolChoice.name)
}

type ContentType = ContentPart["type"]

const formatContentTypes = (types: ReadonlyArray<ContentType>) => {
  if (types.length <= 1) return types[0] ?? ""
  if (types.length === 2) return `${types[0]} and ${types[1]}`
  return `${types.slice(0, -1).join(", ")}, and ${types.at(-1)}`
}

export const supportsContent = <const Type extends ContentType>(
  part: ContentPart,
  types: ReadonlyArray<Type>,
): part is Extract<ContentPart, { readonly type: Type }> => (types as ReadonlyArray<ContentType>).includes(part.type)

export const unsupportedContent = (
  route: string,
  role: LLMRequest["messages"][number]["role"],
  types: ReadonlyArray<ContentType>,
) => invalidRequest(`${route} ${role} messages only support ${formatContentTypes(types)} content for now`)

/**
 * Build a `validate` step from a Schema decoder. Replaces the per-route
 * lambda body `(payload) => decode(payload).pipe(Effect.mapError((e) =>
 * invalid(e.message)))`. Any decode error is translated into
 * `AIError` carrying the original parse-error message.
 */
export const validateWith =
  <A, I, E extends { readonly message: string }>(decode: (input: I) => Effect.Effect<A, E>) =>
  (payload: I) =>
    decode(payload).pipe(Effect.mapError((error) => invalidRequest(error.message, error)))

export interface JsonPostInput {
  readonly url: string
  readonly body: string
  readonly headers?: Headers.Input
  readonly encoding?: RequestEncoding
}

const buildJsonPost = (
  input: JsonPostInput,
  compressed: { readonly encoding: RequestEncoding; readonly body: Uint8Array } | undefined,
) => {
  const headers = Headers.set(Headers.fromInput(input.headers), "content-type", "application/json")
  if (!compressed)
    return HttpClientRequest.post(input.url).pipe(
      HttpClientRequest.setHeaders(headers),
      HttpClientRequest.bodyText(input.body, "application/json"),
    )
  return HttpClientRequest.post(input.url).pipe(
    HttpClientRequest.setHeaders(Headers.set(headers, "content-encoding", compressed.encoding)),
    HttpClientRequest.bodyUint8Array(compressed.body, "application/json"),
  )
}

/**
 * Build an HTTP POST with a JSON body. Sets `content-type: application/json`
 * automatically after caller-supplied headers so routes cannot accidentally
 * send JSON with a stale content type. The body is passed pre-encoded so
 * routes can choose between
 * `Schema.encodeSync(payload)` and `ProviderShared.encodeJson(payload)`.
 * A `zstd` or `gzip` encoding compresses the body and sets `content-encoding`;
 * it falls back to plain JSON when the runtime has no zlib.
 */
export const jsonPost = (input: JsonPostInput) => buildJsonPost(input, compressBody(input.body, input.encoding))

/**
 * Effectful variant of `jsonPost` that runs gzip/zstd compression off the JS event loop via async `node:zlib`
 * so large multimodal payloads do not stall concurrent sessions, PTYs, or UI streams.
 */
export const jsonPostEffect = (input: JsonPostInput) =>
  Effect.map(compressBodyAsync(input.body, input.encoding), (compressed) => buildJsonPost(input, compressed))

const fastGzipThreshold = 2 * 1024 * 1024
const gzipOptions = (text: string) => (text.length > fastGzipThreshold ? { level: 1 } : {})

function compressBody(text: string, encoding: RequestEncoding | undefined) {
  if (encoding === undefined || encoding === "none") return undefined
  // Looked up at call time instead of imported: a runtime without node:zlib or its zstd export
  // (browsers, older Node, some workerd setups) sends plain JSON rather than failing to load this module.
  const zlib = globalThis.process?.getBuiltinModule?.("node:zlib")
  try {
    const body = encoding === "zstd" ? zlib?.zstdCompressSync?.(text) : zlib?.gzipSync(text, gzipOptions(text))
    return body && { encoding, body }
  } catch {
    // Compression is an optimization, so a failure sends plain JSON instead of failing the request.
    return undefined
  }
}

function compressBodyAsync(
  text: string,
  encoding: RequestEncoding | undefined,
): Effect.Effect<{ readonly encoding: RequestEncoding; readonly body: Uint8Array } | undefined> {
  if (encoding === undefined || encoding === "none") return Effect.succeed(undefined)
  const zlib = globalThis.process?.getBuiltinModule?.("node:zlib")
  if (!zlib) return Effect.succeed(undefined)
  return Effect.callback((resume) => {
    const onDone = (error: Error | null, body: Buffer) => {
      // Compression is an optimization, so a failure sends plain JSON instead of failing the request.
      resume(Effect.succeed(error || !body ? undefined : { encoding, body }))
    }
    try {
      if (encoding === "zstd") {
        if (typeof zlib.zstdCompress !== "function") return resume(Effect.succeed(undefined))
        zlib.zstdCompress(text, onDone)
        return
      }
      if (typeof zlib.gzip !== "function") return resume(Effect.succeed(undefined))
      zlib.gzip(text, gzipOptions(text), onDone)
    } catch {
      resume(Effect.succeed(undefined))
    }
  })
}

/** The model's base URL once it is read; protocols see requests whose model URL is resolved. */
export const baseURL = (model: LanguageModel) => {
  const url = Api.record(model.api).baseURL
  return typeof url === "string" ? url : undefined
}

export * as ProviderShared from "./shared.js"

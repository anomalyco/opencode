import { Duration, Option, Schema, Struct } from "effect"
import type { MaxTokensField } from "@opencode/schema/model-compatibility"
import type { Api } from "../api.js"
import type { ApiKeyInput } from "../secret.js"
import { isModel, type Model } from "../model.js"
import { isRecord } from "../utils/record.js"

/** Any JSON value. Declared locally so Promise types never reference `effect/Schema`. */
export type Json = string | number | boolean | null | ReadonlyArray<Json> | { readonly [key: string]: Json }
export const Json: Schema.Codec<Json> = Schema.Json

/** A JSON object. */
export type JsonObject = { readonly [key: string]: Json }

export const JsonSchema = Schema.Record(Schema.String, Schema.Unknown)
export type JsonSchema = { readonly [x: string]: unknown }

export const mergeJsonRecords = (
  ...items: ReadonlyArray<Record<string, unknown> | undefined>
): Record<string, unknown> | undefined => {
  const defined = items.filter((item): item is Record<string, unknown> => item !== undefined)
  if (defined.length === 0) return undefined
  if (defined.length === 1 && Object.values(defined[0]).every((value) => value !== undefined)) return defined[0]
  const result: Record<string, unknown> = {}
  for (const item of defined) {
    for (const [key, value] of Object.entries(item)) {
      if (value === undefined) continue
      result[key] = isRecord(result[key]) && isRecord(value) ? mergeJsonRecords(result[key], value) : value
    }
  }
  return Object.keys(result).length === 0 ? undefined : result
}

const arrayAt = (record: Record<string, unknown> | undefined, path: ReadonlyArray<string>) => {
  const value = path.reduce<unknown>((value, key) => (isRecord(value) ? value[key] : undefined), record)
  return Array.isArray(value) ? (value as ReadonlyArray<unknown>) : undefined
}

const setAt = (
  record: Record<string, unknown>,
  path: ReadonlyArray<string>,
  value: unknown,
): Record<string, unknown> => {
  const [key, ...rest] = path
  if (key === undefined) return record
  if (rest.length === 0) return { ...record, [key]: value }
  const child = record[key]
  return { ...record, [key]: setAt(isRecord(child) ? child : {}, rest, value) }
}

/**
 * Sets each array at `paths` in `target` to the deduplicated union of that array across `sources`, in order. A path
 * fewer than two sources hold an array at keeps `target` as it is, so every other array keeps replacement semantics.
 */
export const unionJsonArrays = (
  target: Record<string, unknown>,
  paths: ReadonlyArray<ReadonlyArray<string>>,
  ...sources: ReadonlyArray<Record<string, unknown> | undefined>
): Record<string, unknown> =>
  paths.reduce((result, path) => {
    const arrays = sources.flatMap((source) => arrayAt(source, path) ?? [])
    const count = sources.filter((source) => arrayAt(source, path) !== undefined).length
    if (count < 2) return result
    return setAt(result, path, [...new Set(arrays)])
  }, target)

const mergeStringRecords = (
  ...items: ReadonlyArray<Record<string, string> | undefined>
): Record<string, string> | undefined => {
  const defined = items.filter((item): item is Record<string, string> => item !== undefined)
  if (defined.length === 0) return undefined
  if (defined.length === 1) return defined[0]
  const result = Object.fromEntries(
    defined.flatMap((item) =>
      Object.entries(item).filter((entry): entry is [string, string] => entry[1] !== undefined),
    ),
  )
  return Object.keys(result).length === 0 ? undefined : result
}

export const NativeOptions = Schema.Record(Schema.String, Schema.Unknown)
export type NativeOptions = Schema.Schema.Type<typeof NativeOptions>

/** The provider options requests on a model take. */
export type NativeOptionsOf<M> = M extends { readonly "~options"?: infer Options } ? NonNullable<Options> : never

export const NativeMetadata = Schema.Record(Schema.String, Schema.Record(Schema.String, Schema.Unknown)).annotate({
  identifier: "AI.NativeMetadata",
})
export type NativeMetadata = Schema.Schema.Type<typeof NativeMetadata>

export const mergeNativeOptions = (...items: ReadonlyArray<NativeOptions | undefined>): NativeOptions | undefined =>
  mergeJsonRecords(...items)

/** Milliseconds for an HTTP timeout, or `false` to disable it. */
export const HttpTimeout = Schema.Union([Schema.Number.check(Schema.isGreaterThan(0)), Schema.Literal(false)])
export type HttpTimeout = Schema.Schema.Type<typeof HttpTimeout>

/** Applied to `timeout.headers` when a request leaves it unset. */
export const DEFAULT_HTTP_TIMEOUT_MS = 300_000

/**
 * Applied to `timeout.chunk` when a request leaves it unset. Some providers, such as DeepSeek, have specifically asked
 * clients to allow at least 15 minutes, because their models can stream nothing for minutes while they reason.
 */
export const DEFAULT_CHUNK_TIMEOUT_MS = 900_000

/** `Content-Encoding` for JSON request bodies; `none` sends plain JSON. */
export const RequestEncoding = Schema.Literals(["zstd", "gzip", "none"])
export type RequestEncoding = Schema.Schema.Type<typeof RequestEncoding>

/** PEM client certificate and private key, with the passphrase of an encrypted key. */
export interface ClientTls {
  readonly cert: string
  readonly key: string
  readonly passphrase?: string
}

/**
 * Per-phase time limits, each `false` to disable it. The Effect API takes any `Duration.Input`, where a number is
 * milliseconds; the Promise API takes milliseconds.
 */
export interface TimeoutConfig<Time = Duration.Input> {
  /** The whole request, from send until the response completes. Unbounded when unset. */
  readonly total?: Time | false
  /** Until response headers arrive. */
  readonly headers?: Time | false
  /** Between streamed response chunks once headers have arrived. */
  readonly chunk?: Time | false
}

/** A limit for the whole request, `false` to disable it, or per-phase limits. */
export type RequestTimeout<Time = Duration.Input> = Time | false | TimeoutConfig<Time>

/** Per-phase limits decoded from a `RequestTimeout`, defaults applied; a disabled phase is `Duration.infinity`. */
export interface Timeouts {
  readonly total: Duration.Duration
  readonly headers: Duration.Duration
  readonly chunk: Duration.Duration
}

/** HTTP settings shared by requests, models and routes. */
export interface HttpOptions<Time = Duration.Input> {
  /** Merged over the provider's headers; these win. */
  readonly headers?: Record<string, string>
  /** Applied to every HTTP request. */
  readonly timeout?: RequestTimeout<Time>
  readonly query?: Record<string, string>
  /** Deep-merged over the provider-native JSON body. */
  readonly body?: Record<string, unknown>
  /** Compression for JSON request bodies. Only set it for endpoints known to decode it. */
  readonly encoding?: RequestEncoding
  /** Client certificate presented to HTTPS endpoints that request one (mutual TLS). */
  readonly tls?: ClientTls
}

/** The HTTP option types with their time limits as `Time`, for an API to narrow from one definition. */
export interface HttpOptionTypes<Time> {
  readonly timeout: RequestTimeout<Time>
  readonly timeoutConfig: TimeoutConfig<Time>
  readonly options: HttpOptions<Time>
  readonly request: RequestHttpOptions<Time>
}

/** HTTP settings for one request. */
export interface RequestHttpOptions<Time = Duration.Input> extends HttpOptions<Time> {
  /** Sends this call through `fetch` instead of the client's HTTP executor. */
  readonly fetch?: typeof globalThis.fetch
}

/** A request, or request input, of the Effect API with its `http` time limits in milliseconds. */
export type PromiseRequest<Request> = Request extends unknown
  ? Omit<Request, "http"> & { readonly http?: HttpOptionTypes<number>["request"] }
  : never

/**
 * Deployment transport settings of models and APIs. Both APIs share models and APIs, so their time limits are
 * milliseconds; a request's own `http` takes a `Duration` in the Effect API.
 */
export interface TransportOptions {
  readonly http?: HttpOptions<number>
}

/** The fields every request shares, whatever its modality. */
export interface BaseRequest<Model, Options = NativeOptions> {
  readonly model: Model
  /** Provider options. Keys the model's API types map to its own fields; any other key is sent as written. */
  readonly native?: Options
  readonly http?: RequestHttpOptions
  /** This call's API key, sent the way the model's API sends one; it wins over the provider's credential. */
  readonly apiKey?: ApiKeyInput
}

export const timeoutConfig = <Time extends Duration.Input>(
  timeout: RequestTimeout<Time> | undefined,
): TimeoutConfig<Time> => (isTimeoutConfig(timeout) ? timeout : { total: timeout })

const DEFAULT_HTTP_TIMEOUT = Duration.millis(DEFAULT_HTTP_TIMEOUT_MS)
const DEFAULT_CHUNK_TIMEOUT = Duration.millis(DEFAULT_CHUNK_TIMEOUT_MS)
export const DEFAULT_TIMEOUTS: Timeouts = {
  total: Duration.infinity,
  headers: DEFAULT_HTTP_TIMEOUT,
  chunk: DEFAULT_CHUNK_TIMEOUT,
}

const DURATION_FIELDS = new Set([
  "weeks",
  "days",
  "hours",
  "minutes",
  "seconds",
  "milliseconds",
  "microseconds",
  "nanoseconds",
])
const TIMEOUT_CONFIG_FIELDS = new Set(["total", "headers", "chunk"])

const isFiniteNonNegative = (value: unknown): value is number =>
  typeof value === "number" && Number.isFinite(value) && value >= 0

const parseDurationObject = (value: Record<string, unknown>): Option.Option<Duration.Duration> => {
  const entries = Object.entries(value)
  if (entries.length === 0) return Option.none()
  const valid = entries.every(
    ([key, item]) => DURATION_FIELDS.has(key) && (item === undefined || isFiniteNonNegative(item)),
  )
  if (!valid) return Option.none()
  return Duration.fromInput(value as Duration.DurationObject)
}

const parseTimeoutValue = (value: unknown, fallback: Duration.Duration): Option.Option<Duration.Duration> => {
  if (value === undefined) return Option.some(fallback)
  if (value === false) return Option.some(Duration.infinity)
  if (typeof value === "number") return isFiniteNonNegative(value) ? Option.some(Duration.millis(value)) : Option.none()
  if (typeof value === "bigint") return value >= 0n ? Option.some(Duration.nanos(value)) : Option.none()
  if (typeof value === "string") {
    const parsed = Duration.fromInput(value as Duration.Input)
    return Option.isSome(parsed) && Duration.isGreaterThanOrEqualTo(parsed.value, Duration.zero)
      ? parsed
      : Option.none()
  }
  if (Duration.isDuration(value))
    return Duration.isGreaterThanOrEqualTo(value, Duration.zero) ? Option.some(value) : Option.none()
  if (Array.isArray(value)) {
    if (value.length !== 2 || !isFiniteNonNegative(value[0]) || !isFiniteNonNegative(value[1])) return Option.none()
    return Duration.fromInput([value[0], value[1]])
  }
  if (isRecord(value)) return parseDurationObject(value)
  return Option.none()
}

/**
 * Parse a `RequestTimeout` into the `Duration` of each phase, rejecting malformed, negative, or non-finite values.
 * Unlike headers and chunks, `total` has no default, and a zero `total` means no whole-request limit, as it always has.
 */
export const parseTimeouts = (timeout: unknown): Option.Option<Timeouts> => {
  if (timeout === undefined) return Option.some(DEFAULT_TIMEOUTS)
  const config: TimeoutConfig<unknown> = isTimeoutConfig(timeout as RequestTimeout)
    ? (timeout as TimeoutConfig<unknown>)
    : { total: timeout }
  const total = parseTimeoutValue(config.total, Duration.infinity)
  const headers = parseTimeoutValue(config.headers, DEFAULT_HTTP_TIMEOUT)
  const chunk = parseTimeoutValue(config.chunk, DEFAULT_CHUNK_TIMEOUT)
  if (Option.isNone(total) || Option.isNone(headers) || Option.isNone(chunk)) return Option.none()
  return Option.some({
    total: Duration.isZero(total.value) ? Duration.infinity : total.value,
    headers: headers.value,
    chunk: chunk.value,
  })
}

/** Decode one time option: `fallback` when unset, `Duration.infinity` when `false`. */
export const decodeTimeout = (timeout: Duration.Input | false | undefined, fallback: Duration.Duration) =>
  Option.getOrThrowWith(parseTimeoutValue(timeout, fallback), () => new Error(`Invalid timeout: ${String(timeout)}`))

// A `Duration`, a `[seconds, nanos]` tuple and a `Duration.DurationObject` are objects too.
const isTimeoutConfig = <Time extends Duration.Input>(
  timeout: RequestTimeout<Time> | undefined,
): timeout is TimeoutConfig<Time> =>
  isRecord(timeout) &&
  !Duration.isDuration(timeout) &&
  Object.keys(timeout).every((key) => TIMEOUT_CONFIG_FIELDS.has(key))

const last = <A>(values: ReadonlyArray<A | undefined>) => values.findLast((value) => value !== undefined)

const someDefined = <A extends object>(value: A) =>
  Object.values(value).some((item) => item !== undefined) ? value : undefined

/** Merge transport settings; later items win, headers, query and body merge by key. */
export const mergeTransport = <Time extends Duration.Input = Duration.Input>(
  ...items: ReadonlyArray<{ readonly http?: HttpOptions<Time> } | undefined>
): { readonly http?: HttpOptions<Time> } => {
  const http = items.map((item) => item?.http)
  const timeouts = http.map((item) => timeoutConfig(item?.timeout))
  return {
    http: someDefined({
      headers: mergeStringRecords(...http.map((item) => item?.headers)),
      timeout: someDefined({
        total: last(timeouts.map((item) => item.total)),
        headers: last(timeouts.map((item) => item.headers)),
        chunk: last(timeouts.map((item) => item.chunk)),
      }),
      query: mergeStringRecords(...http.map((item) => item?.query)),
      body: mergeJsonRecords(...http.map((item) => item?.body)),
      encoding: last(http.map((item) => item?.encoding)),
      tls: last(http.map((item) => item?.tls)),
    }),
  }
}

/** Portable sampling knobs, set at the top level of text requests, model defaults and route defaults. */
export const GenerationOptions = Schema.Struct({
  maxTokens: Schema.optionalKey(Schema.Number),
  temperature: Schema.optionalKey(Schema.Number),
  topP: Schema.optionalKey(Schema.Number),
  topK: Schema.optionalKey(Schema.Number),
  frequencyPenalty: Schema.optionalKey(Schema.Number),
  presencePenalty: Schema.optionalKey(Schema.Number),
  seed: Schema.optionalKey(Schema.Number),
  stop: Schema.optionalKey(Schema.Array(Schema.String)),
})
export interface GenerationOptionsFields extends Schema.Schema.Type<typeof GenerationOptions> {}

/** Pick the generation knobs out of each item; later items win per knob. */
// `Object.fromEntries` can't carry the field names back to the type.
export const mergeGeneration = (...items: ReadonlyArray<GenerationOptionsFields | undefined>) =>
  Object.fromEntries(
    Struct.keys(GenerationOptions.fields).map((key) => [key, last(items.map((item) => item?.[key]))]),
  ) as GenerationOptionsFields

/** Options a model applies under each request: the same keys as a request, and the request wins. */
export interface ModelOptions extends TransportOptions {
  readonly native?: NativeOptions
}

/** A language model's options, which also carry the portable sampling knobs. */
export interface RequestOptions extends ModelOptions, GenerationOptionsFields {}

/** Merge model options; later items win per key. Empty results are `undefined`. */
export const mergeRequestOptions = (
  ...items: ReadonlyArray<RequestOptions | undefined>
): RequestOptions | undefined => {
  const merged = Object.entries({
    ...mergeTransport(...items),
    ...mergeGeneration(...items),
    native: mergeNativeOptions(...items.map((item) => item?.native)),
  }).filter(([, value]) => value !== undefined)
  return merged.length === 0 ? undefined : (Object.fromEntries(merged) as RequestOptions)
}

/** Provider-defined string enum: known values for autocomplete, any string accepted. */
export type OpenString<Known extends string> = Known | (string & {})

export const ReasoningEfforts = ["none", "minimal", "low", "medium", "high", "xhigh", "max"] as const
export type ReasoningEffort = OpenString<(typeof ReasoningEfforts)[number]>
export const ReasoningEffort = Schema.declare<ReasoningEffort>(
  (value): value is ReasoningEffort => typeof value === "string",
  { title: "ReasoningEffort" },
)

/** Tool schema sanitizer for a model family. `none` opts out of the protocol and model-name defaults. */
export type LanguageModelSanitizerCompatibility = "gemini" | "moonshot" | "none"

/** How the model's endpoint departs from its protocol on the wire; the protocol adapts each request to it. */
export interface LanguageModelCompatibility {
  readonly sanitizer?: LanguageModelSanitizerCompatibility
  readonly reasoningField?: string
  /** Require every assistant message to include its reasoning field, even when empty. */
  readonly requireReasoning?: boolean
  readonly maxTokensField?: MaxTokensField
  readonly requireFinishReason?: boolean
  readonly requireAssistantAfterTool?: boolean
  /** Send `""` instead of `null` content on assistant messages that only carry tool calls. */
  readonly requireAssistantContent?: boolean
  readonly zaiToolStream?: boolean
  readonly requireSignature?: boolean
}

/**
 * What the model accepts on its API: models.dev v2 `capabilities` in camelCase, with the API's own overrides merged in.
 * Unset fields keep the protocol default, which may still guess from the provider, base URL or model ID.
 */
export interface Capabilities {
  readonly tools?: {
    readonly supported?: boolean
    /** Accepts `strict` on function tools. OpenAI Chat detects it from the provider when unset. */
    readonly strict?: boolean
    readonly choice?: ReadonlyArray<"auto" | "none" | "required" | "tool">
    readonly search?: boolean
    /** Input formats accepted by custom (free-form) tools. Unset or empty: freeform tools go out as JSON tools. */
    readonly freeform?: ReadonlyArray<"text" | "lark" | "regex">
    /**
     * Tool changes the model takes mid-conversation without changing the leading tool declaration, so the prompt
     * cache holds. `add`: declares a tool not declared before. `remove`: withdraws a declared tool. `replace`:
     * declares a tool under a name declared before (a redefinition, or re-adding a removed tool). Unset or empty:
     * every change folds into the top-level tools. Anthropic Messages sends all three as native blocks. OpenAI
     * Responses needs `add` for any of them: it declares every tool in `additional_tools` items with a short
     * incremental-update hint before each later item, and announces a removal as developer text while the tool
     * stays declared, so list `remove` only for models that follow that announcement.
     */
    readonly updates?: ReadonlyArray<"add" | "remove" | "replace">
    /**
     * Accepts async tool calls: the model continues past a call whose result is `running` and takes the final result
     * in a later request. Only protocols that lower async tools honor it, so far OpenAI Responses (`async: true` on the
     * tool). Elsewhere, or unset, async tools are ordinary tools and running results fold into final ones.
     */
    readonly async?: boolean
  }
  readonly reasoning?: {
    readonly supported?: boolean
    readonly default?:
      | { readonly type: "toggle"; readonly value: boolean }
      | { readonly type: "effort"; readonly value: ReasoningEffort }
      | { readonly type: "budget"; readonly value: number }
    readonly toggle?: boolean
    readonly effort?: ReadonlyArray<ReasoningEffort>
    readonly budget?: { readonly min?: number; readonly max?: number }
    /** Accepts per-message effort updates. Detected from the model ID when unset. */
    readonly updates?: boolean
    /** Accepts Anthropic's thinking-prefix mismatch controls (`block_binding`). Detected from the model ID when unset. */
    readonly blockBinding?: boolean
  }
  readonly cache?:
    | false
    | {
        readonly implicit?: true | { readonly ttl?: ReadonlyArray<CacheTTL>; readonly minTokens?: number }
        /**
         * Accepts the request's `affinity` in the body, such as `prompt_cache_key`. OpenAI Chat omits it unless
         * this is true; other protocols omit it only when this is false. Session-affinity headers still flow regardless.
         */
        readonly affinity?: boolean
        /**
         * Takes inline cache markers. The automatic policy places them on `targets` (all three when unset), at most
         * `maxBreakpoints` (4 when unset) counting the request's own, and a request's `cache` object only narrows
         * them. Unset: the endpoint caches without markers, so none are placed. On Bedrock, IDs that don't name a
         * cache-capable Claude release, such as application inference profile ARNs, opt in with `targets` listing
         * `tools`.
         */
        readonly explicit?:
          | true
          | {
              readonly ttl?: ReadonlyArray<CacheTTL>
              readonly maxBreakpoints?: number
              readonly targets?: ReadonlyArray<"tools" | "system" | "messages">
              readonly minTokens?: number
            }
      }
  readonly structuredOutput?: boolean
  readonly temperature?: boolean
  readonly topP?: boolean
  readonly topK?: boolean
  /** Accepts mid-conversation system messages. Anthropic Messages detects it from the model ID when unset. */
  readonly systemUpdates?: boolean
  /** Accepts `store`. OpenAI Chat detects it from the provider when unset. */
  readonly store?: boolean
  /** Accepts `stream_options.include_usage`. OpenAI Chat defaults to true. */
  readonly streamUsage?: boolean
  readonly serviceTier?: ReadonlyArray<OpenString<"flex" | "priority" | "fast" | "ultrafast" | "standby">>
}

/** Capability layers merged in order: a later layer's fields replace an earlier one's, one level deep. */
export const mergeCapabilities = (...layers: ReadonlyArray<Capabilities | undefined>): Capabilities | undefined => {
  const defined = layers.filter((layer) => layer !== undefined)
  if (defined.length === 0) return undefined
  return defined.reduce<Capabilities>(
    (merged, layer) =>
      Object.fromEntries(
        [...new Set([...Struct.keys(merged), ...Struct.keys(layer)])].flatMap((key) => {
          const before = merged[key]
          const after = layer[key]
          if (after === undefined) return before === undefined ? [] : [[key, before]]
          if (isRecord(before) && isRecord(after)) return [[key, { ...before, ...after }]]
          return [[key, after]]
        }),
      ),
    {},
  )
}

/** A model's token limits. */
export interface Limits {
  readonly context?: number
  readonly input?: number
  readonly output?: number
}

/**
 * What a model costs: models.dev v2 `cost` in camelCase. Prices are USD per million units of `unit` (tokens when
 * unset). An override replaces the prices it sets while its `when` holds; a multiplier scales them.
 */
export interface Cost {
  readonly text?: ModalityCost
  readonly image?: ModalityCost
  readonly audio?: ModalityCost
  readonly video?: ModalityCost
  readonly webSearch?: {
    readonly price: number
    readonly overrides?: ReadonlyArray<Override<{ readonly price?: number }>>
  }
  readonly multipliers?: ReadonlyArray<{ readonly when: CostWhen; readonly factor: CostFactor }>
}

export interface ModalityCost {
  readonly input?: InputPrices & Priced<InputPrices>
  readonly output?: OutputPrices & Priced<OutputPrices>
}

interface InputPrices {
  readonly price: number
  readonly cache?: CachePrices & { readonly explicit?: CachePrices }
}

interface OutputPrices {
  readonly price: number
  readonly reasoning?: number
}

/** A cache write price, or one per cache lifetime. */
interface CachePrices {
  readonly read?: number
  readonly write?: number | { readonly [ttl: string]: number }
  readonly storage?: number
}

interface Priced<Prices> {
  readonly unit?: OpenString<"token" | "character" | "image" | "megapixel" | "second" | "minute">
  readonly overrides?: ReadonlyArray<Override<Partial<Prices>>>
}

type Override<Prices> = { readonly when: CostWhen } & Prices

/** A factor for every price, or one per modality or price. */
export type CostFactor = number | { readonly [key: string]: CostFactor }

type CostValue = string | number | boolean

export type CostCondition =
  | { readonly equals: CostValue }
  | { readonly in: ReadonlyArray<CostValue> }
  | { readonly gt: number | string }
  | { readonly gte: number | string }
  | { readonly lt: number | string }
  | { readonly lte: number | string }
  | { readonly minItems: number }

/** When a price applies: every listed condition holds, and `all`, `any` and `not` combine more. */
export type CostWhen = {
  readonly [Key in
    | "context"
    | "duration"
    | "megapixels"
    | "inputImages"
    | "serviceTier"
    | "region"
    | "date"
    | "utcDays"
    | "utcHours"
    | "holiday"
    | "thinking"
    | "resolution"
    | "quality"
    | "aspectRatio"
    | "generateAudio"
    | "mode"
    | "inputVideo"
    | "fps"
    | "steps"
    | "searchContextSize"
    | "speakerLabels"
    | "keytermsPrompt"
    | "domain"
    | "websocket"
    | "style"
    | "voiceControl"
    | "batch"]?: CostCondition
} & {
  readonly all?: ReadonlyArray<CostWhen>
  readonly any?: ReadonlyArray<CostWhen>
  readonly not?: CostWhen
}

/** What a model takes and returns: `text`, a media kind such as `image`, or a MIME type such as `image/png`. */
export interface Modalities {
  readonly input: ReadonlyArray<string>
  readonly output: ReadonlyArray<string>
}

/** A model on a language API: the plain `Model` record of kind `language`. */
export type LanguageModel<
  Options extends NativeOptions = NativeOptions,
  Compact extends Api.CompactionCapability | undefined = Api.CompactionCapability | undefined,
> = Model<"language", Options, Compact>

export const LanguageModelSchema = Schema.declare((value): value is LanguageModel => isModel(value, "language"), {
  expected: "AI.LanguageModel",
})

// Provider cache lifetime such as "5m", "30m", "1h" or "24h", in models.dev's duration format. It is sent as given;
// each provider accepts its own set, and omitting it keeps the provider default.
export const CacheTTL = Schema.TemplateLiteral([Schema.Number, Schema.Literals(["ms", "s", "m", "h", "d"])]).check(
  Schema.isPattern(/^\d+(ms|s|m|h|d)$/),
)
export type CacheTTL = typeof CacheTTL.Type

export class CacheHint extends Schema.Class<CacheHint>("AI.CacheHint")({
  type: Schema.Literals(["ephemeral", "persistent"]),
  ttl: Schema.optional(CacheTTL),
}) {}

// Auto-placement policy for prompt caching. The protocol-neutral lowering step
// reads this and injects `CacheHint`s at the configured boundaries; the
// per-protocol body builders then translate those hints into wire markers as
// usual. `"auto"` is the default for agent loops — it places
// breakpoints at the last tool definition, the first and last distinct system
// parts, and the conversation tail so recent prefixes remain reusable during
// tool loops.
//
// Pass `"none"` to opt out entirely (the legacy behavior). In the object form,
// a key that is set replaces that placement (`false` turns it off) and an
// omitted key keeps the automatic placement, so `{ tools: false }` is
// `"auto"` without the tools breakpoint and `{ ttl }` is `"auto"` with that
// lifetime. Routes without inline markers send `ttl` as a request-level cache
// option where one exists.
export const CachePolicyObject = Schema.Struct({
  tools: Schema.optional(Schema.Boolean),
  system: Schema.optional(Schema.Boolean),
  messages: Schema.optional(
    Schema.Union([
      Schema.Literal(false),
      Schema.Literal("latest-user-message"),
      Schema.Literal("latest-assistant"),
      Schema.Struct({ tail: Schema.Natural }),
    ]),
  ),
  ttl: Schema.optional(CacheTTL),
})
export type CachePolicyObject = Schema.Schema.Type<typeof CachePolicyObject>

export const CachePolicy = Schema.Union([Schema.Literal("auto"), Schema.Literal("none"), CachePolicyObject])
export type CachePolicy = Schema.Schema.Type<typeof CachePolicy>

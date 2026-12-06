import { Context, Schema } from "effect"
import { ModelID, ProviderID } from "./ids.js"
import type { Api } from "../api.js"
import { internal, view } from "../api-internal.js"
import { sourceOf, type AuthSource } from "../auth-source.js"
import type { Secret } from "../secret.js"
import { isModel, type Model } from "../model.js"
import { isRecord } from "../utils/record.js"

export const JsonSchema = Schema.Record(Schema.String, Schema.Unknown)
export type JsonSchema = Schema.Schema.Type<typeof JsonSchema>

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

export const NativeMetadata = Schema.Record(Schema.String, Schema.Record(Schema.String, Schema.Unknown)).annotate({
  identifier: "AI.NativeMetadata",
})
export type NativeMetadata = Schema.Schema.Type<typeof NativeMetadata>

/**
 * What a request does with the `native` keys its protocol doesn't map, like Schema's `onExcessProperty`:
 * `passthrough` sends them as written, `ignore` drops them and `error` fails the request before it is sent.
 */
export type UnknownOptions = "passthrough" | "ignore" | "error"
export const UnknownOptions = Context.Reference<UnknownOptions>("@opencode/ai/UnknownOptions", {
  defaultValue: () => "passthrough",
})

type DeclaredKey<T> = keyof { [K in keyof T as string extends K ? never : number extends K ? never : K]: unknown } &
  string

type Words<S extends string> = S extends `${infer Head} ${infer Tail}` ? Head | Words<Tail> : S

/** The `native` keys an options type declares, space-separated; leaving one out is a type error. */
export const optionKeys =
  <T>() =>
  <const S extends string>(keys: S & ([DeclaredKey<T>] extends [Words<S>] ? unknown : never)) =>
    keys.split(" ")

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

/** Per-phase time limits in milliseconds. */
export interface TimeoutConfig {
  /** The whole request, from send until the response completes. Unbounded when unset. */
  readonly total?: HttpTimeout
  /** Until response headers arrive. */
  readonly headers?: HttpTimeout
  /** Between streamed response chunks once headers have arrived. */
  readonly chunk?: HttpTimeout
}

/** Milliseconds for the whole request, `false` to disable it, or per-phase limits. */
export type RequestTimeout = HttpTimeout | TimeoutConfig

/** HTTP settings shared by requests, models and routes. */
export interface HttpOptions {
  /** Merged over the provider's headers; these win. */
  readonly headers?: Record<string, string>
  /** Applied to every HTTP request. */
  readonly timeout?: RequestTimeout
  readonly query?: Record<string, string>
  /** Deep-merged over the provider-native JSON body. */
  readonly body?: Record<string, unknown>
  /** Compression for JSON request bodies. Only set it for endpoints known to decode it. */
  readonly encoding?: RequestEncoding
  /** Client certificate presented to HTTPS endpoints that request one (mutual TLS). */
  readonly tls?: ClientTls
}

/** HTTP settings for one request. */
export interface RequestHttpOptions extends HttpOptions {
  /** Sends this call through `fetch` instead of the client's HTTP executor. */
  readonly fetch?: typeof globalThis.fetch
}

/** Transport settings shared by requests, models and routes. */
export interface TransportOptions {
  readonly http?: HttpOptions
}

/** The fields every request shares, whatever its modality. */
export interface BaseRequest<Model, Options = NativeOptions> {
  readonly model: Model
  readonly native?: Options
  readonly http?: RequestHttpOptions
  /** This call's API key, sent the way the model's API sends one; it wins over the provider's credential. */
  readonly apiKey?: string | Secret
}

export const timeoutConfig = (timeout: RequestTimeout | undefined): TimeoutConfig =>
  typeof timeout === "object" ? timeout : { total: timeout }

const last = <A>(values: ReadonlyArray<A | undefined>) => values.findLast((value) => value !== undefined)

const someDefined = <A extends object>(value: A) =>
  Object.values(value).some((item) => item !== undefined) ? value : undefined

/** Merge transport settings; later items win, headers, query and body merge by key. */
export const mergeTransport = (...items: ReadonlyArray<TransportOptions | undefined>): TransportOptions => {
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
export const mergeGeneration = (...items: ReadonlyArray<GenerationOptionsFields | undefined>) =>
  Object.fromEntries(
    Object.keys(GenerationOptions.fields).map((key) => [
      key,
      last(items.map((item) => item?.[key as keyof GenerationOptionsFields])),
    ]),
  ) as GenerationOptionsFields

/** Request options a model applies under each request: the same keys as a request, and the request wins. */
export interface RequestOptions extends TransportOptions, GenerationOptionsFields {
  readonly native?: NativeOptions
}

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
export const LanguageModelSanitizerCompatibility = Schema.Literals(["gemini", "moonshot", "none"])
export type LanguageModelSanitizerCompatibility = Schema.Schema.Type<typeof LanguageModelSanitizerCompatibility>

export const LanguageModelMaxTokensFieldCompatibility = Schema.Literals(["max_completion_tokens", "max_tokens"])
export type LanguageModelMaxTokensFieldCompatibility = Schema.Schema.Type<
  typeof LanguageModelMaxTokensFieldCompatibility
>

export const LanguageModelCacheFormatCompatibility = Schema.Literals(["anthropic", "alibaba"])
export type LanguageModelCacheFormatCompatibility = Schema.Schema.Type<typeof LanguageModelCacheFormatCompatibility>

export class LanguageModelCompatibility extends Schema.Class<LanguageModelCompatibility>(
  "AI.LanguageModelCompatibility",
)({
  sanitizer: Schema.optional(LanguageModelSanitizerCompatibility),
  reasoningField: Schema.optional(Schema.String),
  /** Require every assistant message to include its reasoning field, even when empty. */
  requireReasoning: Schema.optional(Schema.Boolean),
  maxTokensField: Schema.optional(LanguageModelMaxTokensFieldCompatibility),
  requireFinishReason: Schema.optional(Schema.Boolean),
  requireAssistantAfterTool: Schema.optional(Schema.Boolean),
  /** Prompt-cache marker syntax the endpoint accepts. Overrides the route default; both send `cache_control`, and `alibaba` skips tool definitions. */
  cacheFormat: Schema.optional(LanguageModelCacheFormatCompatibility),
  zaiToolStream: Schema.optional(Schema.Boolean),
  requireSignature: Schema.optional(Schema.Boolean),
  /** Supports Anthropic's thinking-prefix mismatch controls. Overrides model-ID detection. */
  supportsThinkingBlockBinding: Schema.optional(Schema.Boolean),
}) {}

export namespace LanguageModelCompatibility {
  export type Input = LanguageModelCompatibility | ConstructorParameters<typeof LanguageModelCompatibility>[0]

  /** Normalize model/upstream compatibility metadata without projecting requests. */
  export const make = (input: Input) =>
    input instanceof LanguageModelCompatibility ? input : new LanguageModelCompatibility(input)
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
        [...new Set([...Object.keys(merged), ...Object.keys(layer)])].flatMap((key) => {
          const before = merged[key as keyof Capabilities]
          const after = layer[key as keyof Capabilities]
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

const make = <
  Options extends NativeOptions = NativeOptions,
  Compact extends Api.CompactionCapability | undefined = Api.CompactionCapability | undefined,
>(
  input: LanguageModel.Input<Compact>,
): LanguageModel<Options, Compact> => {
  const api = internal(input.api)
  return {
    kind: "language",
    id: ModelID.make(input.id),
    provider: ProviderID.make(input.provider),
    api: view(api, input.id),
    auth: input.auth ?? sourceOf(api.auth),
    // The API's options are a preset under the model's own.
    options: mergeRequestOptions(
      typeof api.options === "function" ? api.options(input.id) : api.options,
      input.options,
    ),
    capabilities: input.capabilities,
    compatibility: input.compatibility === undefined ? undefined : LanguageModelCompatibility.make(input.compatibility),
    limits: input.limits,
    cost: input.cost,
    modalities: input.modalities,
  }
}

const input = <Options extends NativeOptions, Compact extends Api.CompactionCapability | undefined>(
  model: LanguageModel<Options, Compact>,
): LanguageModel.ConstructorInput<Compact> => ({
  id: model.id,
  provider: model.provider,
  api: model.api,
  auth: model.auth,
  options: model.options,
  capabilities: model.capabilities,
  compatibility: model.compatibility,
  limits: model.limits,
  cost: model.cost,
  modalities: model.modalities,
})

function update<Options extends NativeOptions, Compact extends Api.CompactionCapability | undefined>(
  model: LanguageModel<Options>,
  patch: Partial<LanguageModel.Input<Compact>> & { readonly api: LanguageModel.Input<Compact>["api"] },
): LanguageModel<Options, Compact>
function update<Options extends NativeOptions, Compact extends Api.CompactionCapability | undefined>(
  model: LanguageModel<Options, Compact>,
  patch: Partial<Omit<LanguageModel.Input, "api">> & { readonly api?: undefined },
): LanguageModel<Options, Compact>
function update<Options extends NativeOptions>(
  model: LanguageModel<Options>,
  patch: Partial<LanguageModel.Input>,
): LanguageModel<Options>
function update<Options extends NativeOptions>(model: LanguageModel<Options>, patch: Partial<LanguageModel.Input>) {
  if (Object.keys(patch).length === 0) return model
  // A new API that brings its own auth replaces the model's credential, as building the model on it would.
  const api = patch.api ?? model.api
  const changed = internal(api).auth !== internal(model.api).auth
  return make<Options>({
    ...input(model),
    ...patch,
    api,
    auth: patch.auth ?? (changed ? sourceOf(internal(api).auth) : model.auth),
  })
}

/** Builds and changes language model records; a spread works as well. */
export const LanguageModel = { make, input, update }

export declare namespace LanguageModel {
  export type ConstructorInput<
    Compact extends Api.CompactionCapability | undefined = Api.CompactionCapability | undefined,
  > = {
    readonly id: ModelID
    readonly provider: ProviderID
    readonly api: Api.LanguageApi<string, NativeOptions, Compact>
    /** The provider's credential; the one the API's own auth implies when omitted. */
    readonly auth?: AuthSource
    readonly options?: RequestOptions
    readonly capabilities?: Capabilities
    readonly compatibility?: LanguageModelCompatibility
    readonly limits?: Limits
    readonly cost?: Cost
    readonly modalities?: Modalities
  }

  export type Input<Compact extends Api.CompactionCapability | undefined = Api.CompactionCapability | undefined> = Omit<
    ConstructorInput<Compact>,
    "id" | "provider" | "compatibility"
  > & {
    readonly id: string | ModelID
    readonly provider: string | ProviderID
    readonly compatibility?: LanguageModelCompatibility.Input
  }
}

export type LanguageModelInput = LanguageModel.Input

export type LanguageModelNativeOptions<SelectedModel> =
  SelectedModel extends LanguageModel<infer Options> ? Options : never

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

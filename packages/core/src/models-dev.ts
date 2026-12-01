import { Cause, Clock, Context, Duration, Effect, Layer, Option, Result, Schedule, Schema, Semaphore } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { MaxTokensField, MediaInput } from "@opencode/schema/model-compatibility"
import { ModelsDev } from "@opencode/schema/models-dev"
import { Money } from "@opencode/schema/money"
import { FreeformFormat } from "@opencode/schema/tool"
import { App } from "./app.js"
import { Hash } from "@opencode/util/hash"
import { FSUtil } from "@opencode/util/fs-util"
import { Bus } from "./bus.js"
import { FlagResolve } from "./flag/resolve.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { Model } from "./model.js"
import { AISDKNative } from "./aisdk-native.js"
import { Provider } from "./provider.js"
import { Variant } from "./variant.js"
import { KV } from "./kv.js"
import { bundled } from "./models-dev/bundled.js"
import { isV1, toV2 } from "./models-dev/v1.js"

// Only the fields opencode reads are decoded. Unknown keys are ignored, and a model that
// doesn't match is skipped rather than failing the whole catalog.
const Price = Money.USDPerMillionTokens
const CacheWrite = Schema.Union([Price, Schema.Record(Schema.String, Price)])
const CachePrices = Schema.Struct({
  read: Schema.optional(Price),
  write: Schema.optional(CacheWrite),
  explicit: Schema.optional(Schema.Struct({ write: Schema.optional(CacheWrite) })),
})
const When = Schema.Record(Schema.String, Schema.Unknown)
// A number scales every price below it; an object scales only the prices it names.
type Factor = number | { readonly [key: string]: Factor }
const Factor: Schema.Codec<Factor> = Schema.Union([
  Schema.Finite,
  Schema.Record(
    Schema.String,
    Schema.suspend((): Schema.Codec<Factor> => Factor),
  ),
])
const SourceCost = Schema.Struct({
  text: Schema.optional(
    Schema.Struct({
      input: Schema.optional(
        Schema.Struct({
          unit: Schema.optional(Schema.String),
          price: Price,
          cache: Schema.optional(CachePrices),
          overrides: Schema.optional(
            Schema.Array(
              Schema.Struct({ when: When, price: Schema.optional(Price), cache: Schema.optional(CachePrices) }),
            ),
          ),
        }),
      ),
      output: Schema.optional(
        Schema.Struct({
          unit: Schema.optional(Schema.String),
          price: Price,
          overrides: Schema.optional(Schema.Array(Schema.Struct({ when: When, price: Schema.optional(Price) }))),
        }),
      ),
    }),
  ),
  multipliers: Schema.optional(Schema.Array(Schema.Struct({ when: When, factor: Factor }))),
})
type SourceCost = typeof SourceCost.Type

// API entries and modes are lists models.dev keeps adding to, so each is decoded on its own and an
// entry this version doesn't understand is skipped instead of failing the model.
const SourceApi = Schema.Struct({
  base_url: Schema.optional(Schema.String),
  capabilities: Schema.optional(
    Schema.Struct({
      // Format names this version doesn't know are skipped when the route is built.
      tools: Schema.optional(Schema.Struct({ freeform: Schema.optional(Schema.Array(Schema.String)) })),
      // Mid-conversation changes the API takes without breaking the prompt cache.
      effort_updates: Schema.optional(Schema.Boolean),
      system_updates: Schema.optional(Schema.Boolean),
    }),
  ),
  sdk: Schema.optional(
    Schema.Struct({ aisdk: Schema.optional(Schema.String), opencodeai: Schema.optional(Schema.String) }),
  ),
  compatibility: Schema.optional(
    Schema.Struct({
      reasoning_field: Schema.optional(Schema.String),
      max_tokens_field: Schema.optional(Schema.String),
      media_input: Schema.optional(Schema.String),
    }),
  ),
})

const SourceMode = Schema.Struct({
  service_tier: Schema.optional(Schema.String),
  cost: Schema.optional(SourceCost),
  body: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  headers: Schema.optional(Schema.Record(Schema.String, Schema.String)),
})
type SourceMode = typeof SourceMode.Type

const SourceModel = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  name: Schema.String,
  family: Schema.optional(Schema.String),
  release_date: Schema.String,
  status: Schema.optional(Schema.String),
  modalities: Schema.Struct({ input: Schema.Array(Schema.String), output: Schema.Array(Schema.String) }),
  capabilities: Schema.Struct({
    tools: Schema.Struct({ supported: Schema.Boolean }),
    reasoning: ConfigProvider.Reasoning,
    temperature: Schema.optional(Schema.Boolean),
    // The faster and slower ways the provider serves the model, such as "priority" or "flex".
    service_tier: Schema.optional(Schema.Array(Schema.String)),
  }),
  limit: Schema.optional(
    Schema.Struct({
      context: Schema.optional(Schema.Finite),
      input: Schema.optional(Schema.Finite),
      output: Schema.optional(Schema.Finite),
    }),
  ),
  cost: Schema.optional(SourceCost),
  // Ordered: the first API is the model's default.
  api: Schema.Record(Schema.String, Schema.Unknown),
  recommended_api: Schema.optional(Schema.Unknown),
  experimental: Schema.optional(
    Schema.Struct({ modes: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)) }),
  ),
})
type SourceModel = typeof SourceModel.Type

const SourceProvider = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  env: Schema.Array(Schema.String),
  models: Schema.Record(Schema.String, Schema.Unknown),
})

// The model types opencode keeps. Only chat models are offered for sessions; the others are listed by type, realtime
// ones that answer in speech also as voice models.
const TYPES: readonly string[] = ["chat", "decision", "image", "video", "realtime", "embedding", "transcription"]

const ContextCondition = Schema.Struct({ gt: Schema.optional(Schema.Finite), gte: Schema.optional(Schema.Finite) })
const decodeModel = Schema.decodeUnknownResult(SourceModel)
const decodeApi = Schema.decodeUnknownOption(SourceApi)
const decodeMode = Schema.decodeUnknownOption(SourceMode)
const decodeProvider = Schema.decodeUnknownOption(SourceProvider)
const decodeContext = Schema.decodeUnknownOption(ContextCondition)
const decodeMaxTokensField = Schema.decodeUnknownOption(MaxTokensField)
const decodeMediaInput = Schema.decodeUnknownOption(MediaInput)
const knownFreeformFormat = Schema.is(FreeformFormat)
const decodeStatus = Schema.decodeUnknownOption(Schema.Literals(["alpha", "beta", "deprecated"]))

/** A realtime model that answers in speech and calls tools, by the API it speaks (`live`, `realtime`…). */
export type VoiceModel = {
  readonly id: string
  readonly name: string
  readonly api: string
  readonly releaseDate: string
}

export type Header = {
  readonly info: Provider.Info
  readonly voices?: readonly VoiceModel[]
  readonly environment: readonly string[]
  /** On `openai` only: the model IDs (modes included) each ChatGPT subscription sign-in can use; see `OPENAI_SUBSCRIPTIONS`. */
  readonly subscriptions?: Readonly<Record<string, readonly string[]>>
}

export type Snapshot = Header & {
  readonly models: readonly Model.Info[]
}

// Temporary stopgap until the official v2 models.dev API, which returns these by default: the ChatGPT subscription
// sign-ins (Codex, Sign in with ChatGPT) serve a subset of OpenAI's models. models.dev lists each as a provider it hides
// unless asked for. They never become providers here: their model IDs are attached to `openai`, for that sign-in's
// plugin to read (see plugin/provider/openai-subscription-models.ts).
const OPENAI_SUBSCRIPTIONS = ["openai-codex", "openai-chatgpt"]
const Subscription = Schema.Struct({
  models: Schema.Record(
    Schema.String,
    Schema.Struct({
      id: Schema.String,
      experimental: Schema.optional(
        Schema.Struct({ modes: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)) }),
      ),
    }),
  ),
})
const decodeSubscription = Schema.decodeUnknownOption(Subscription)

type Route = {
  readonly protocol: string
  /** Unset for a realtime model: a voice session starts through its API, not a package. */
  readonly package?: string
  readonly freeform?: Model.Capabilities["freeform"]
  readonly baseURL?: string
  readonly compatibility?: Model.Compatibility
}

// These packages build their URL from provider settings (region, resource, account, project…), which
// only happens when no baseURL is set. The catalog's URL for them is a template or SDK default.
const BUILDS_OWN_URL = new Set([
  "@opencode/ai/providers/amazon-bedrock",
  "@opencode/ai/providers/azure/chat",
  "@opencode/ai/providers/azure/images",
  "@opencode/ai/providers/azure/messages",
  "@opencode/ai/providers/azure/responses",
  "@opencode/ai/providers/cloudflare-ai-gateway",
  "@opencode/ai/providers/cloudflare-ai-gateway/decisions",
  "@opencode/ai/providers/cloudflare-workers-ai",
  "@opencode/ai/providers/cloudflare-workers-ai/decisions",
  "@opencode/ai/providers/cloudflare-workers-ai/images",
  "@opencode/ai/providers/google-vertex/gemini",
  "@opencode/ai/providers/google-vertex/images",
  "@opencode/ai/providers/google-vertex/messages",
  "aisdk:@jerome-benoit/sap-ai-provider-v2",
  "aisdk:watsonx-ai-provider",
])

function extractSubscription(value: unknown): readonly string[] | undefined {
  const list = Option.getOrUndefined(decodeSubscription(value))
  if (!list) return undefined
  return Object.values(list.models).flatMap((model) => [
    model.id,
    ...Object.keys(model.experimental?.modes ?? {}).map((mode) => `${model.id}-${mode}`),
  ])
}

function normalizeProvider(
  value: unknown,
  speeds: boolean,
  today: string,
  subscriptions: Readonly<Record<string, readonly string[]>>,
  failed: { readonly model: string; readonly issue: unknown }[],
  unknown: Set<string>,
  dateCosts?: DateCost[],
): Snapshot | undefined {
  const item = Option.getOrUndefined(decodeProvider(value))
  if (!item || OPENAI_SUBSCRIPTIONS.includes(item.id)) return undefined
  const providerID = Provider.ID.make(item.id)
  // Vertex needs separate handling for location and Express Mode.
  const prefer = providerID !== Provider.ID.googleVertex
  const voices: VoiceModel[] = []
  const sources = Object.entries(item.models).flatMap(([key, value]) => {
    const decoded = decodeModel(value)
    if (Result.isFailure(decoded)) failed.push({ model: `${item.id}/${key}`, issue: decoded.failure })
    const model = Result.isSuccess(decoded) ? decoded.success : undefined
    // Translation and streaming models are realtime too, but don't answer in speech or call tools.
    const api = model?.type === "realtime" ? Object.keys(model.api)[0] : undefined
    const speaks = model?.modalities.output.some((output) => output.startsWith("audio"))
    if (model && api && speaks && model.capabilities.tools.supported && model.status !== "deprecated")
      voices.push({ id: model.id, name: model.name, api, releaseDate: model.release_date })
    // The fetch already asks for these types, but custom files and v1 catalogs may hold any type.
    const target = model && TYPES.includes(model.type) && route(providerID, model, unknown, prefer)
    return model && target ? [{ model, route: target }] : []
  })
  if (sources.length === 0) return undefined
  // v2 lists APIs per model, so the provider defaults are what most of its models use. A model that
  // builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
  const packaged = sources.filter((source) => source.route.package !== undefined)
  const packageName = mostCommon(packaged.map((source) => source.route.package))
  if (!packageName) return undefined
  const urls = packaged.map((source) => source.route.baseURL)
  const baseURL = urls.every((url) => url !== undefined) ? mostCommon(urls) : undefined
  const info = {
    id: providerID,
    name: item.name,
    activation: "auto",
    package: packageName,
    ...(baseURL ? { settings: { baseURL } } : {}),
  } satisfies Provider.Info
  const ids = new Set(sources.map((source) => source.model.id))
  const models = sources.flatMap((source) => {
    const baseCost = cost(source.model.cost)
    const id = Model.ID.make(source.model.id)
    const base = modelInfo(providerID, { packageName, baseURL }, id, source, { cost: baseCost })
    if (source.route.package === undefined) return [base]
    const variants = Variant.resolve(
      { ...base, package: source.route.package },
      Variant.supports(source.model.capabilities.reasoning),
    )
    const modes = entries(source.model.experimental?.modes, decodeMode)
    // Each service tier is a model of its own ("gpt-5.5-fast"), marked as a speed of this one. Only the request
    // code of an @opencode/ai package knows where a tier goes in the request.
    const tiers =
      speeds && !Provider.isAISDK(source.route.package)
        ? [...(source.model.capabilities.service_tier ?? [])].sort((a, b) => tierRank(a) - tierRank(b))
        : []
    const speed = (name: string, tier: string) => ({
      name: `${source.model.name} ${name.charAt(0).toUpperCase()}${name.slice(1)}`,
      variants,
      ...(speeds ? { speed: { base: id, id: name, faster: !SLOWER.has(tier) } } : {}),
    })
    return [
      { ...base, variants },
      ...tiers.flatMap((tier) => {
        // "priority" is the tier people know as fast.
        const name = tier === "priority" && !tiers.includes("fast") ? "fast" : tier
        const speedID = Model.ID.make(`${source.model.id}-${name}`)
        if (ids.has(speedID)) return []
        // Until every tier has a multiplier, a mode for the tier may still carry its price.
        const mode = modes.find(([key, options]) => (options.service_tier ?? key) === tier)?.[1]
        return [
          modelInfo(providerID, { packageName, baseURL }, speedID, source, {
            ...speed(name, tier),
            cost: modeCost(providerID, speedID, source.model, baseCost, tier, { cost: mode?.cost }, today, dateCosts),
            request: tierRequest(source.route.protocol, tier),
          }),
        ]
      }),
      // A mode says how to ask for it itself. models.dev keeps the modes of a service tier for versions that
      // don't read the tiers, so here they only add what the tiers don't cover, such as OpenAI's "pro".
      ...modes
        .filter(([mode, options]) => !tiers.includes(options.service_tier ?? mode))
        .map(([mode, options]) => {
          const modeID = Model.ID.make(`${source.model.id}-${mode}`)
          return modelInfo(providerID, { packageName, baseURL }, modeID, source, {
            ...(TIERS.includes(mode)
              ? speed(mode, mode)
              : { name: `${source.model.name} ${mode.charAt(0).toUpperCase()}${mode.slice(1)}`, variants }),
            cost: modeCost(providerID, modeID, source.model, baseCost, mode, options, today, dateCosts),
            request: options,
          })
        }),
    ]
  })
  return {
    info,
    models,
    ...(voices.length > 0 ? { voices } : {}),
    environment: [...item.env],
    ...(providerID === Provider.ID.openai && Object.keys(subscriptions).length > 0 ? { subscriptions } : {}),
  }
}

const logNormalizeDiagnostics = Effect.fnUntraced(function* (
  failed: readonly { readonly model: string; readonly issue: unknown }[],
  unknown: ReadonlySet<string>,
) {
  if (failed.length > 0)
    yield* Effect.logWarning("Skipped models.dev models that failed to parse", {
      count: failed.length,
      models: failed.slice(0, 10).map((item) => item.model),
      issue: String(failed[0]?.issue),
    })
  if (unknown.size > 0)
    yield* Effect.logDebug("Skipped models.dev APIs with entrypoints this build doesn't have", {
      entrypoints: [...unknown],
    })
})

const normalize = Effect.fnUntraced(function* (
  catalog: Record<string, unknown>,
  speeds: boolean,
  dateCosts?: DateCost[],
) {
  const failed: { readonly model: string; readonly issue: unknown }[] = []
  const unknown = new Set<string>()
  const today = utcDay()
  const source = isV1(catalog) ? toV2(catalog) : catalog
  const subscriptions = Object.fromEntries(
    OPENAI_SUBSCRIPTIONS.flatMap((id) => {
      const ids = extractSubscription(source[id])
      return ids ? [[id, ids]] : []
    }),
  )
  const snapshots = Object.values(source).flatMap((value) => {
    const snapshot = normalizeProvider(value, speeds, today, subscriptions, failed, unknown, dateCosts)
    return snapshot ? [snapshot] : []
  })
  yield* logNormalizeDiagnostics(failed, unknown)
  return snapshots as readonly Snapshot[]
})

const normalizeSingleProvider = Effect.fnUntraced(function* (
  value: unknown,
  speeds: boolean,
  today: string,
  subscriptions: Readonly<Record<string, readonly string[]>>,
) {
  const failed: { readonly model: string; readonly issue: unknown }[] = []
  const unknown = new Set<string>()
  const snapshot = normalizeProvider(value, speeds, today, subscriptions, failed, unknown)
  yield* logNormalizeDiagnostics(failed, unknown)
  return snapshot
})

// The service tiers models.dev names, slowest first. Any other tier counts as faster than the standard one.
const TIERS = ["standby", "flex", "priority", "fast", "ultrafast"]
const SLOWER = new Set(["standby", "flex"])
const tierRank = (tier: string) => (TIERS.includes(tier) ? TIERS.indexOf(tier) : TIERS.length)

// How a model is asked for a service tier. The request code of each API puts the `serviceTier` setting where
// that API reads it.
function tierRequest(protocol: string, tier: string) {
  // The Messages API calls its fast tier a speed.
  if (protocol === "messages" && tier === "fast") return { settings: { speed: "fast" } }
  // Converse only names Bedrock's own tiers. A model reads its own tier as one of its request fields.
  if (protocol === "converse" && tier !== "priority" && tier !== "flex")
    return { body: { additionalModelRequestFields: { service_tier: tier } } }
  return { settings: { serviceTier: tier } }
}

function entries<A>(record: Record<string, unknown> | undefined, decode: (input: unknown) => Option.Option<A>) {
  return Object.entries(record ?? {}).flatMap(([key, value]) =>
    Option.match(decode(value), { onNone: () => [], onSome: (entry) => [[key, entry] as const] }),
  )
}

function route(
  providerID: Provider.ID,
  model: SourceModel,
  unknown: Set<string>,
  recommended: boolean,
): Route | undefined {
  // A chat model uses its first API with a package. Other types (image, decision…) only run through the
  // opencode entrypoint for their type (`providers/<P>/images`) that this build can load, and are skipped
  // without one: a chat entrypoint loads a chat model, which can't generate images or decisions.
  const apis = entries(model.api, decodeApi).map(
    ([protocol, entry]) => [protocol, entry, loadable(entry.sdk?.opencodeai, unknown)] as const,
  )
  // A voice session starts through the model's first API, by the API's name, with no package.
  if (model.type === "realtime") {
    const [protocol, api] = apis[0] ?? []
    if (!protocol || !api) return undefined
    return { protocol, ...(api.base_url ? { baseURL: api.base_url } : {}) }
  }
  // A transcription model names the transcription protocol of its `transcriptions` API
  // (`protocols/openai-transcription`), which isn't a provider package: it's kept for the model's caller to load.
  if (model.type === "transcription") {
    const api = apis.find(([protocol, entry]) => protocol === "transcriptions" && entry.sdk?.opencodeai)?.[1]
    if (!api?.sdk?.opencodeai) return undefined
    return {
      protocol: "transcriptions",
      package: api.sdk.opencodeai,
      ...(api.base_url ? { baseURL: api.base_url } : {}),
    }
  }
  const eligible = ([, entry, opencodeai]: (typeof apis)[number]) =>
    model.type === "chat" ? opencodeai || entry.sdk?.aisdk : opencodeai?.endsWith(`/${model.type}s`)
  const preferred = recommended ? apis.find((api) => api[0] === model.recommended_api && eligible(api)) : undefined
  const [protocol, api, opencodeai] = preferred ?? apis.find(eligible) ?? []
  if (!protocol || !api) return undefined
  const aisdk = api.sdk?.aisdk
  const packageName =
    opencodeai ??
    (aisdk &&
      (AISDKNative.native(aisdk, {
        providerID,
        modelID: model.id,
        shape: protocol === "responses" ? "responses" : protocol === "chat-completions" ? "completions" : undefined,
      }) ??
        Provider.aisdk(aisdk)))
  if (!packageName) return undefined
  const maxTokensField = Option.getOrUndefined(decodeMaxTokensField(api.compatibility?.max_tokens_field))
  const mediaInput = Option.getOrUndefined(decodeMediaInput(api.compatibility?.media_input))
  const compatibility = {
    ...(api.compatibility?.reasoning_field ? { reasoningField: api.compatibility.reasoning_field } : {}),
    ...(maxTokensField ? { maxTokensField } : {}),
    ...(mediaInput ? { mediaInput } : {}),
    // Only a tested yes on this API turns one on. Unset or false keeps the protocol's own model-ID detection, and a
    // model-wide flag isn't read: it can describe another API, such as Chat Completions developer messages.
    ...(api.capabilities?.effort_updates === true ? { supportsEffortUpdates: true } : {}),
    ...(api.capabilities?.system_updates === true ? { supportsSystemUpdates: true } : {}),
  }
  return {
    protocol,
    package: packageName,
    freeform: api.capabilities?.tools?.freeform?.filter(knownFreeformFormat),
    // An empty base_url is how models.dev says it has no URL for the API.
    ...(BUILDS_OWN_URL.has(packageName) || !api.base_url ? {} : { baseURL: api.base_url }),
    ...(Object.keys(compatibility).length > 0 ? { compatibility } : {}),
  }
}

// Newer catalogs may name @opencode/ai entrypoints that older builds don't ship, so those count as no package.
function loadable(opencodeai: string | undefined, unknown: Set<string>) {
  const name = Provider.packageName(opencodeai)
  if (!name?.startsWith("@opencode/ai/") || Provider.builtinPackages.has(name)) return opencodeai
  unknown.add(name)
  return undefined
}

function mostCommon<T>(values: readonly T[]) {
  const counts = new Map<T, number>()
  for (const value of values) counts.set(value, (counts.get(value) ?? 0) + 1)
  return [...counts].reduce<[T, number] | undefined>(
    (best, entry) => (!best || entry[1] > best[1] ? entry : best),
    undefined,
  )?.[0]
}

function released(date: string) {
  const time = Date.parse(date)
  return Number.isFinite(time) ? time : 0
}

const COMPATIBLE = new Set(["@opencode/ai/providers/openai-compatible", "@opencode/ai/providers/anthropic-compatible"])

const zero = Money.USDPerMillionTokens.zero

// Only per-token text prices are kept: per-image, per-second and similar prices have
// no place in opencode's cost yet. Context overrides become tiers; other conditions
// (service tier, time of day…) are left out.
function cost(input: SourceCost | undefined): Model.Info["cost"] {
  const text = perTokenText(input)
  if (!text) return [{ input: zero, output: zero, cache: { read: zero, write: zero } }]
  const textInput = text.input
  const textOutput = text.output
  const base = {
    input: textInput.price,
    output: textOutput.price,
    cache: { read: textInput.cache?.read ?? zero, write: cacheWrite(textInput.cache) ?? zero },
  }
  // An override merges field by field, so a tier keeps every base price it doesn't set.
  const tiers = new Map<number, Model.Info["cost"][number]>()
  const tier = (when: Record<string, unknown>) => {
    const context = Object.keys(when).length === 1 ? Option.getOrUndefined(decodeContext(when.context)) : undefined
    const size = context?.gt ?? context?.gte
    if (size === undefined) return undefined
    const entry = tiers.get(size) ?? { ...base, tier: { type: "context" as const, size } }
    tiers.set(size, entry)
    return entry
  }
  for (const override of textInput.overrides ?? []) {
    const entry = tier(override.when)
    if (!entry) continue
    tiers.set(entry.tier!.size, {
      ...entry,
      input: override.price ?? entry.input,
      cache: {
        read: override.cache?.read ?? entry.cache.read,
        write: cacheWrite(override.cache) ?? entry.cache.write,
      },
    })
  }
  for (const override of textOutput.overrides ?? []) {
    const entry = tier(override.when)
    if (entry) tiers.set(entry.tier!.size, { ...entry, output: override.price ?? entry.output })
  }
  return [base, ...tiers.values()]
}

// Both text prices, when both are set and per token; otherwise opencode can't price the model.
function perTokenText(source: SourceCost | undefined) {
  const text = source?.text
  const perToken = (unit: string | undefined) => unit === undefined || unit === "token"
  if (!text?.input || !text.output || !perToken(text.input.unit) || !perToken(text.output.unit)) return undefined
  return { input: text.input, output: text.output }
}

// opencode has one cache write price: the first TTL listed, else the explicit cache's.
function cacheWrite(cache: typeof CachePrices.Type | undefined) {
  const first = (write: typeof CacheWrite.Type | undefined) =>
    typeof write === "object" ? Object.values(write)[0] : write
  return first(cache?.write) ?? first(cache?.explicit?.write)
}

const utcDay = () => new Date().toISOString().slice(0, 10)

function matchesDate(date: DateRange, today: string) {
  return (
    (date.lt === undefined || today < date.lt) &&
    (date.lte === undefined || today <= date.lte) &&
    (date.gt === undefined || today > date.gt) &&
    (date.gte === undefined || today >= date.gte)
  )
}

function scaleModeCost(base: Model.Info["cost"], factor: Factor): Model.Info["cost"] {
  const [baseDefault, ...baseTiers] = base
  if (!baseDefault) return base
  const scale = (price: Money.USDPerMillionTokens, path: readonly string[]) =>
    Money.USDPerMillionTokens.make(Math.round(price * factorAt(factor, path) * 1e10) / 1e10)
  return [
    {
      input: scale(baseDefault.input, ["text", "input", "price"]),
      output: scale(baseDefault.output, ["text", "output", "price"]),
      cache: {
        read: scale(baseDefault.cache.read, ["text", "input", "cache", "read"]),
        write: scale(baseDefault.cache.write, ["text", "input", "cache", "write"]),
      },
    },
    ...baseTiers,
  ]
}

// A mode (a speed, or a mode listed as its own model) without its own cost takes the base prices scaled by its
// service tier's multiplier (the mode name by default), or else the tier's own prices, context tiers included. The base
// context tiers are otherwise kept as they are.
function modeCost(
  providerID: Provider.ID,
  modelID: Model.ID,
  model: SourceModel,
  base: Model.Info["cost"],
  name: string,
  mode: SourceMode,
  today: string,
  dateCosts?: DateCost[],
): Model.Info["cost"] {
  const [baseDefault, ...baseTiers] = base
  if (mode.cost) return [cost(mode.cost)[0], ...baseTiers]
  if (!baseDefault) return base
  const tier = mode.service_tier ?? name
  // A tier's multiplier may only hold for some dates (an introductory price); the one for today is used.
  const cases: { readonly date?: DateRange; readonly cost: Model.Info["cost"] }[] = []
  let dated = false
  for (const multiplier of model.cost?.multipliers ?? []) {
    if (!Object.keys(multiplier.when).every((key) => key === "service_tier" || key === "date")) continue
    if (Option.getOrUndefined(decodeServiceTier(multiplier.when.service_tier))?.equals !== tier) continue
    if (multiplier.when.date === undefined) {
      cases.push({ cost: scaleModeCost(base, multiplier.factor) })
      break
    }
    const date = Option.getOrUndefined(decodeDate(multiplier.when.date))
    if (!date) continue
    dated = true
    cases.push({ date, cost: scaleModeCost(base, multiplier.factor) })
  }
  const last = cases.at(-1)
  const fallback =
    last && last.date === undefined
      ? last.cost
      : [baseDefault, ...baseTiers].map((prices) => tierPrices(model.cost, prices, tier))
  if (!last || last.date !== undefined) cases.push({ cost: fallback })
  if (dated && dateCosts) {
    dateCosts.push({ providerID, modelID, cases })
    // Deterministic placeholder in compiled snapshots; runtime applies dateCosts for the current UTC day.
    return fallback
  }
  return cases.find((item) => !item.date || matchesDate(item.date, today))?.cost ?? fallback
}

// Hosts such as DigitalOcean list a tier's prices instead of a multiplier, as overrides of the base prices. A context
// tier takes the overrides for both the service tier and its context size.
function tierPrices(source: SourceCost | undefined, base: Model.Info["cost"][number], tier: string) {
  const matches = (when: Record<string, unknown>) => {
    const context = Option.getOrUndefined(decodeContext(when.context))
    return (
      Object.keys(when).length === (base.tier ? 2 : 1) &&
      Option.getOrUndefined(decodeServiceTier(when.service_tier))?.equals === tier &&
      (!base.tier || (context?.gt ?? context?.gte) === base.tier.size)
    )
  }
  // The base is free when its prices aren't per token, and so is every tier.
  const text = perTokenText(source)
  if (!text) return base
  const input = text.input.overrides?.find((override) => matches(override.when))
  const output = text.output.overrides?.find((override) => matches(override.when))
  return {
    ...base,
    input: input?.price ?? base.input,
    output: output?.price ?? base.output,
    cache: { read: input?.cache?.read ?? base.cache.read, write: cacheWrite(input?.cache) ?? base.cache.write },
  }
}

const decodeServiceTier = Schema.decodeUnknownOption(Schema.Struct({ equals: Schema.optional(Schema.String) }))
// ISO dates (YYYY-MM-DD), which compare as strings.
const DateCondition = Schema.Struct({
  lt: Schema.optional(Schema.String),
  lte: Schema.optional(Schema.String),
  gt: Schema.optional(Schema.String),
  gte: Schema.optional(Schema.String),
})
type DateRange = typeof DateCondition.Type
const decodeDate = Schema.decodeUnknownOption(DateCondition)

export type DateCost = {
  readonly providerID: string
  readonly modelID: string
  readonly cases: readonly { readonly date?: DateRange; readonly cost: Model.Info["cost"] }[]
}

export type CompiledSnapshot = {
  /** Base64-encoded gzipped JSON of normalized `Header[]` (provider metadata, env, voices, subscriptions — no models). */
  readonly index: string
  /** Per-provider base64-encoded gzipped JSON of `Model.Info[]` with `speeds = false`. */
  readonly base: Readonly<Record<string, string>>
  /** Per-provider base64-encoded gzipped JSON of `Model.Info[]` for providers that differ when `speeds = true`. */
  readonly speeds: Readonly<Record<string, string>>
  readonly dateCosts: {
    readonly base: readonly DateCost[]
    readonly speeds: readonly DateCost[]
  }
}

// Prices an object factor doesn't name keep factor 1.
function factorAt(factor: Factor, path: readonly string[]): number {
  const node = path.reduce<Factor | undefined>(
    (node, key) => (node === undefined || typeof node === "number" ? node : node[key]),
    factor,
  )
  if (node === undefined) return 1
  if (typeof node === "number") return node
  // A cache write factor is keyed by TTL; opencode keeps the first one.
  const first = Object.values(node)[0]
  return typeof first === "number" ? first : 1
}

// v2 lists exact MIME types; opencode's capabilities use the broad kind.
function modality(value: string) {
  if (value === "application/pdf") return "pdf"
  const kind = value.split("/")[0]
  return kind === "text" || kind === "image" || kind === "audio" || kind === "video" ? kind : value
}

function modalities(values: readonly string[]) {
  return [...new Set(values.map(modality))]
}

function modelInfo(
  providerID: Provider.ID,
  provider: { readonly packageName: string; readonly baseURL?: string },
  id: Model.ID,
  source: { readonly model: SourceModel; readonly route: Route },
  input: {
    readonly name?: string
    readonly cost?: Model.Info["cost"]
    readonly request?: {
      readonly settings?: Provider.Settings
      readonly body?: Provider.Settings
      readonly headers?: Readonly<Record<string, string>>
    }
    readonly variants?: NonNullable<Model.Info["variants"]>
    readonly speed?: NonNullable<Model.Info["experimental"]>["speed"]
  } = {},
): Model.Info {
  const model = source.model
  // Per model, so it never merges into a model that overrides to a different package. Compatible
  // packages are told the real host, so requests and saved provider state carry its ID.
  const settings = {
    ...(source.route.baseURL !== undefined && source.route.baseURL !== provider.baseURL
      ? { baseURL: source.route.baseURL }
      : {}),
    ...(source.route.package && COMPATIBLE.has(source.route.package) ? { provider: providerID } : {}),
    ...input.request?.settings,
  }
  return {
    id,
    modelID: Model.ID.make(model.id),
    providerID,
    type: model.type,
    name: input.name ?? model.name,
    compatibility: source.route.compatibility,
    family: model.family ? Model.Family.make(model.family) : undefined,
    package: source.route.package !== provider.packageName ? source.route.package : undefined,
    settings: Object.keys(settings).length === 0 ? undefined : settings,
    capabilities: {
      tools: model.capabilities.tools.supported,
      ...(source.route.freeform && { freeform: source.route.freeform }),
      input: modalities(model.modalities.input),
      output: modalities(model.modalities.output),
      temperature: model.capabilities.temperature,
    },
    variants: [...(input.variants ?? [])],
    ...(input.speed ? { experimental: { speed: input.speed } } : {}),
    time: { released: released(model.release_date) },
    cost: (input.cost ?? cost(model.cost)).map((item) => ({
      ...item,
      tier: item.tier && { ...item.tier },
      cache: { ...item.cache },
    })),
    status: Option.getOrElse(decodeStatus(model.status), () => "active" as const),
    enabled: true,
    limit: { context: model.limit?.context ?? 0, input: model.limit?.input, output: model.limit?.output ?? 0 },
    headers: input.request?.headers ? { ...input.request.headers } : undefined,
    body: input.request?.body ? { ...input.request.body } : undefined,
  }
}

export { Event } from "@opencode/schema/models-dev"

export interface Interface {
  /** `speeds` also lists each of a model's service tiers as a model of its own, marked as a speed of it. */
  readonly get: (speeds?: boolean) => Effect.Effect<readonly Snapshot[]>
  /** Provider headers without materializing every provider's models. `speeds` selects the shared catalog view on monolith fallback. */
  readonly headers?: (speeds?: boolean) => Effect.Effect<readonly Header[]>
  /** Materialize models for the requested providers without decoding the full catalog. */
  readonly models?: (
    providerIDs: ReadonlySet<Provider.ID>,
    speeds?: boolean,
  ) => Effect.Effect<ReadonlyMap<Provider.ID, readonly Model.Info[]>>
  readonly refresh: (force?: boolean) => Effect.Effect<void>
  /** Fetch a single provider shard on demand (e.g. after a model miss). Returns true when that provider changed. */
  readonly refreshProvider?: (providerID: Provider.ID, force?: boolean) => Effect.Effect<boolean>
  /** Monotonic revision bumped whenever cached catalog data changes. */
  readonly revision?: () => number
}

export const Options = Schema.Struct({
  url: Schema.optional(Schema.String),
  file: Schema.optional(Schema.String),
  fetch: Schema.optional(Schema.Boolean),
  snapshot: Schema.optional(Schema.Boolean),
  /** Controls the 5-minute background refresh loop separately from on-demand/miss fetching (defaults to `fetch`). */
  poll: Schema.optional(Schema.Boolean),
})
export type Options = typeof Options.Type

export class Service extends Context.Service<Service, Interface>()("@opencode/ModelsDev") {}

const Catalog = Schema.Record(Schema.String, Schema.Unknown)
const CatalogJson = Schema.fromJsonString(Catalog)
const decodeCatalog = (text: string) => Schema.decodeUnknownEffect(CatalogJson)(text)
const UnknownJson = Schema.fromJsonString(Schema.Unknown)
const decodeUnknownJson = (text: string) => Schema.decodeUnknownEffect(UnknownJson)(text)
const CacheMeta = Schema.Struct({
  updatedAt: Schema.Number,
  digest: Schema.optional(Schema.String),
  etag: Schema.optional(Schema.String),
})
const Cache = Schema.Struct({ ...CacheMeta.fields, body: CatalogJson })
const SourceIndexEntry = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  doc: Schema.optional(Schema.String),
  env: Schema.Array(Schema.String),
  hash: Schema.String,
  bytes: Schema.Number,
  model_count: Schema.Number,
  types: Schema.Array(Schema.String),
})
const SourceIndex = Schema.Struct({
  version: Schema.Number,
  providers: Schema.Record(Schema.String, SourceIndexEntry),
})
type SourceIndex = typeof SourceIndex.Type
const SourceIndexJson = Schema.fromJsonString(SourceIndex)
const decodeSourceIndex = (text: string) => Schema.decodeUnknownEffect(SourceIndexJson)(text)
const IndexCache = Schema.Struct({ ...CacheMeta.fields, body: SourceIndexJson })
const ShardCache = Schema.Struct({
  hash: Schema.String,
  etag: Schema.optional(Schema.String),
  updatedAt: Schema.Number,
  body: Schema.String,
})
type ShardCache = typeof ShardCache.Type
const HeaderOverride = Schema.Struct({
  hash: Schema.String,
  info: Schema.optional(
    Schema.Struct({
      id: Schema.String,
      name: Schema.String,
      package: Schema.String,
      baseURL: Schema.optional(Schema.String),
    }),
  ),
  voices: Schema.optional(
    Schema.Array(
      Schema.Struct({
        id: Schema.String,
        name: Schema.String,
        api: Schema.String,
        releaseDate: Schema.String,
      }),
    ),
  ),
  environment: Schema.optional(Schema.Array(Schema.String)),
  subscription: Schema.optional(Schema.Array(Schema.String)),
})
type HeaderOverride = typeof HeaderOverride.Type
const HeaderOverrides = Schema.Record(Schema.String, HeaderOverride)
const defaultSource = "https://models.opencode.ai"

// The experimental v2 API, limited to the model types opencode keeps, with the hidden OpenAI subscription lists included.
export const catalogPath = `/experimental/v2.0/api.json?type=${TYPES.join(",")}&include=${OPENAI_SUBSCRIPTIONS.join(",")}`
export const indexPath = `/experimental/v2.0/index.json?include=${OPENAI_SUBSCRIPTIONS.join(",")}`
export const providerPath = (id: string) => `/experimental/v2.0/providers/${encodeURIComponent(id)}.json`

export const decodeSnapshot = (text: string, speeds = false) =>
  decodeCatalog(text).pipe(Effect.flatMap((catalog) => normalize(catalog, speeds)))

export const decodeSnapshotForCompile = (text: string, speeds = false) =>
  decodeCatalog(text).pipe(
    Effect.flatMap((catalog) => {
      const dateCosts: DateCost[] = []
      return normalize(catalog, speeds, dateCosts).pipe(Effect.map((snapshots) => ({ snapshots, dateCosts })))
    }),
  )

function decodeBase64(input: string) {
  const binary = atob(input)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
  return bytes
}

async function gunzipJson(input: string): Promise<unknown> {
  const stream = new Blob([decodeBase64(input)]).stream().pipeThrough(new DecompressionStream("gzip"))
  return new Response(stream).json()
}

function applyProviderDateCosts(
  providerID: string,
  models: readonly Model.Info[],
  overrides: readonly DateCost[],
  today: string,
) {
  if (overrides.length === 0) return models
  const updates = new Map<string, Model.Info["cost"]>()
  for (const override of overrides) {
    if (override.providerID !== providerID) continue
    const matched = override.cases.find((item) => !item.date || matchesDate(item.date, today))
    if (matched) updates.set(override.modelID, matched.cost)
  }
  if (updates.size === 0) return models
  return models.map((model) => {
    const updated = updates.get(model.id)
    return updated ? { ...model, cost: updated } : model
  })
}

function compiledPayload(compiled: CompiledSnapshot, providerID: string, speeds: boolean) {
  if (speeds && Object.hasOwn(compiled.speeds, providerID)) return compiled.speeds[providerID]
  if (Object.hasOwn(compiled.base, providerID)) return compiled.base[providerID]
  return undefined
}

export const decodeCompiledHeaders = (compiled: CompiledSnapshot) =>
  Effect.promise(async () => (await gunzipJson(compiled.index)) as readonly Header[])

export const decodeCompiledProviderModels = (
  compiled: CompiledSnapshot,
  providerID: string,
  speeds = false,
  today = utcDay(),
) =>
  Effect.promise(async () => {
    const payload = compiledPayload(compiled, providerID, speeds)
    if (payload === undefined) return undefined
    const models = (await gunzipJson(payload)) as readonly Model.Info[]
    return applyProviderDateCosts(providerID, models, compiled.dateCosts[speeds ? "speeds" : "base"], today)
  })

export const decodeCompiledSnapshot = (compiled: CompiledSnapshot, speeds = false, today = utcDay()) =>
  Effect.promise(async (): Promise<readonly Snapshot[]> => {
    const headers = (await gunzipJson(compiled.index)) as readonly Header[]
    const overrides = compiled.dateCosts[speeds ? "speeds" : "base"]
    return Promise.all(
      headers.map(async (header) => {
        const payload = compiledPayload(compiled, header.info.id, speeds)
        const raw = payload === undefined ? [] : ((await gunzipJson(payload)) as readonly Model.Info[])
        return {
          ...header,
          models: applyProviderDateCosts(header.info.id, raw, overrides, today),
        } satisfies Snapshot
      }),
    )
  })

// Bundled snapshot of the catalog at `catalogPath`, committed at
// packages/core/src/models-dev/snapshot.txt and refreshed via
// `bun run script/update-models-snapshot.ts`. Production builds pre-normalize
// and gzip each provider separately into `models-dev/bundled.ts`, while dev
// and tests decode the raw snapshot directly. Cached per isolate (invalidated
// on UTC day rollover for date-scoped promo prices) because one isolate can
// host many runtimes (Cloudflare colocates Durable Object instances).
const bundledCache: { day?: string; readonly values: Map<boolean, readonly Snapshot[]> } = { values: new Map() }
const bundledCompiledCache: {
  day?: string
  headers?: readonly Header[]
  readonly models: Map<string, readonly Model.Info[]>
} = { models: new Map() }

const resetCompiledDay = (day: string) => {
  if (bundledCompiledCache.day === day) return
  bundledCompiledCache.day = day
  bundledCompiledCache.models.clear()
}

const bundledCompiledHeaders = (compiled: CompiledSnapshot) =>
  Effect.suspend(() => {
    if (bundledCompiledCache.headers) return Effect.succeed(bundledCompiledCache.headers)
    return decodeCompiledHeaders(compiled).pipe(
      Effect.tap((headers) => Effect.sync(() => (bundledCompiledCache.headers = headers))),
    )
  })

const bundledCompiledProviderModels = (compiled: CompiledSnapshot, providerID: string, speeds: boolean) =>
  Effect.suspend(() => {
    const day = utcDay()
    resetCompiledDay(day)
    const slot = `${speeds ? "1" : "0"}:${providerID}`
    const cached = bundledCompiledCache.models.get(slot)
    if (cached) return Effect.succeed(cached)
    return decodeCompiledProviderModels(compiled, providerID, speeds, day).pipe(
      Effect.tap((models) => Effect.sync(() => models && bundledCompiledCache.models.set(slot, models))),
    )
  })

const bundledSnapshot = (speeds: boolean) =>
  Effect.suspend(() => {
    const day = utcDay()
    if (bundledCache.day !== day) {
      bundledCache.day = day
      bundledCache.values.clear()
    }
    const cached = bundledCache.values.get(speeds)
    if (cached) return Effect.succeed(cached)
    const load =
      typeof bundled === "string" ? decodeSnapshot(bundled, speeds) : decodeCompiledSnapshot(bundled, speeds, day)
    return load.pipe(Effect.tap((snapshot) => Effect.sync(() => bundledCache.values.set(speeds, snapshot))))
  })

// Versioned so an entry cached for another catalog query is never read: v1 was the v1 API, v2 had no realtime models,
// v3 no embedding or transcription models, v4 the monolith catalog, v5 the sparse index + per-provider shards.
const cacheKey = (source: string) =>
  source === defaultSource ? "models-dev:v4:catalog" : `models-dev:v4:catalog:${Hash.fast(source)}`

const sparsePrefix = (source: string) =>
  source === defaultSource ? "models-dev:v5" : `models-dev:v5:${Hash.fast(source)}`

export const bodyDigest = (text: string) => Hash.sha256(text)

const shardHash = (text: string) => bodyDigest(text).slice(0, 16)

const metaEntry = (updatedAt: number, digest?: string, etag?: string): typeof CacheMeta.Type => ({
  updatedAt,
  ...(digest ? { digest } : {}),
  ...(etag ? { etag } : {}),
})

function headerFromOverride(entry: HeaderOverride): Header | undefined {
  if (!entry.info) return undefined
  return {
    info: {
      id: Provider.ID.make(entry.info.id),
      name: entry.info.name,
      activation: "auto",
      package: entry.info.package,
      ...(entry.info.baseURL ? { settings: { baseURL: entry.info.baseURL } } : {}),
    },
    ...(entry.voices && entry.voices.length > 0 ? { voices: entry.voices } : {}),
    environment: entry.environment ?? [],
  }
}

function overrideFromSnapshot(hash: string, snapshot: Snapshot | undefined): HeaderOverride {
  if (!snapshot?.info.package) return { hash }
  const baseURL = typeof snapshot.info.settings?.baseURL === "string" ? snapshot.info.settings.baseURL : undefined
  return {
    hash,
    info: {
      id: snapshot.info.id,
      name: snapshot.info.name,
      package: snapshot.info.package,
      ...(baseURL ? { baseURL } : {}),
    },
    ...(snapshot.voices && snapshot.voices.length > 0 ? { voices: snapshot.voices } : {}),
    environment: snapshot.environment,
  }
}

function sameStringArray(left: readonly string[] | undefined, right: readonly string[] | undefined) {
  if (left === right) return true
  if (!left || !right || left.length !== right.length) return false
  return left.every((value, index) => value === right[index])
}

function sameHeaders(left: readonly Header[], right: readonly Header[]) {
  if (left.length !== right.length) return false
  for (let i = 0; i < left.length; i++) {
    const a = left[i]!
    const b = right[i]!
    if (
      a.info.id !== b.info.id ||
      a.info.name !== b.info.name ||
      a.info.package !== b.info.package ||
      a.info.settings?.baseURL !== b.info.settings?.baseURL ||
      !sameStringArray(a.environment, b.environment)
    )
      return false
    if ((a.voices?.length ?? 0) !== (b.voices?.length ?? 0)) return false
    if (
      a.voices &&
      b.voices &&
      a.voices.some(
        (voice, idx) =>
          voice.id !== b.voices![idx]?.id ||
          voice.name !== b.voices![idx]?.name ||
          voice.api !== b.voices![idx]?.api ||
          voice.releaseDate !== b.voices![idx]?.releaseDate,
      )
    )
      return false
    const aSubs = a.subscriptions
    const bSubs = b.subscriptions
    if (Boolean(aSubs) !== Boolean(bSubs)) return false
    if (aSubs && bSubs) {
      const aKeys = Object.keys(aSubs)
      const bKeys = Object.keys(bSubs)
      if (aKeys.length !== bKeys.length) return false
      if (aKeys.some((key) => !sameStringArray(aSubs[key], bSubs[key]))) return false
    }
  }
  return true
}

const MAX_NEW_PROVIDERS_PER_REFRESH = 20
const SHARD_FETCH_CONCURRENCY = 4
const PROVIDER_REFRESH_COOLDOWN_MS = Duration.toMillis(Duration.seconds(60))

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      const bus = yield* Bus.Service
      const app = yield* App.Service
      const kv = yield* KV.Service
      const overrides = yield* FlagResolve.Overrides
      const http = (yield* HttpClient.HttpClient).pipe(
        HttpClient.retryTransient({
          retryOn: "errors-and-responses",
          times: 2,
          schedule: Schedule.exponential(200).pipe(Schedule.jittered),
        }),
      )

      const source = options?.url || defaultSource
      const fetch = options?.fetch ?? true
      const poll = options?.poll ?? fetch
      const useKV = !options?.file
      const sparseFlag = FlagResolve.resolve({ entries: [], channel: app.channel, overrides }).models_dev_sparse.enabled
      const userAgent = App.useragent(app)
      const key = cacheKey(source)
      const metaKey = `${key}:meta`
      const v5Prefix = sparsePrefix(source)
      const sparseIndexKey = `${v5Prefix}:index`
      const sparseMetaKey = `${v5Prefix}:index:meta`
      const sparseHeadersKey = `${v5Prefix}:headers`
      const sparseProviderPrefix = `${v5Prefix}:provider:`
      const sparseProviderKey = (id: string) => `${sparseProviderPrefix}${id}`
      const ttl = Duration.minutes(5)
      const lock = Semaphore.makeUnsafe(1)

      // Free the multi-MB rows cached under earlier keys.
      yield* Effect.forEach(
        ["models-dev:", "models-dev:v2:", "models-dev:v3:"].map((prefix) => key.replace("models-dev:v4:", prefix)),
        (old) => Effect.andThen(kv.remove(old), kv.remove(`${old}:meta`)),
        { discard: true },
      )

      let revisionCounter = 0
      let sparseUnsupported = false
      const useSparse = () => sparseFlag && !sparseUnsupported && useKV

      // Hand a refreshed catalog straight to populate() without rereading KV, and
      // keep working when KV rejects the payload (e.g. DO SQLite row limits).
      // `populated` resets each refresh so retired flag slots don't retain `pending`.
      const populated = new Set<boolean>()
      const memory: {
        pending?: { catalog: Record<string, unknown>; remaining: Set<boolean> }
        meta?: typeof CacheMeta.Type
      } = {}

      const sparse: {
        indexLoaded: boolean
        index?: SourceIndex
        indexMeta?: typeof CacheMeta.Type
        headersLoaded: boolean
        headerOverrides: Map<string, HeaderOverride>
        cachedHeaders?: readonly Header[]
        shards: Map<string, ShardCache>
        normalizedModels: Map<string, { readonly hash: string; readonly day: string; readonly models: readonly Model.Info[] }>
        activeProviders: Set<Provider.ID>
        providerCooldown: Map<Provider.ID, number>
        providerLocks: Map<string, Semaphore.Semaphore>
      } = {
        indexLoaded: false,
        headersLoaded: false,
        headerOverrides: new Map(),
        shards: new Map(),
        normalizedModels: new Map(),
        activeProviders: new Set(),
        providerCooldown: new Map(),
        providerLocks: new Map(),
      }

      const providerLock = (id: string) => {
        const existing = sparse.providerLocks.get(id)
        if (existing) return existing
        const created = Semaphore.makeUnsafe(1)
        sparse.providerLocks.set(id, created)
        return created
      }

      // Tracks whether KV currently holds a cached monolith catalog so bundled reads can
      // stay on the per-provider compiled floor without reading/parsing a multi-MB KV row.
      let kvCached: boolean | undefined

      const hasKVCache = Effect.fnUntraced(function* () {
        if (!useKV) return false
        if (kvCached !== undefined) return kvCached
        const present = (yield* kv.get(metaKey)) !== undefined || (yield* kv.get(key)) !== undefined
        kvCached = present
        return present
      })

      const compiledFloor = Effect.fnUntraced(function* () {
        if (typeof bundled === "string" || options?.file || options?.snapshot === false || memory.pending)
          return undefined
        if (yield* hasKVCache()) return undefined
        return bundled
      })

      const loadFromCache = Effect.fnUntraced(function* () {
        if (!useKV) return
        const value = yield* kv.get(key)
        const cached = Schema.decodeUnknownOption(Cache)(value)
        if (Option.isSome(cached)) {
          kvCached = true
          return cached.value.body
        }
        if (value === undefined) {
          kvCached = false
          return
        }
        kvCached = false
        yield* kv.remove(key)
        yield* kv.remove(metaKey)
      })

      const requestPath = Effect.fn("ModelsDev.requestPath")(function* (path: string, etag?: string) {
        return yield* HttpClientRequest.get(`${source}${path}`).pipe(
          HttpClientRequest.setHeader("User-Agent", userAgent),
          HttpClientRequest.setHeaders(etag ? { "If-None-Match": etag } : {}),
          http.execute,
          Effect.flatMap((res) =>
            etag && res.status === 304
              ? Effect.undefined
              : HttpClientResponse.filterStatusOk(res).pipe(
                  Effect.flatMap((ok) => Effect.map(ok.text, (text) => ({ text, etag: ok.headers.etag }))),
                ),
          ),
          Effect.timeout("10 seconds"),
        )
      })

      const fetchApi = Effect.fn("ModelsDev.fetchApi")(function* (etag?: string) {
        return yield* requestPath(catalogPath, etag).pipe(
          // A custom mirror may only serve the v1 catalog, which is converted when decoded.
          Effect.catchIf(
            (error) =>
              source !== defaultSource && HttpClientError.isHttpClientError(error) && error.response?.status === 404,
            () => requestPath("/api.json", etag),
          ),
        )
      })

      const tryKV = <A>(message: string, effect: Effect.Effect<A>) =>
        effect.pipe(
          Effect.as(true),
          Effect.catchCauseIf(
            (cause) => !Cause.hasInterruptsOnly(cause),
            (cause) => Effect.logWarning(message, { cause }).pipe(Effect.as(false)),
          ),
        )

      const loadFloorHeaders = Effect.fnUntraced(function* () {
        if (options?.snapshot === false) return [] as readonly Header[]
        if (typeof bundled !== "string") return yield* bundledCompiledHeaders(bundled)
        return toHeaders(yield* bundledSnapshot(false).pipe(Effect.orDie))
      })

      const loadSparseIndex = Effect.fnUntraced(function* () {
        if (sparse.indexLoaded) return sparse.index
        const value = yield* kv.get(sparseIndexKey)
        sparse.indexLoaded = true
        if (value === undefined) return undefined
        const decoded = Schema.decodeUnknownOption(IndexCache)(value)
        if (Option.isSome(decoded)) {
          sparse.index = decoded.value.body
          return sparse.index
        }
        yield* tryKV("Failed to remove corrupted models.dev sparse index", kv.remove(sparseIndexKey))
        yield* tryKV("Failed to remove corrupted models.dev sparse index metadata", kv.remove(sparseMetaKey))
        return undefined
      })

      const loadSparseHeaderOverrides = Effect.fnUntraced(function* () {
        if (sparse.headersLoaded) return sparse.headerOverrides
        const value = yield* kv.get(sparseHeadersKey)
        sparse.headersLoaded = true
        if (value === undefined) return sparse.headerOverrides
        const decoded = Schema.decodeUnknownOption(HeaderOverrides)(value)
        if (Option.isSome(decoded)) {
          for (const [id, entry] of Object.entries(decoded.value)) sparse.headerOverrides.set(id, entry)
          return sparse.headerOverrides
        }
        yield* tryKV("Failed to remove corrupted models.dev sparse headers", kv.remove(sparseHeadersKey))
        return sparse.headerOverrides
      })

      const persistHeaderOverrides = Effect.fnUntraced(function* () {
        const record = Object.fromEntries(sparse.headerOverrides)
        yield* tryKV("Failed to cache models.dev provider headers", kv.set(sparseHeadersKey, record))
      })

      const loadShard = Effect.fnUntraced(function* (id: string) {
        const cached = sparse.shards.get(id)
        if (cached) return cached
        const value = yield* kv.get(sparseProviderKey(id))
        if (value === undefined) return undefined
        const decoded = Schema.decodeUnknownOption(ShardCache)(value)
        if (Option.isSome(decoded)) {
          sparse.shards.set(id, decoded.value)
          return decoded.value
        }
        yield* tryKV(`Failed to remove corrupted models.dev provider shard ${id}`, kv.remove(sparseProviderKey(id)))
        return undefined
      })

      const effectiveSubscriptions = Effect.fnUntraced(function* () {
        const floorHeaders = yield* loadFloorHeaders()
        const overridesMap = yield* loadSparseHeaderOverrides()
        const floorOpenAI = floorHeaders.find((header) => header.info.id === Provider.ID.openai)
        const result: Record<string, readonly string[]> = { ...(floorOpenAI?.subscriptions ?? {}) }
        for (const subID of OPENAI_SUBSCRIPTIONS) {
          const override = overridesMap.get(subID)?.subscription
          if (override) result[subID] = override
        }
        return result
      })

      const fetchShard = Effect.fn("ModelsDev.fetchShard")(function* (
        id: string,
        force = false,
        persistHeaders = true,
      ) {
        return yield* providerLock(id).withPermit(
          Effect.gen(function* () {
            yield* loadSparseHeaderOverrides()
            const existing = yield* loadShard(id)
            const response = yield* requestPath(providerPath(id), !force && existing?.hash ? existing.etag : undefined).pipe(
              Effect.catchIf(
                (error) => HttpClientError.isHttpClientError(error) && error.response?.status === 404,
                () => Effect.undefined,
              ),
              Effect.catch((error) =>
                Effect.logWarning(`Failed to fetch models.dev provider shard ${id}`, { error }).pipe(
                  Effect.as(undefined),
                ),
              ),
            )
            const now = yield* Clock.currentTimeMillis
            if (!response) {
              if (!existing) return undefined
              const touched: ShardCache = { ...existing, updatedAt: now }
              sparse.shards.set(id, touched)
              return { shard: touched, changed: false }
            }
            const parsed = yield* decodeUnknownJson(response.text).pipe(Effect.option)
            if (Option.isNone(parsed)) return undefined
            const hash = shardHash(response.text)
            const nextShard: ShardCache = {
              hash,
              ...(response.etag ? { etag: response.etag } : {}),
              updatedAt: now,
              body: response.text,
            }
            const changed = !existing || existing.hash !== hash
            if (OPENAI_SUBSCRIPTIONS.includes(id)) {
              const ids = extractSubscription(parsed.value)
              sparse.headerOverrides.set(id, { hash, ...(ids ? { subscription: ids } : {}) })
            }
            if (!OPENAI_SUBSCRIPTIONS.includes(id)) {
              if (Option.isNone(decodeProvider(parsed.value))) return undefined
              const normalized = yield* normalizeSingleProvider(parsed.value, false, utcDay(), {})
              sparse.headerOverrides.set(id, overrideFromSnapshot(hash, normalized))
            }
            sparse.shards.set(id, nextShard)
            yield* tryKV(`Failed to cache models.dev provider shard ${id}`, kv.set(sparseProviderKey(id), nextShard))
            if (persistHeaders) yield* persistHeaderOverrides()
            if (changed) {
              sparse.normalizedModels.delete(`0:${id}`)
              sparse.normalizedModels.delete(`1:${id}`)
              sparse.cachedHeaders = undefined
            }
            return { shard: nextShard, changed }
          }),
        )
      })

      const floorProviderModels = Effect.fnUntraced(function* (id: Provider.ID, speeds: boolean) {
        if (options?.snapshot === false) return undefined
        if (typeof bundled !== "string") return yield* bundledCompiledProviderModels(bundled, id, speeds)
        const snapshots = yield* bundledSnapshot(speeds).pipe(Effect.orDie)
        return snapshots.find((snapshot) => snapshot.info.id === id)?.models
      })

      const normalizeShardModels = Effect.fnUntraced(function* (id: Provider.ID, shard: ShardCache, speeds: boolean) {
        const day = utcDay()
        const slot = `${speeds ? "1" : "0"}:${id}`
        const cached = sparse.normalizedModels.get(slot)
        if (cached && cached.hash === shard.hash && cached.day === day) return cached.models
        const parsed = yield* decodeUnknownJson(shard.body).pipe(Effect.option)
        if (Option.isNone(parsed)) return [] as readonly Model.Info[]
        const subscriptions = id === Provider.ID.openai ? yield* effectiveSubscriptions() : {}
        const snapshot = yield* normalizeSingleProvider(parsed.value, speeds, day, subscriptions)
        const models = snapshot?.models ?? ([] as readonly Model.Info[])
        sparse.normalizedModels.set(slot, { hash: shard.hash, day, models })
        return models
      })

      const buildSparseHeaders = Effect.fnUntraced(function* () {
        if (sparse.cachedHeaders) return sparse.cachedHeaders
        const [floorHeaders, index, overridesMap, subscriptions] = yield* Effect.all([
          loadFloorHeaders(),
          loadSparseIndex(),
          loadSparseHeaderOverrides(),
          effectiveSubscriptions(),
        ])
        const floorByID = new Map(floorHeaders.map((header) => [header.info.id, header] as const))
        const withSubscriptions = (header: Header): Header =>
          header.info.id === Provider.ID.openai && Object.keys(subscriptions).length > 0
            ? { ...header, subscriptions }
            : header

        if (!index) {
          const result: Header[] = []
          const seen = new Set<string>()
          for (const floor of floorHeaders) {
            seen.add(floor.info.id)
            const override = overridesMap.get(floor.info.id)
            const base = (override && headerFromOverride(override)) ?? floor
            result.push(withSubscriptions(base))
          }
          for (const [id, override] of overridesMap) {
            if (seen.has(id) || OPENAI_SUBSCRIPTIONS.includes(id)) continue
            const header = headerFromOverride(override)
            if (header) result.push(withSubscriptions(header))
          }
          sparse.cachedHeaders = result
          return result
        }

        const result: Header[] = []
        for (const entry of Object.values(index.providers)) {
          if (OPENAI_SUBSCRIPTIONS.includes(entry.id)) continue
          if (!entry.types.some((type) => TYPES.includes(type))) continue
          const id = Provider.ID.make(entry.id)
          const override = overridesMap.get(entry.id)
          const base = (override && headerFromOverride(override)) ?? floorByID.get(id)
          if (!base) continue
          const merged: Header = {
            ...base,
            info: { ...base.info, name: entry.name },
            environment: [...entry.env],
          }
          result.push(withSubscriptions(merged))
        }
        sparse.cachedHeaders = result
        return result
      })

      const sparseModels = Effect.fn("ModelsDev.sparseModels")(function* (
        providerIDs: ReadonlySet<Provider.ID>,
        speeds: boolean,
      ) {
        for (const id of providerIDs) sparse.activeProviders.add(id)
        const index = yield* loadSparseIndex()
        const entries = yield* Effect.forEach(
          providerIDs,
          (id) =>
            Effect.gen(function* () {
              if (index && !Object.hasOwn(index.providers, id)) return [id, [] as readonly Model.Info[]] as const
              const targetHash = index?.providers[id]?.hash
              const day = utcDay()
              const slot = `${speeds ? "1" : "0"}:${id}`
              const memo = sparse.normalizedModels.get(slot)
              if (memo && memo.day === day && (!targetHash || memo.hash === targetHash)) return [id, memo.models] as const

              const existing = yield* loadShard(id)
              if (existing && (!targetHash || existing.hash === targetHash)) {
                return [id, yield* normalizeShardModels(id, existing, speeds)] as const
              }

              if (targetHash && fetch) {
                const fetched = yield* fetchShard(id, false)
                if (fetched) return [id, yield* normalizeShardModels(id, fetched.shard, speeds)] as const
              }

              if (existing) return [id, yield* normalizeShardModels(id, existing, speeds)] as const
              const fromFloor = yield* floorProviderModels(id, speeds)
              return fromFloor ? ([id, fromFloor] as const) : undefined
            }),
          { concurrency: SHARD_FETCH_CONCURRENCY },
        )
        return new Map(entries.filter((entry): entry is readonly [Provider.ID, readonly Model.Info[]] => entry !== undefined))
      })

      let invalidateCaches: Effect.Effect<void> = Effect.void

      const sparseGet = Effect.fn("ModelsDev.sparseGet")(function* (speeds: boolean): Effect.fn.Return<readonly Snapshot[]> {
        let index = yield* loadSparseIndex()
        if (!index && options?.snapshot === false && fetch) {
          yield* refresh(false)
          index = yield* loadSparseIndex()
        }
        const headers = yield* buildSparseHeaders()
        const floorSnapshots =
          options?.snapshot === false
            ? new Map<Provider.ID, readonly Model.Info[]>()
            : new Map(
                (yield* bundledSnapshot(speeds).pipe(Effect.orDie)).map(
                  (snapshot) => [snapshot.info.id, snapshot.models] as const,
                ),
              )
        const scanned = yield* KV.scanAll(kv, sparseProviderPrefix).pipe(Effect.orElseSucceed(() => [] as KV.Entry[]))
        for (const entry of scanned) {
          const id = entry.key.slice(sparseProviderPrefix.length)
          if (sparse.shards.has(id)) continue
          const decoded = Schema.decodeUnknownOption(ShardCache)(entry.value)
          if (Option.isSome(decoded)) sparse.shards.set(id, decoded.value)
        }
        const snapshots = yield* Effect.forEach(
          headers,
          (header) =>
            Effect.gen(function* () {
              const shard = sparse.shards.get(header.info.id)
              const models = shard
                ? yield* normalizeShardModels(header.info.id, shard, speeds)
                : (floorSnapshots.get(header.info.id) ?? ([] as readonly Model.Info[]))
              return { ...header, models } satisfies Snapshot
            }),
          { concurrency: SHARD_FETCH_CONCURRENCY },
        )
        return snapshots as readonly Snapshot[]
      })

      // Best-effort: a cache-write failure must never kill catalog population
      // (Durable Object SQLite caps values below the full catalog size); a boot
      // without a cache hit just refetches.
      const writeCache = Effect.fn("ModelsDev.writeCache")(function* (
        text: string,
        etag: string | undefined,
        digest = bodyDigest(text),
      ) {
        const entry = metaEntry(yield* Clock.currentTimeMillis, digest, etag)
        const ok = yield* tryKV(
          "Failed to cache models.dev catalog",
          kv.set(key, { updatedAt: entry.updatedAt, digest, body: text }).pipe(Effect.andThen(kv.set(metaKey, entry))),
        )
        if (ok) kvCached = true
        memory.meta = ok ? undefined : entry
      })

      const populate = Effect.fn("ModelsDev.populate")(function* (speeds: boolean) {
        if (useSparse()) return yield* sparseGet(speeds)
        populated.add(speeds)
        const fromFile = options?.file
          ? yield* fs.readJson(options.file).pipe(
              Effect.flatMap(Schema.decodeUnknownEffect(Catalog)),
              Effect.orElseSucceed(() => undefined),
            )
          : undefined
        if (fromFile) return yield* normalize(fromFile, speeds)
        if (useKV && memory.pending) {
          const pending = memory.pending
          pending.remaining.delete(speeds)
          if (pending.remaining.size === 0) memory.pending = undefined
          return yield* normalize(pending.catalog, speeds)
        }
        const cached = yield* loadFromCache()
        if (cached) return yield* normalize(cached, speeds)
        const bundled = options?.snapshot === false ? undefined : yield* bundledSnapshot(speeds)
        if (bundled) return bundled
        if (!fetch) return []
        const catalog = yield* lock.withPermit(
          Effect.gen(function* () {
            const stored = (useKV ? memory.pending?.catalog : undefined) ?? (yield* loadFromCache())
            if (stored) return stored
            const response = yield* fetchApi()
            if (!response) return {}
            const decoded = yield* decodeCatalog(response.text)
            if (Object.keys(decoded).length === 0) return {}
            yield* writeCache(response.text, response.etag)
            return decoded
          }),
        )
        return yield* normalize(catalog, speeds)
      }, Effect.orDie)

      const caches = yield* Effect.forEach([false, true], (speeds) =>
        Effect.cachedInvalidateWithTTL(populate(speeds), Duration.infinity),
      )
      invalidateCaches = Effect.forEach(caches, ([, invalidate]) => invalidate, { discard: true })
      const get = (speeds = false) => caches[Number(speeds)][0]
      const headers = Effect.fn("ModelsDev.headers")(function* (speeds = false) {
        if (useSparse()) {
          const existing = yield* loadSparseIndex()
          if (!existing && options?.snapshot === false && fetch) yield* refresh(false)
          return yield* buildSparseHeaders()
        }
        const floor = yield* compiledFloor()
        if (floor) return yield* bundledCompiledHeaders(floor)
        return toHeaders(yield* get(speeds))
      })
      const models = Effect.fn("ModelsDev.models")(function* (
        providerIDs: ReadonlySet<Provider.ID>,
        speeds = false,
      ) {
        if (providerIDs.size === 0) return new Map<Provider.ID, readonly Model.Info[]>()
        if (useSparse()) return yield* sparseModels(providerIDs, speeds)
        const floor = yield* compiledFloor()
        if (floor) {
          const entries = yield* Effect.forEach(
            providerIDs,
            (id) =>
              bundledCompiledProviderModels(floor, id, speeds).pipe(
                Effect.map((list) => (list ? ([id, list] as const) : undefined)),
              ),
            { concurrency: "unbounded" },
          )
          return new Map(entries.filter((entry): entry is readonly [Provider.ID, readonly Model.Info[]] => entry !== undefined))
        }
        const catalog = yield* get(speeds)
        return new Map(
          catalog
            .filter((snapshot) => providerIDs.has(snapshot.info.id))
            .map((snapshot) => [snapshot.info.id, snapshot.models] as const),
        )
      })

      const refreshMonolith = Effect.fn("ModelsDev.refreshMonolith")(function* (force: boolean) {
        const stored =
          memory.meta ??
          Option.getOrUndefined(
            Schema.decodeUnknownOption(CacheMeta)((yield* kv.get(metaKey)) ?? (yield* kv.get(key))),
          )
        if (!force && stored && (yield* Clock.currentTimeMillis) - stored.updatedAt < Duration.toMillis(ttl)) return
        // Only revalidate with ETag when a digest backs the cached body, so a 304 can't preserve an empty cache.
        const response = yield* fetchApi(!force && stored?.digest ? stored.etag : undefined)
        const digest = response && bodyDigest(response.text)
        // Skip invalidation and Refreshed for a byte-identical or 304 response.
        if (!force && stored && (!response || stored.digest === digest)) {
          memory.pending = undefined
          const entry = metaEntry(yield* Clock.currentTimeMillis, stored.digest, response?.etag ?? stored.etag)
          if (memory.meta) {
            memory.meta = entry
            return
          }
          yield* tryKV("Failed to cache models.dev metadata", kv.set(metaKey, entry))
          return
        }
        if (!response) return
        const catalog = yield* decodeCatalog(response.text)
        if (Object.keys(catalog).length === 0) {
          yield* Effect.logWarning("Ignored empty models.dev catalog")
          return
        }
        yield* writeCache(response.text, response.etag, digest)
        memory.pending = { catalog, remaining: new Set(populated) }
        populated.clear()
        revisionCounter++
        yield* invalidateCaches
        yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
      })

      const sparseRefresh = Effect.fn("ModelsDev.sparseRefresh")(function* (force: boolean) {
        const stored =
          sparse.indexMeta ??
          Option.getOrUndefined(
            Schema.decodeUnknownOption(CacheMeta)((yield* kv.get(sparseMetaKey)) ?? (yield* kv.get(sparseIndexKey))),
          )
        if (!force && stored && (yield* Clock.currentTimeMillis) - stored.updatedAt < Duration.toMillis(ttl)) return
        const fetched = yield* requestPath(indexPath, !force && stored?.digest ? stored.etag : undefined).pipe(
          Effect.map((response) => ({ _tag: "ok" as const, response })),
          Effect.catchIf(
            (error) => HttpClientError.isHttpClientError(error) && error.response?.status === 404,
            () => Effect.succeed({ _tag: "unsupported" as const }),
          ),
        )
        if (fetched._tag === "unsupported") {
          sparseUnsupported = true
          yield* refreshMonolith(force)
          return
        }
        const response = fetched.response
        const digest = response && bodyDigest(response.text)
        const now = yield* Clock.currentTimeMillis
        if (!force && stored && (!response || stored.digest === digest)) {
          const entry = metaEntry(now, stored.digest, response?.etag ?? stored.etag)
          if (sparse.indexMeta) {
            sparse.indexMeta = entry
          }
          if (!sparse.indexMeta) {
            yield* tryKV("Failed to cache models.dev sparse index metadata", kv.set(sparseMetaKey, entry))
          }
          // Heal any active provider whose shard failed to download earlier while offline.
          const currentIndex = yield* loadSparseIndex()
          if (!currentIndex) return
          const missingActive: string[] = []
          for (const id of sparse.activeProviders) {
            const target = currentIndex.providers[id]
            if (!target) continue
            const cached = yield* loadShard(id)
            if (!cached || cached.hash !== target.hash) missingActive.push(id)
          }
          if (missingActive.length === 0) return
          const healed = yield* Effect.forEach(
            missingActive,
            (id) => fetchShard(id, false, false),
            { concurrency: SHARD_FETCH_CONCURRENCY },
          )
          if (!healed.some((item) => item?.changed)) return
          yield* persistHeaderOverrides()
          sparse.cachedHeaders = undefined
          revisionCounter++
          yield* invalidateCaches
          yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
          return
        }
        if (!response) return
        const index = yield* decodeSourceIndex(response.text)
        if (Object.keys(index.providers).length === 0) {
          yield* Effect.logWarning("Ignored empty models.dev index")
          return
        }
        const nextDigest = digest ?? bodyDigest(response.text)
        const entry = metaEntry(now, nextDigest, response.etag)
        const saved = yield* tryKV(
          "Failed to cache models.dev sparse index",
          kv
            .set(sparseIndexKey, { updatedAt: entry.updatedAt, digest: nextDigest, body: response.text })
            .pipe(Effect.andThen(kv.set(sparseMetaKey, entry))),
        )
        sparse.indexLoaded = true
        sparse.index = index
        sparse.indexMeta = saved ? undefined : entry
        // Reclaim the legacy multi-MB v4 monolith once the compact v5 index is persisted.
        if (saved) {
          kvCached = false
          yield* tryKV("Failed to remove legacy models.dev v4 catalog", Effect.andThen(kv.remove(key), kv.remove(metaKey)))
        }

        const [floorHeaders, overridesMap] = yield* Effect.all([loadFloorHeaders(), loadSparseHeaderOverrides()])
        const floorIDs = new Set<string>(floorHeaders.map((header) => header.info.id))
        const shardsToFetch = new Set<string>()
        // 1. Active providers whose shard hash changed.
        for (const id of sparse.activeProviders) {
          const target = index.providers[id]
          if (!target) continue
          const cached = yield* loadShard(id)
          if (force || !cached || cached.hash !== target.hash) shardsToFetch.add(id)
        }
        // 2. Hidden OpenAI subscription lists when their hash changed.
        for (const subID of OPENAI_SUBSCRIPTIONS) {
          const target = index.providers[subID]
          if (!target) continue
          const cached = yield* loadShard(subID)
          const override = overridesMap.get(subID)
          if (force || !cached || cached.hash !== target.hash || override?.hash !== target.hash) shardsToFetch.add(subID)
        }
        // 3. Brand-new providers not present in the compiled floor or header cache yet (capped).
        let discovered = 0
        for (const item of Object.values(index.providers)) {
          if (discovered >= MAX_NEW_PROVIDERS_PER_REFRESH) break
          if (OPENAI_SUBSCRIPTIONS.includes(item.id)) continue
          if (!item.types.some((type) => TYPES.includes(type))) continue
          if (floorIDs.has(item.id) || overridesMap.has(item.id)) continue
          shardsToFetch.add(item.id)
          discovered++
        }

        const previousHeaders = sparse.cachedHeaders
        const fetchedShards =
          shardsToFetch.size > 0
            ? yield* Effect.forEach(shardsToFetch, (id) => fetchShard(id, force, false), {
                concurrency: SHARD_FETCH_CONCURRENCY,
              })
            : []

        // Prune cached shards and header overrides for providers removed from the index.
        const removed = new Set<string>()
        for (const id of overridesMap.keys()) {
          if (!Object.hasOwn(index.providers, id)) removed.add(id)
        }
        for (const id of sparse.shards.keys()) {
          if (!Object.hasOwn(index.providers, id)) removed.add(id)
        }
        const scanned = yield* KV.scanAll(kv, sparseProviderPrefix).pipe(Effect.orElseSucceed(() => [] as KV.Entry[]))
        for (const row of scanned) {
          const id = row.key.slice(sparseProviderPrefix.length)
          if (!Object.hasOwn(index.providers, id)) removed.add(id)
        }
        for (const id of removed) {
          overridesMap.delete(id)
          sparse.shards.delete(id)
          sparse.normalizedModels.delete(`0:${id}`)
          sparse.normalizedModels.delete(`1:${id}`)
          yield* tryKV(`Failed to prune removed models.dev shard ${id}`, kv.remove(sparseProviderKey(id)))
        }

        if (shardsToFetch.size > 0 || removed.size > 0) yield* persistHeaderOverrides()
        sparse.cachedHeaders = undefined
        yield* invalidateCaches

        const anyShardChanged = fetchedShards.some((item) => item?.changed)
        if (!force && previousHeaders && !anyShardChanged && removed.size === 0) {
          const nextHeaders = yield* buildSparseHeaders()
          if (sameHeaders(previousHeaders, nextHeaders)) {
            sparse.cachedHeaders = previousHeaders
            return
          }
        }
        revisionCounter++
        yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
      })

      const refresh: (force?: boolean) => Effect.Effect<void> = Effect.fn("ModelsDev.refresh")(function* (force = false) {
        yield* lock
          .withPermit(Effect.suspend(() => (useSparse() ? sparseRefresh(force) : refreshMonolith(force))))
          .pipe(
            Effect.tapCause((cause) => Effect.logError("Failed to fetch models.dev", { cause })),
            Effect.ignore,
          )
      })

      const refreshProvider = Effect.fn("ModelsDev.refreshProvider")(function* (
        providerID: Provider.ID,
        force = false,
      ) {
        if (!useSparse()) return false
        if (!fetch && !force) return false
        const now = yield* Clock.currentTimeMillis
        const last = sparse.providerCooldown.get(providerID)
        if (!force && last !== undefined && now - last < PROVIDER_REFRESH_COOLDOWN_MS) return false
        sparse.providerCooldown.set(providerID, now)
        const before = (yield* loadShard(providerID))?.hash
        const result = yield* fetchShard(providerID, force, true)
        if (!result || !result.changed || (before !== undefined && result.shard.hash === before)) return false
        // Keep the in-memory index entry's hash aligned with the freshly fetched shard so
        // the immediate models() read after providers.reload() doesn't re-fetch it against a stale index hash.
        if (sparse.index && Object.hasOwn(sparse.index.providers, providerID)) {
          const current = sparse.index.providers[providerID]!
          if (current.hash !== result.shard.hash) {
            sparse.index = {
              ...sparse.index,
              providers: {
                ...sparse.index.providers,
                [providerID]: { ...current, hash: result.shard.hash },
              },
            }
          }
        }
        sparse.activeProviders.add(providerID)
        sparse.cachedHeaders = undefined
        revisionCounter++
        yield* invalidateCaches
        yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
        return true
      })

      if (poll && !process.argv.includes("--get-yargs-completions"))
        yield* Effect.forkScoped(refresh().pipe(Effect.repeat(Schedule.spaced(ttl)), Effect.ignore))

      return Service.of({ get, headers, models, refresh, refreshProvider, revision: () => revisionCounter })
    }),
  )

export function configured(options?: Options) {
  return makeGlobalNode({
    service: Service,
    layer: layer(options),
    deps: [FSUtil.node, Bus.node, App.node, KV.node, httpClient],
  })
}

export const node = configured()

const headersCache = new WeakMap<readonly Snapshot[], readonly Header[]>()

function toHeaders(snapshots: readonly Snapshot[]) {
  const cached = headersCache.get(snapshots)
  if (cached) return cached
  const result = snapshots.map((snapshot): Header => ({
    info: snapshot.info,
    environment: snapshot.environment,
    ...(snapshot.voices ? { voices: snapshot.voices } : {}),
    ...(snapshot.subscriptions ? { subscriptions: snapshot.subscriptions } : {}),
  }))
  headersCache.set(snapshots, result)
  return result
}

export * as ModelsDev from "./models-dev.js"

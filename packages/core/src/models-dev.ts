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

// Versioned so an entry cached for another format is never read: v1-v4 stored monolith catalogs;
// v5 stores a compact index plus one row per active provider shard.
const sparsePrefix = (source: string) =>
  source === defaultSource ? "models-dev:v5" : `models-dev:v5:${Hash.fast(source)}`

const legacyKey = (source: string, prefix: string) =>
  source === defaultSource ? `${prefix}catalog` : `${prefix}catalog:${Hash.fast(source)}`

export const bodyDigest = (text: string) => Hash.sha256(text)

const shardHash = (text: string) => bodyDigest(text).slice(0, 16)

const metaEntry = (updatedAt: number, digest?: string, etag?: string): typeof CacheMeta.Type => ({
  updatedAt,
  ...(digest ? { digest } : {}),
  ...(etag ? { etag } : {}),
})

// Converts a monolith catalog (from a custom/v1 mirror) into the same v5 index + shard layout.
function catalogToSparse(catalog: Record<string, unknown>, now: number) {
  const source = isV1(catalog) ? toV2(catalog) : catalog
  const providers: Record<string, typeof SourceIndexEntry.Type> = {}
  const shards = new Map<string, ShardCache>()
  for (const [key, value] of Object.entries(source)) {
    const item = Option.getOrUndefined(decodeProvider(value))
    const id = item?.id ?? key
    if (!item && !OPENAI_SUBSCRIPTIONS.includes(id)) continue
    const body = JSON.stringify(value)
    const hash = shardHash(body)
    const types = item
      ? [...new Set(Object.values(item.models).flatMap((m) => (typeof (m as { type?: unknown })?.type === "string" ? [(m as { type: string }).type] : [])))]
      : ["chat"]
    providers[id] = {
      id,
      name: item?.name ?? id,
      env: item ? [...item.env] : [],
      hash,
      bytes: body.length,
      model_count: item ? Object.keys(item.models).length : 0,
      types,
    }
    shards.set(id, { hash, updatedAt: now, body })
  }
  return { index: { version: 1, providers } satisfies SourceIndex, shards }
}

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
      const userAgent = App.useragent(app)
      const prefix = sparsePrefix(source)
      const indexKey = `${prefix}:index`
      const metaKey = `${prefix}:index:meta`
      const providerPrefix = `${prefix}:provider:`
      const providerKey = (id: string) => `${providerPrefix}${id}`
      const ttl = Duration.minutes(5)
      const lock = Semaphore.makeUnsafe(1)

      // Free the multi-MB monolith rows cached under earlier keys.
      if (useKV) {
        yield* Effect.forEach(
          ["models-dev:", "models-dev:v2:", "models-dev:v3:", "models-dev:v4:"].map((p) => legacyKey(source, p)),
          (old) => Effect.andThen(kv.remove(old), kv.remove(`${old}:meta`)),
          { discard: true },
        )
      }

      let revisionCounter = 0
      let monolithMirror = false
      let invalidateCaches: Effect.Effect<void> = Effect.void

      const state: {
        indexLoaded: boolean
        index?: SourceIndex
        meta?: typeof CacheMeta.Type
        cachedHeaders?: readonly Header[]
        shards: Map<string, ShardCache>
        shardHeaders: Map<string, { readonly hash: string; readonly header?: Header; readonly subscription?: readonly string[] }>
        normalizedModels: Map<string, { readonly hash: string; readonly day: string; readonly models: readonly Model.Info[] }>
        activeProviders: Set<Provider.ID>
        providerCooldown: Map<Provider.ID, number>
      } = {
        indexLoaded: false,
        shards: new Map(),
        shardHeaders: new Map(),
        normalizedModels: new Map(),
        activeProviders: new Set(),
        providerCooldown: new Map(),
      }

      const tryKV = <A>(message: string, effect: Effect.Effect<A>) =>
        effect.pipe(
          Effect.as(true),
          Effect.catchCauseIf(
            (cause) => !Cause.hasInterruptsOnly(cause),
            (cause) => Effect.logWarning(message, { cause }).pipe(Effect.as(false)),
          ),
        )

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

      const fetchMonolithApi = Effect.fn("ModelsDev.fetchApi")(function* (etag?: string) {
        return yield* requestPath(catalogPath, etag).pipe(
          // A custom mirror may only serve the v1 catalog, which is converted when decoded.
          Effect.catchIf(
            (error) =>
              source !== defaultSource && HttpClientError.isHttpClientError(error) && error.response?.status === 404,
            () => requestPath("/api.json", etag),
          ),
        )
      })

      const loadFloorHeaders = Effect.fnUntraced(function* () {
        if (options?.snapshot === false) return [] as readonly Header[]
        if (typeof bundled !== "string") return yield* bundledCompiledHeaders(bundled)
        return toHeaders(yield* bundledSnapshot(false).pipe(Effect.orDie))
      })

      const floorProviderModels = Effect.fnUntraced(function* (id: Provider.ID, speeds: boolean) {
        if (options?.snapshot === false) return undefined
        if (typeof bundled !== "string") return yield* bundledCompiledProviderModels(bundled, id, speeds)
        const snapshots = yield* bundledSnapshot(speeds).pipe(Effect.orDie)
        return snapshots.find((snapshot) => snapshot.info.id === id)?.models
      })

      const loadIndex = Effect.fnUntraced(function* () {
        if (!useKV || state.indexLoaded) return state.index
        const value = yield* kv.get(indexKey)
        state.indexLoaded = true
        if (value === undefined) return undefined
        const decoded = Schema.decodeUnknownOption(IndexCache)(value)
        if (Option.isSome(decoded)) {
          state.index = decoded.value.body
          return state.index
        }
        yield* tryKV("Failed to remove corrupted models.dev index", Effect.andThen(kv.remove(indexKey), kv.remove(metaKey)))
        return undefined
      })

      const loadShard = Effect.fnUntraced(function* (id: string) {
        const cached = state.shards.get(id)
        if (cached) return cached
        if (!useKV) return undefined
        const value = yield* kv.get(providerKey(id))
        if (value === undefined) return undefined
        const decoded = Schema.decodeUnknownOption(ShardCache)(value)
        if (Option.isSome(decoded)) {
          state.shards.set(id, decoded.value)
          return decoded.value
        }
        yield* tryKV(`Failed to remove corrupted models.dev shard ${id}`, kv.remove(providerKey(id)))
        return undefined
      })

      const deriveShardHeader = Effect.fnUntraced(function* (id: string, shard: ShardCache) {
        const memo = state.shardHeaders.get(id)
        if (memo && memo.hash === shard.hash) return memo
        const parsed = yield* decodeUnknownJson(shard.body).pipe(Effect.option)
        if (Option.isNone(parsed)) return undefined
        const entry = OPENAI_SUBSCRIPTIONS.includes(id)
          ? { hash: shard.hash, subscription: extractSubscription(parsed.value) }
          : {
              hash: shard.hash,
              header: Option.getOrUndefined(
                Option.map(
                  Option.fromNullishOr(yield* normalizeSingleProvider(parsed.value, false, utcDay(), {})),
                  (snapshot): Header => ({
                    info: snapshot.info,
                    environment: snapshot.environment,
                    ...(snapshot.voices ? { voices: snapshot.voices } : {}),
                  }),
                ),
              ),
            }
        state.shardHeaders.set(id, entry)
        return entry
      })

      const effectiveSubscriptions = Effect.fnUntraced(function* () {
        const floorHeaders = yield* loadFloorHeaders()
        const floorOpenAI = floorHeaders.find((header) => header.info.id === Provider.ID.openai)
        const result: Record<string, readonly string[]> = { ...(floorOpenAI?.subscriptions ?? {}) }
        for (const subID of OPENAI_SUBSCRIPTIONS) {
          const shard = yield* loadShard(subID)
          const derived = shard ? yield* deriveShardHeader(subID, shard) : undefined
          if (derived?.subscription) result[subID] = derived.subscription
        }
        return result
      })

      const fetchShard = Effect.fn("ModelsDev.fetchShard")(function* (id: string, force = false) {
        const existing = yield* loadShard(id)
        const response = yield* requestPath(providerPath(id), !force && existing?.hash ? existing.etag : undefined).pipe(
          Effect.catchIf(
            (error) => HttpClientError.isHttpClientError(error) && error.response?.status === 404,
            () => Effect.undefined,
          ),
          Effect.catch((error) =>
            Effect.logWarning(`Failed to fetch models.dev shard ${id}`, { error }).pipe(Effect.as(undefined)),
          ),
        )
        const now = yield* Clock.currentTimeMillis
        if (!response) {
          if (!existing) return undefined
          const touched: ShardCache = { ...existing, updatedAt: now }
          state.shards.set(id, touched)
          return { shard: touched, changed: false }
        }
        const parsed = yield* decodeUnknownJson(response.text).pipe(Effect.option)
        if (Option.isNone(parsed)) return undefined
        if (!OPENAI_SUBSCRIPTIONS.includes(id) && Option.isNone(decodeProvider(parsed.value))) return undefined
        const hash = shardHash(response.text)
        const nextShard: ShardCache = {
          hash,
          ...(response.etag ? { etag: response.etag } : {}),
          updatedAt: now,
          body: response.text,
        }
        const changed = !existing || existing.hash !== hash
        state.shards.set(id, nextShard)
        if (useKV) yield* tryKV(`Failed to cache models.dev shard ${id}`, kv.set(providerKey(id), nextShard))
        if (changed) {
          state.shardHeaders.delete(id)
          state.normalizedModels.delete(`0:${id}`)
          state.normalizedModels.delete(`1:${id}`)
          state.cachedHeaders = undefined
        }
        return { shard: nextShard, changed }
      })

      const normalizeShardModels = Effect.fnUntraced(function* (id: Provider.ID, shard: ShardCache, speeds: boolean) {
        const day = utcDay()
        const slot = `${speeds ? "1" : "0"}:${id}`
        const cached = state.normalizedModels.get(slot)
        if (cached && cached.hash === shard.hash && cached.day === day) return cached.models
        const parsed = yield* decodeUnknownJson(shard.body).pipe(Effect.option)
        if (Option.isNone(parsed)) return [] as readonly Model.Info[]
        const subscriptions = id === Provider.ID.openai ? yield* effectiveSubscriptions() : {}
        const snapshot = yield* normalizeSingleProvider(parsed.value, speeds, day, subscriptions)
        const models = snapshot?.models ?? ([] as readonly Model.Info[])
        state.normalizedModels.set(slot, { hash: shard.hash, day, models })
        return models
      })

      const buildHeaders = Effect.fnUntraced(function* () {
        if (state.cachedHeaders) return state.cachedHeaders
        const [floorHeaders, index, subscriptions] = yield* Effect.all([
          loadFloorHeaders(),
          loadIndex(),
          effectiveSubscriptions(),
        ])
        const floorByID = new Map(floorHeaders.map((header) => [header.info.id, header] as const))
        const withSubs = (header: Header): Header =>
          header.info.id === Provider.ID.openai && Object.keys(subscriptions).length > 0
            ? { ...header, subscriptions }
            : header

        if (!index) {
          const result: Header[] = []
          const seen = new Set<string>()
          for (const floor of floorHeaders) {
            seen.add(floor.info.id)
            const shard = state.shards.get(floor.info.id)
            const derived = shard ? yield* deriveShardHeader(floor.info.id, shard) : undefined
            result.push(withSubs(derived?.header ?? floor))
          }
          for (const [id, shard] of state.shards) {
            if (seen.has(id) || OPENAI_SUBSCRIPTIONS.includes(id)) continue
            const derived = yield* deriveShardHeader(id, shard)
            if (derived?.header) result.push(withSubs(derived.header))
          }
          state.cachedHeaders = result
          return result
        }

        const result: Header[] = []
        for (const entry of Object.values(index.providers)) {
          if (OPENAI_SUBSCRIPTIONS.includes(entry.id)) continue
          if (!entry.types.some((type) => TYPES.includes(type))) continue
          const id = Provider.ID.make(entry.id)
          const floor = floorByID.get(id)
          const shard = state.shards.get(entry.id) ?? (!floor ? yield* loadShard(entry.id) : undefined)
          const derived = shard ? yield* deriveShardHeader(entry.id, shard) : undefined
          const base = derived?.header ?? floor
          if (!base) continue
          result.push(withSubs({ ...base, info: { ...base.info, name: entry.name }, environment: [...entry.env] }))
        }
        state.cachedHeaders = result
        return result
      })

      const populate = Effect.fn("ModelsDev.populate")(function* (speeds: boolean): Effect.fn.Return<readonly Snapshot[]> {
        if (options?.file) {
          const fromFile = yield* fs.readJson(options.file).pipe(
            Effect.flatMap(Schema.decodeUnknownEffect(Catalog)),
            Effect.orElseSucceed(() => undefined),
          )
          return fromFile ? yield* normalize(fromFile, speeds) : []
        }
        let index = yield* loadIndex()
        if (!index && options?.snapshot === false && fetch) {
          yield* refresh(false)
          index = yield* loadIndex()
        }
        const headers = yield* buildHeaders()
        const floorSnapshots =
          options?.snapshot === false
            ? new Map<Provider.ID, readonly Model.Info[]>()
            : new Map(
                (yield* bundledSnapshot(speeds).pipe(Effect.orDie)).map(
                  (snapshot) => [snapshot.info.id, snapshot.models] as const,
                ),
              )
        const scanned = useKV
          ? yield* KV.scanAll(kv, providerPrefix).pipe(Effect.orElseSucceed(() => [] as KV.Entry[]))
          : []
        for (const entry of scanned) {
          const id = entry.key.slice(providerPrefix.length)
          if (state.shards.has(id)) continue
          const decoded = Schema.decodeUnknownOption(ShardCache)(entry.value)
          if (Option.isSome(decoded)) state.shards.set(id, decoded.value)
        }
        return yield* Effect.forEach(
          headers,
          (header) =>
            Effect.gen(function* () {
              const shard = state.shards.get(header.info.id)
              const models = shard
                ? yield* normalizeShardModels(header.info.id, shard, speeds)
                : (floorSnapshots.get(header.info.id) ?? ([] as readonly Model.Info[]))
              return { ...header, models } satisfies Snapshot
            }),
          { concurrency: SHARD_FETCH_CONCURRENCY },
        )
      })

      const caches = yield* Effect.forEach([false, true], (speeds) =>
        Effect.cachedInvalidateWithTTL(populate(speeds), Duration.infinity),
      )
      invalidateCaches = Effect.forEach(caches, ([, invalidate]) => invalidate, { discard: true })
      const get = (speeds = false) => caches[Number(speeds)][0]

      const headers = Effect.fn("ModelsDev.headers")(function* (speeds = false) {
        if (options?.file) return toHeaders(yield* get(speeds))
        const existing = yield* loadIndex()
        if (!existing && options?.snapshot === false && fetch) yield* refresh(false)
        return yield* buildHeaders()
      })

      const models = Effect.fn("ModelsDev.models")(function* (
        providerIDs: ReadonlySet<Provider.ID>,
        speeds = false,
      ) {
        if (providerIDs.size === 0) return new Map<Provider.ID, readonly Model.Info[]>()
        if (options?.file) {
          const catalog = yield* get(speeds)
          return new Map(
            catalog
              .filter((snapshot) => providerIDs.has(snapshot.info.id))
              .map((snapshot) => [snapshot.info.id, snapshot.models] as const),
          )
        }
        for (const id of providerIDs) state.activeProviders.add(id)
        const index = yield* loadIndex()
        const entries = yield* Effect.forEach(
          providerIDs,
          (id) =>
            Effect.gen(function* () {
              if (index && !Object.hasOwn(index.providers, id)) return [id, [] as readonly Model.Info[]] as const
              const targetHash = index?.providers[id]?.hash
              const day = utcDay()
              const slot = `${speeds ? "1" : "0"}:${id}`
              const memo = state.normalizedModels.get(slot)
              if (memo && memo.day === day && (!targetHash || memo.hash === targetHash)) return [id, memo.models] as const

              const existing = yield* loadShard(id)
              if (existing && (!targetHash || existing.hash === targetHash)) {
                return [id, yield* normalizeShardModels(id, existing, speeds)] as const
              }
              if (targetHash && fetch && !monolithMirror) {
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

      const commitMeta = Effect.fnUntraced(function* (entry: typeof CacheMeta.Type) {
        if (state.meta) {
          state.meta = entry
          return
        }
        if (useKV) yield* tryKV("Failed to cache models.dev metadata", kv.set(metaKey, entry))
      })

      const refresh: (force?: boolean) => Effect.Effect<void> = Effect.fn("ModelsDev.refresh")(function* (force = false) {
        if (options?.file) return
        yield* lock
          .withPermit(
            Effect.gen(function* () {
              const stored =
                state.meta ??
                Option.getOrUndefined(
                  Schema.decodeUnknownOption(CacheMeta)((yield* kv.get(metaKey)) ?? (yield* kv.get(indexKey))),
                )
              if (!force && stored && (yield* Clock.currentTimeMillis) - stored.updatedAt < Duration.toMillis(ttl)) return
              const etag = !force && stored?.digest ? stored.etag : undefined

              // Try sparse index first; fall back to monolith api.json (+ /api.json) for custom/v1 mirrors.
              const indexAttempt = monolithMirror
                ? ({ _tag: "monolith" as const })
                : yield* requestPath(indexPath, etag).pipe(
                    Effect.map((response) => ({ _tag: "sparse" as const, response })),
                    Effect.catchIf(
                      (error) => HttpClientError.isHttpClientError(error) && error.response?.status === 404,
                      () => Effect.succeed({ _tag: "monolith" as const }),
                    ),
                  )

              if (indexAttempt._tag === "monolith") {
                monolithMirror = true
                const response = yield* fetchMonolithApi(etag)
                const digest = response && bodyDigest(response.text)
                const now = yield* Clock.currentTimeMillis
                if (!force && stored && (!response || stored.digest === digest)) {
                  yield* commitMeta(metaEntry(now, stored.digest, response?.etag ?? stored.etag))
                  return
                }
                if (!response) return
                const catalog = yield* decodeCatalog(response.text)
                if (Object.keys(catalog).length === 0) {
                  yield* Effect.logWarning("Ignored empty models.dev catalog")
                  return
                }
                const converted = catalogToSparse(catalog, now)
                const indexText = JSON.stringify(converted.index)
                const nextDigest = digest ?? bodyDigest(response.text)
                const entry = metaEntry(now, nextDigest, response.etag)
                const saved = useKV
                  ? yield* tryKV(
                      "Failed to cache models.dev index",
                      kv
                        .set(indexKey, { updatedAt: entry.updatedAt, digest: nextDigest, body: indexText })
                        .pipe(Effect.andThen(kv.set(metaKey, entry))),
                    )
                  : false
                state.indexLoaded = true
                state.index = converted.index
                state.meta = saved ? undefined : entry
                for (const [id, shard] of converted.shards) {
                  state.shards.set(id, shard)
                  state.shardHeaders.delete(id)
                  state.normalizedModels.delete(`0:${id}`)
                  state.normalizedModels.delete(`1:${id}`)
                  if (saved) yield* tryKV(`Failed to cache models.dev shard ${id}`, kv.set(providerKey(id), shard))
                }
                state.cachedHeaders = undefined
                revisionCounter++
                yield* invalidateCaches
                yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
                return
              }

              const response = indexAttempt.response
              const digest = response && bodyDigest(response.text)
              const now = yield* Clock.currentTimeMillis
              if (!force && stored && (!response || stored.digest === digest)) {
                yield* commitMeta(metaEntry(now, stored.digest, response?.etag ?? stored.etag))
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
              const saved = useKV
                ? yield* tryKV(
                    "Failed to cache models.dev index",
                    kv
                      .set(indexKey, { updatedAt: entry.updatedAt, digest: nextDigest, body: response.text })
                      .pipe(Effect.andThen(kv.set(metaKey, entry))),
                  )
                : false
              state.indexLoaded = true
              state.index = index
              state.meta = saved ? undefined : entry

              // Fetch only changed active shards, hidden OpenAI subscription shards, and newly added providers.
              const floorIDs = new Set<string>((yield* loadFloorHeaders()).map((header) => header.info.id))
              const shardsToFetch = new Set<string>()
              for (const id of state.activeProviders) {
                const target = index.providers[id]
                if (!target) continue
                const cached = yield* loadShard(id)
                if (force || !cached || cached.hash !== target.hash) shardsToFetch.add(id)
              }
              for (const subID of OPENAI_SUBSCRIPTIONS) {
                const target = index.providers[subID]
                if (!target) continue
                const cached = yield* loadShard(subID)
                if (force || !cached || cached.hash !== target.hash) shardsToFetch.add(subID)
              }
              for (const item of Object.values(index.providers)) {
                if (OPENAI_SUBSCRIPTIONS.includes(item.id) || floorIDs.has(item.id)) continue
                if (!item.types.some((type) => TYPES.includes(type))) continue
                const cached = yield* loadShard(item.id)
                if (!cached) shardsToFetch.add(item.id)
              }

              if (shardsToFetch.size > 0) {
                yield* Effect.forEach(shardsToFetch, (id) => fetchShard(id, force), {
                  concurrency: SHARD_FETCH_CONCURRENCY,
                })
              }
              state.cachedHeaders = undefined
              revisionCounter++
              yield* invalidateCaches
              yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
            }),
          )
          .pipe(
            Effect.tapCause((cause) => Effect.logError("Failed to fetch models.dev", { cause })),
            Effect.ignore,
          )
      })

      const refreshProvider = Effect.fn("ModelsDev.refreshProvider")(function* (
        providerID: Provider.ID,
        force = false,
      ) {
        if (options?.file || monolithMirror) return false
        if (!fetch && !force) return false
        const now = yield* Clock.currentTimeMillis
        const last = state.providerCooldown.get(providerID)
        if (!force && last !== undefined && now - last < PROVIDER_REFRESH_COOLDOWN_MS) return false
        state.providerCooldown.set(providerID, now)
        const before = (yield* loadShard(providerID))?.hash
        const result = yield* fetchShard(providerID, force)
        if (!result || !result.changed || (before !== undefined && result.shard.hash === before)) return false
        if (state.index && Object.hasOwn(state.index.providers, providerID)) {
          const current = state.index.providers[providerID]!
          if (current.hash !== result.shard.hash) {
            state.index = {
              ...state.index,
              providers: { ...state.index.providers, [providerID]: { ...current, hash: result.shard.hash } },
            }
          }
        }
        state.activeProviders.add(providerID)
        state.cachedHeaders = undefined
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

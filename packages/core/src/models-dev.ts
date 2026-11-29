import { Cause, Context, Duration, Effect, Layer, Option, Result, Schedule, Schema, Semaphore } from "effect"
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
import { native } from "#native"
import { existsSync } from "node:fs"
import { readFile } from "node:fs/promises"
import path from "node:path"
import { fileURLToPath } from "node:url"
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

export type Snapshot = {
  readonly info: Provider.Info
  readonly models: readonly Model.Info[]
  readonly voices?: readonly VoiceModel[]
  readonly environment: readonly string[]
  /** On `openai` only: the model IDs (modes included) each ChatGPT subscription sign-in can use; see `OPENAI_SUBSCRIPTIONS`. */
  readonly subscriptions?: Readonly<Record<string, readonly string[]>>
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

const RoutePeekModel = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  api: Schema.Record(Schema.String, Schema.Unknown),
  recommended_api: Schema.optional(Schema.Unknown),
})
type RoutePeekModel = typeof RoutePeekModel.Type

type ProviderDefaults = {
  readonly packageName: string
  readonly baseURL?: string
  readonly ids: ReadonlySet<string>
}

function resolveProviderDefaults(
  providerID: Provider.ID,
  models: readonly RoutePeekModel[],
  unknown: Set<string>,
  prefer: boolean,
): ProviderDefaults | undefined {
  const routes: { readonly id: string; readonly route: Route }[] = []
  for (const model of models) {
    if (!TYPES.includes(model.type)) continue
    const target = route(providerID, model, unknown, prefer)
    if (target) routes.push({ id: model.id, route: target })
  }
  if (routes.length === 0) return undefined
  // v2 lists APIs per model, so the provider defaults are what most of its models use. A model that
  // builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
  const packaged = routes.filter((entry) => entry.route.package !== undefined)
  const packageName = mostCommon(packaged.map((entry) => entry.route.package))
  if (!packageName) return undefined
  const urls = packaged.map((entry) => entry.route.baseURL)
  const baseURL = urls.every((url) => url !== undefined) ? mostCommon(urls) : undefined
  return {
    packageName,
    baseURL,
    ids: new Set(routes.map((entry) => entry.id)),
  }
}

function expandModelEntries(
  providerID: Provider.ID,
  defaults: ProviderDefaults,
  source: { readonly model: SourceModel; readonly route: Route },
): Model.Info[] {
  const { packageName, baseURL, ids } = defaults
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
  const tiers = Provider.isAISDK(source.route.package)
    ? []
    : [...(source.model.capabilities.service_tier ?? [])].sort((a, b) => tierRank(a) - tierRank(b))
  const speed = (name: string, tier: string) => ({
    name: `${source.model.name} ${name.charAt(0).toUpperCase()}${name.slice(1)}`,
    variants,
    speed: { base: id, id: name, faster: !SLOWER.has(tier) },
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
          cost: modeCost(source.model, baseCost, tier, { cost: mode?.cost }),
          request: tierRequest(source.route.protocol, tier),
        }),
      ]
    }),
    // A mode says how to ask for it itself. models.dev keeps the modes of a service tier for versions that
    // don't read the tiers, so here they only add what the tiers don't cover, such as OpenAI's "pro".
    ...modes
      .filter(([mode, options]) => !tiers.includes(options.service_tier ?? mode))
      .map(([mode, options]) =>
        modelInfo(providerID, { packageName, baseURL }, Model.ID.make(`${source.model.id}-${mode}`), source, {
          ...(TIERS.includes(mode)
            ? speed(mode, mode)
            : { name: `${source.model.name} ${mode.charAt(0).toUpperCase()}${mode.slice(1)}`, variants }),
          cost: modeCost(source.model, baseCost, mode, options),
          request: options,
        }),
      ),
  ]
}

function normalizeProviderEntry(
  item: typeof SourceProvider.Type,
  subscriptions: Record<string, string[]>,
  recommended: boolean,
  unknown: Set<string>,
  failed: { readonly model: string; readonly issue: unknown }[],
): Snapshot | undefined {
  const providerID = Provider.ID.make(item.id)
  // Vertex needs separate handling for location and Express Mode.
  const prefer = recommended && providerID !== Provider.ID.googleVertex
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
  const defaults = resolveProviderDefaults(
    providerID,
    sources.map((s) => s.model),
    unknown,
    prefer,
  )
  if (!defaults) return undefined
  const info = {
    id: providerID,
    name: item.name,
    activation: "auto",
    package: defaults.packageName,
    ...(defaults.baseURL ? { settings: { baseURL: defaults.baseURL } } : {}),
  } satisfies Provider.Info
  const models = sources.flatMap((source) => expandModelEntries(providerID, defaults, source))
  return {
    info,
    models,
    ...(voices.length > 0 ? { voices } : {}),
    environment: [...item.env],
    ...(providerID === Provider.ID.openai && Object.keys(subscriptions).length > 0 ? { subscriptions } : {}),
  }
}

const normalize = Effect.fnUntraced(function* (catalog: Record<string, unknown>, recommended: boolean) {
  const failed: { readonly model: string; readonly issue: unknown }[] = []
  const unknown = new Set<string>()
  const source = isV1(catalog) ? toV2(catalog) : catalog
  const subscriptions = Object.fromEntries(
    OPENAI_SUBSCRIPTIONS.flatMap((id) => {
      const list = Option.getOrUndefined(decodeSubscription(source[id]))
      if (!list) return []
      const ids = Object.values(list.models).flatMap((model) => [
        model.id,
        ...Object.keys(model.experimental?.modes ?? {}).map((mode) => `${model.id}-${mode}`),
      ])
      return [[id, ids]]
    }),
  )
  const snapshots = Object.values(source).flatMap((value) => {
    const item = Option.getOrUndefined(decodeProvider(value))
    if (!item || OPENAI_SUBSCRIPTIONS.includes(item.id)) return []
    const snap = normalizeProviderEntry(item, subscriptions, recommended, unknown, failed)
    return snap ? [snap] : []
  })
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
  return snapshots as readonly Snapshot[]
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
  model: RoutePeekModel,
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

// A mode (a speed, or a mode listed as its own model) without its own cost takes the base prices scaled by its
// service tier's multiplier (the mode name by default), or else the tier's own prices, context tiers included. The base
// context tiers are otherwise kept as they are.
function modeCost(model: SourceModel, base: Model.Info["cost"], name: string, mode: SourceMode): Model.Info["cost"] {
  const [baseDefault, ...baseTiers] = base
  if (mode.cost) return [cost(mode.cost)[0], ...baseTiers]
  const tier = mode.service_tier ?? name
  // A tier's multiplier may only hold for some dates (an introductory price); the one for today is used.
  const today = new Date().toISOString().slice(0, 10)
  const factor = model.cost?.multipliers?.find((multiplier) => {
    if (!Object.keys(multiplier.when).every((key) => key === "service_tier" || key === "date")) return false
    if (Option.getOrUndefined(decodeServiceTier(multiplier.when.service_tier))?.equals !== tier) return false
    if (multiplier.when.date === undefined) return true
    const date = Option.getOrUndefined(decodeDate(multiplier.when.date))
    return (
      date !== undefined &&
      (date.lt === undefined || today < date.lt) &&
      (date.lte === undefined || today <= date.lte) &&
      (date.gt === undefined || today > date.gt) &&
      (date.gte === undefined || today >= date.gte)
    )
  })?.factor
  if (!baseDefault) return base
  if (factor === undefined) return [baseDefault, ...baseTiers].map((prices) => tierPrices(model.cost, prices, tier))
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
const decodeDate = Schema.decodeUnknownOption(
  Schema.Struct({
    lt: Schema.optional(Schema.String),
    lte: Schema.optional(Schema.String),
    gt: Schema.optional(Schema.String),
    gte: Schema.optional(Schema.String),
  }),
)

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
  readonly get: (recommended?: boolean) => Effect.Effect<readonly Snapshot[]>
  readonly refresh: (force?: boolean) => Effect.Effect<void>
}

export const Options = Schema.Struct({
  url: Schema.optional(Schema.String),
  file: Schema.optional(Schema.String),
  fetch: Schema.optional(Schema.Boolean),
  snapshot: Schema.optional(Schema.Boolean),
})
export type Options = typeof Options.Type

export class Service extends Context.Service<Service, Interface>()("@opencode/ModelsDev") {}

const CatalogJson = Schema.fromJsonString(Schema.Record(Schema.String, Schema.Unknown))
const decodeCatalog = (text: string) => {
  if (process.env.OPENCODE_DISABLE_NATIVE === "1") {
    return Schema.decodeUnknownEffect(CatalogJson)(text)
  }
  return Effect.try({
    try: () => {
      const parsed: unknown = JSON.parse(text)
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        throw new Error("Expected models.dev catalog JSON object")
      }
      return parsed as Record<string, unknown>
    },
    catch: (cause) => cause,
  }).pipe(Effect.catch(() => Schema.decodeUnknownEffect(CatalogJson)(text)))
}
const Cache = Schema.Struct({
  updatedAt: Schema.Number,
  // Digest of the raw body, persisted so refresh() can skip republishing a
  // byte-identical catalog. Optional for entries written before it existed.
  digest: Schema.optional(Schema.String),
  body: CatalogJson,
})
const CacheMeta = Schema.Struct({
  updatedAt: Schema.Number,
  digest: Schema.optional(Schema.String),
  etag: Schema.optional(Schema.String),
})
const defaultSource = "https://models.opencode.ai"

// The experimental v2 API, limited to the model types opencode keeps, with the hidden OpenAI subscription lists included.
export const catalogPath = `/experimental/v2.0/api.json?type=${TYPES.join(",")}&include=${OPENAI_SUBSCRIPTIONS.join(",")}`

export const decodeSnapshot = (text: string, recommended = false) =>
  decodeCatalog(text).pipe(Effect.flatMap((catalog) => normalize(catalog, recommended)))

export const decodeSnapshotFile = (filePath: string, recommended = false) =>
  Effect.promise(() => readFile(filePath, "utf8")).pipe(
    Effect.flatMap((text) => decodeSnapshot(text, recommended)),
    Effect.tap(() => Effect.sync(() => native.memoryTrim())),
  )

export interface CatalogProviderSummary {
  readonly id: string
  readonly name: string
  readonly environment: readonly string[]
  readonly modelCount: number
}

export interface CatalogStore {
  readonly stats: () => {
    readonly providers: number
    readonly models: number
    readonly arenaBytes: number
    readonly metadataBytes: number
  }
  readonly listProviders: () => readonly CatalogProviderSummary[]
  readonly getProvider: (providerId: string, recommended?: boolean) => Snapshot | undefined
  readonly getProviderModel: (providerId: string, modelId: string, recommended?: boolean) => Model.Info | undefined
  readonly destroy: () => void
}

function makeNativeCatalogStore(store: ReturnType<typeof native.openModelsFile>): CatalogStore {
  const defaultsCache = new Map<string, ProviderDefaults | null>()
  let subscriptionsCache: Record<string, string[]> | undefined

  const getDefaults = (providerId: string, prefer: boolean): ProviderDefaults | undefined => {
    const key = `${providerId}:${prefer}`
    if (defaultsCache.has(key)) return defaultsCache.get(key) ?? undefined
    const rawRoutes = store.getProviderRoutes(providerId)
    if (!rawRoutes) {
      defaultsCache.set(key, null)
      return undefined
    }
    const providerID = Provider.ID.make(rawRoutes.id)
    const unknown = new Set<string>()
    const peeked: RoutePeekModel[] = []
    for (const m of rawRoutes.models) {
      if (m.id && m.type && m.api) {
        peeked.push({ id: m.id, type: m.type, api: m.api, recommended_api: m.recommended_api })
      }
    }
    const defaults = resolveProviderDefaults(providerID, peeked, unknown, prefer)
    defaultsCache.set(key, defaults ?? null)
    return defaults
  }

  const getSubscriptions = () => {
    if (subscriptionsCache) return subscriptionsCache
    subscriptionsCache = {}
    for (const id of OPENAI_SUBSCRIPTIONS) {
      const subProvider = store.getProvider(id)
      const list = subProvider && Option.getOrUndefined(decodeSubscription({ models: subProvider.models }))
      if (!list) continue
      subscriptionsCache[id] = Object.values(list.models).flatMap((model) => [
        model.id,
        ...Object.keys(model.experimental?.modes ?? {}).map((mode) => `${model.id}-${mode}`),
      ])
    }
    return subscriptionsCache
  }

  return {
    stats: () => {
      const s = store.stats()
      return {
        providers: s.providers,
        models: s.models,
        arenaBytes: s.arena_bytes,
        metadataBytes: s.metadata_bytes,
      }
    },
    listProviders: () =>
      store
        .listProviders()
        .filter((p) => !OPENAI_SUBSCRIPTIONS.includes(p.id))
        .map((p) => ({
          id: p.id,
          name: p.name,
          environment: p.env,
          modelCount: p.model_count,
        })),
    getProvider: (providerId, recommended = false) => {
      if (OPENAI_SUBSCRIPTIONS.includes(providerId)) return undefined
      const raw = store.getProvider(providerId)
      if (!raw) return undefined
      const unknown = new Set<string>()
      const failed: { readonly model: string; readonly issue: unknown }[] = []
      const subs = raw.id === Provider.ID.openai ? getSubscriptions() : {}
      return normalizeProviderEntry(raw, subs, recommended, unknown, failed)
    },
    getProviderModel: (providerId, modelId, recommended = false) => {
      if (OPENAI_SUBSCRIPTIONS.includes(providerId)) return undefined
      const entry = store.getModel(providerId, modelId)
      if (!entry) return undefined
      const decoded = decodeModel(entry.model)
      if (Result.isFailure(decoded)) return undefined
      const model = decoded.success
      if (!TYPES.includes(model.type)) return undefined
      const providerID = Provider.ID.make(entry.provider.id)
      const prefer = recommended && providerID !== Provider.ID.googleVertex
      const unknown = new Set<string>()
      const target = route(providerID, model, unknown, prefer)
      if (!target) return undefined
      const defaults = getDefaults(entry.provider.id, prefer)
      if (!defaults) return undefined
      const expanded = expandModelEntries(providerID, defaults, { model, route: target })
      return expanded[0]
    },
    destroy: () => store.destroy(),
  }
}

function makeFallbackCatalogStore(snapshots: readonly Snapshot[]): CatalogStore {
  const byId = new Map(snapshots.map((snap) => [snap.info.id as string, snap]))
  let totalModels = 0
  for (const s of snapshots) totalModels += s.models.length
  return {
    stats: () => ({
      providers: snapshots.length,
      models: totalModels,
      arenaBytes: 0,
      metadataBytes: 0,
    }),
    listProviders: () =>
      snapshots.map((s) => ({
        id: s.info.id,
        name: s.info.name,
        environment: s.environment,
        modelCount: s.models.length,
      })),
    getProvider: (providerId) => byId.get(providerId),
    getProviderModel: (providerId, modelId) => byId.get(providerId)?.models.find((m) => m.id === modelId),
    destroy: () => {},
  }
}

/**
 * Opens a models.dev catalog JSON file backed by Rust's compact byte Arena/HashMap store when native FFI is enabled,
 * keeping multi-MB catalogs out of JS heap until `getProviderModel` or `getProvider` requests specific entries.
 */
export const openCatalogFile = (filePath: string) =>
  Effect.gen(function* () {
    if (native.available()) {
      const store = native.openModelsFile(filePath)
      if (!store.stats().is_v1) {
        return makeNativeCatalogStore(store)
      }
      store.destroy()
    }
    const snapshots = yield* decodeSnapshotFile(filePath)
    return makeFallbackCatalogStore(snapshots)
  })

/** Opens an in-memory models.dev catalog JSON string inside the Rust Arena store (with JS fallback). */
export const openCatalogJson = (json: string) =>
  Effect.gen(function* () {
    if (native.available()) {
      const store = native.openModelsJson(json)
      if (!store.stats().is_v1) {
        return makeNativeCatalogStore(store)
      }
      store.destroy()
    }
    const snapshots = yield* decodeSnapshot(json)
    return makeFallbackCatalogStore(snapshots)
  })

/** Resolves a single `Model.Info` on demand from an open `CatalogStore`. */
export function getProviderModel(
  store: CatalogStore,
  providerId: string,
  modelId: string,
  recommended = false,
): Model.Info | undefined {
  return store.getProviderModel(providerId, modelId, recommended)
}

// Bundled snapshot of the catalog at `catalogPath`, committed at
// packages/core/src/models-dev/snapshot.txt and refreshed via
// `bun run script/update-models-snapshot.ts`. Release builds bundle the live
// catalog in its place when it can be fetched. Decoded and normalized once per
// flag value per isolate: reading lazily from disk avoids pinning the multi-MB
// raw JSON text in JS module memory alongside the normalized snapshots.
function bundledSnapshotPath() {
  try {
    const candidate = path.join(path.dirname(fileURLToPath(import.meta.url)), "models-dev/snapshot.txt")
    return existsSync(candidate) ? candidate : undefined
  } catch {
    return undefined
  }
}

const bundledCache = new Map<boolean, readonly Snapshot[]>()
const bundledSnapshot = (recommended: boolean) =>
  Effect.suspend(() => {
    const cached = bundledCache.get(recommended)
    if (cached) return Effect.succeed(cached)
    const fromImport = () =>
      Effect.promise(() => import("./models-dev/snapshot.txt", { with: { type: "text" } })).pipe(
        Effect.flatMap((mod) => decodeSnapshot(mod.default, recommended)),
      )
    const filePath = bundledSnapshotPath()
    const load = filePath ? decodeSnapshotFile(filePath, recommended).pipe(Effect.catch(fromImport)) : fromImport()
    return load.pipe(Effect.tap((snapshot) => Effect.sync(() => bundledCache.set(recommended, snapshot))))
  })

// Versioned so an entry cached for another catalog query is never read: v1 was the v1 API, v2 had no realtime models,
// v3 no embedding or transcription models.
function cacheKey(source: string) {
  if (source === defaultSource) return "models-dev:v4:catalog"
  return `models-dev:v4:catalog:${Hash.fast(source)}`
}

export function bodyDigest(text: string) {
  return Hash.sha256(text)
}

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
      const userAgent = App.useragent(app)
      const key = cacheKey(source)
      const metaKey = `${key}:meta`
      const ttl = Duration.minutes(5)
      const lock = Semaphore.makeUnsafe(1)
      // Free the multi-MB rows cached under earlier keys.
      yield* Effect.forEach(
        ["models-dev:", "models-dev:v2:", "models-dev:v3:"].map((prefix) => key.replace("models-dev:v4:", prefix)),
        (old) => Effect.andThen(kv.remove(old), kv.remove(`${old}:meta`)),
        { discard: true },
      )

      const loadFromCache = Effect.fnUntraced(function* () {
        const value = yield* kv.get(key)
        const cached = Schema.decodeUnknownOption(Cache)(value)
        if (Option.isSome(cached))
          return {
            catalog: cached.value.body,
            updatedAt: cached.value.updatedAt,
            digest: cached.value.digest,
          }
        if (value === undefined) return
        yield* kv.remove(key)
        yield* kv.remove(metaKey)
      })

      const fetchPath = (path: string, etag?: string) =>
        HttpClientRequest.get(`${source}${path}`).pipe(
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

      const fetchApi = Effect.fn("ModelsDev.fetchApi")(function* (etag?: string) {
        return yield* fetchPath(catalogPath, etag).pipe(
          // A custom mirror may only serve the v1 catalog, which is converted when decoded.
          Effect.catchIf(
            (error) =>
              source !== defaultSource && HttpClientError.isHttpClientError(error) && error.response?.status === 404,
            () => fetchPath("/api.json", etag),
          ),
        )
      })

      const loadFromFile = options?.file
        ? fs.readJson(options.file).pipe(
            Effect.flatMap((input) => Schema.decodeUnknownEffect(Schema.Record(Schema.String, Schema.Unknown))(input)),
            Effect.orElseSucceed(() => undefined),
          )
        : Effect.undefined

      const writeMeta = (updatedAt: number, digest: string | undefined, etag: string | undefined) =>
        kv.set(metaKey, { updatedAt, ...(digest ? { digest } : {}), ...(etag ? { etag } : {}) })

      // Best-effort: a cache-write failure must never kill catalog
      // population. The payload has outgrown some KV backends' per-value
      // limits (Durable Object SQLite caps values at 2 MB and the catalog
      // passed it in Aug 2026); a boot without a cache hit just refetches.
      const writeCache = Effect.fn("ModelsDev.writeCache")(function* (
        text: string,
        etag: string | undefined,
        digest = bodyDigest(text),
      ) {
        const updatedAt = Date.now()
        yield* kv.set(key, { updatedAt, digest, body: text }).pipe(
          Effect.andThen(writeMeta(updatedAt, digest, etag)),
          Effect.catchCauseIf(
            (cause) => !Cause.hasInterruptsOnly(cause),
            (cause) => Effect.logWarning("Failed to cache models.dev catalog", { cause }),
          ),
        )
      })

      const fetchAndWrite = Effect.fn("ModelsDev.fetchAndWrite")(function* () {
        const response = yield* fetchApi()
        if (!response) return {}
        const catalog = yield* decodeCatalog(response.text)
        yield* writeCache(response.text, response.etag)
        return catalog
      })

      const populate = Effect.fn("ModelsDev.populate")(function* (recommended: boolean) {
        const fromFile = yield* loadFromFile
        if (fromFile) return yield* normalize(fromFile, recommended)
        const cached = options?.file ? undefined : yield* loadFromCache()
        if (cached) return yield* normalize(cached.catalog, recommended)
        // The bundled snapshot is the boot-time floor until the periodic fetch refreshes it.
        const bundled = options?.snapshot === false ? undefined : yield* bundledSnapshot(recommended)
        if (bundled) return bundled
        if (!fetch) return []
        const catalog = yield* lock.withPermit(
          Effect.gen(function* () {
            const stored = options?.file ? undefined : yield* loadFromCache()
            if (stored) return stored.catalog
            return yield* fetchAndWrite()
          }),
        )
        return yield* normalize(catalog, recommended)
      }, Effect.orDie)

      const caches = yield* Effect.forEach([false, true], (recommended) =>
        Effect.cachedInvalidateWithTTL(populate(recommended), Duration.infinity),
      )
      const get = (recommended = false) => caches[Number(recommended)][0]

      const refresh = Effect.fn("ModelsDev.refresh")(function* (force = false) {
        yield* lock
          .withPermit(
            Effect.gen(function* () {
              const stored = Option.getOrUndefined(
                Schema.decodeUnknownOption(CacheMeta)((yield* kv.get(metaKey)) ?? (yield* kv.get(key))),
              )
              if (!force && stored && Date.now() - stored.updatedAt < Duration.toMillis(ttl)) return
              const response = yield* fetchApi(force ? undefined : stored?.etag)
              const digest = response && bodyDigest(response.text)
              // models.dev rarely changes between polls; skip invalidation and
              // the Refreshed event for a byte-identical body so downstream
              // provider/model update listeners stay quiet.
              if (!force && stored && (!response || stored.digest === digest)) {
                yield* writeMeta(Date.now(), stored.digest, response?.etag ?? stored.etag)
                return
              }
              if (!response) return
              yield* decodeCatalog(response.text)
              yield* writeCache(response.text, response.etag, digest)
              yield* Effect.forEach(caches, ([, invalidate]) => invalidate, { discard: true })
              yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
            }),
          )
          .pipe(
            Effect.tapCause((cause) => Effect.logError("Failed to fetch models.dev", { cause: cause })),
            Effect.ignore,
          )
      })

      if (fetch && !process.argv.includes("--get-yargs-completions")) {
        // Schedule.spaced runs the effect once, then waits between completions.
        yield* Effect.forkScoped(refresh().pipe(Effect.repeat(Schedule.spaced(ttl)), Effect.ignore))
      }

      return Service.of({ get, refresh })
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

export * as ModelsDev from "./models-dev.js"

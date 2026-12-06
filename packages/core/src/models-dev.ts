import { Cause, Clock, Context, Duration, Effect, Layer, Option, Result, Schedule, Schema, Semaphore } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { MaxTokensField, MediaInput } from "@opencode/schema/model-compatibility"
import { ModelsDev } from "@opencode/schema/models-dev"
import { Money } from "@opencode/schema/money"
import { FreeformFormat } from "@opencode/schema/tool"
import { App } from "./app.js"
import { base64ToBytes, bytesToBase64 } from "@opencode/util/base64"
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
  ...AISDKNative.SAP_AI_CORE_PACKAGES.map(Provider.aisdk),
  "aisdk:watsonx-ai-provider",
])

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
    if (sources.length === 0) return []
    // v2 lists APIs per model, so the provider defaults are what most of its models use. A model that
    // builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
    const packaged = sources.filter((source) => source.route.package !== undefined)
    const packageName = mostCommon(packaged.map((source) => source.route.package))
    if (!packageName) return []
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
    return [
      {
        info,
        models,
        ...(voices.length > 0 ? { voices } : {}),
        environment: [...item.env],
        ...(providerID === Provider.ID.openai && Object.keys(subscriptions).length > 0 ? { subscriptions } : {}),
      },
    ]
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
  /** Base64-encoded gzipped JSON of normalized snapshots with `speeds = false`. */
  readonly base: string
  /** Base64-encoded gzipped JSON of providers that differ when `speeds = true`, or `""` if none differ. */
  readonly speeds: string
  readonly dateCosts: {
    readonly base: readonly DateCost[]
    readonly speeds: readonly DateCost[]
  }
  /** SHA-256 hex digest of the normalized payload (independent of unused raw fields and gzip headers). */
  readonly digest?: string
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

const Catalog = Schema.Record(Schema.String, Schema.Unknown)
const CatalogJson = Schema.fromJsonString(Catalog)
const decodeCatalog = (text: string) => Schema.decodeUnknownEffect(CatalogJson)(text)
const CacheMeta = Schema.Struct({
  updatedAt: Schema.Number,
  digest: Schema.optional(Schema.String),
  etag: Schema.optional(Schema.String),
  version: Schema.optional(Schema.String),
})
const CompiledDateCost = Schema.Struct({
  providerID: Schema.String,
  modelID: Schema.String,
  cases: Schema.Array(
    Schema.Struct({
      date: Schema.optional(DateCondition),
      cost: Schema.Unknown,
    }),
  ),
})
const CompiledSnapshotSchema = Schema.Struct({
  base: Schema.String,
  speeds: Schema.String,
  dateCosts: Schema.Struct({
    base: Schema.Array(CompiledDateCost),
    speeds: Schema.Array(CompiledDateCost),
  }),
  digest: Schema.optional(Schema.String),
})
const CompiledCache = Schema.Struct({
  ...CacheMeta.fields,
  version: Schema.String,
  compiled: CompiledSnapshotSchema,
})
const LegacyCache = Schema.Struct({ ...CacheMeta.fields, body: CatalogJson })
const defaultSource = "https://models.opencode.ai"

// The experimental v2 API, limited to the model types opencode keeps, with the hidden OpenAI subscription lists included.
export const catalogPath = `/experimental/v2.0/api.json?type=${TYPES.join(",")}&include=${OPENAI_SUBSCRIPTIONS.join(",")}`

export const decodeSnapshot = (text: string, speeds = false) =>
  decodeCatalog(text).pipe(Effect.flatMap((catalog) => normalize(catalog, speeds)))

export const decodeSnapshotForCompile = (text: string, speeds = false) =>
  decodeCatalog(text).pipe(
    Effect.flatMap((catalog) => {
      const dateCosts: DateCost[] = []
      return normalize(catalog, speeds, dateCosts).pipe(Effect.map((snapshots) => ({ snapshots, dateCosts })))
    }),
  )

const textEncoder = new TextEncoder()
const textDecoder = new TextDecoder()

async function gzipString(json: string): Promise<string> {
  const bytes = textEncoder.encode(json)
  if (typeof Bun !== "undefined") return bytesToBase64(Bun.gzipSync(bytes))
  const stream = new Blob([bytes]).stream().pipeThrough(new CompressionStream("gzip"))
  return bytesToBase64(new Uint8Array(await new Response(stream).arrayBuffer()))
}

async function gunzipJson(input: string): Promise<unknown> {
  const bytes = base64ToBytes(input)
  if (typeof Bun !== "undefined") return JSON.parse(textDecoder.decode(Bun.gunzipSync(bytes)))
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"))
  return new Response(stream).json()
}

export const compiledDigest = (baseJson: string, speedsJson: string, dateCosts: CompiledSnapshot["dateCosts"]) =>
  Hash.sha256(`${baseJson}\n${speedsJson}\n${JSON.stringify(dateCosts)}`)

type NormalizedResult = {
  readonly base: readonly Snapshot[]
  readonly withSpeeds: readonly Snapshot[]
  readonly baseJson: string
  readonly speedsJson: string
  readonly dateCosts: CompiledSnapshot["dateCosts"]
  readonly digest: string
}

const normalizeForCompile = Effect.fnUntraced(function* (catalog: Record<string, unknown>) {
  const baseDateCosts: DateCost[] = []
  const speedsDateCosts: DateCost[] = []
  const [baseSnapshots, withSpeedsSnapshots] = yield* Effect.all([
    normalize(catalog, false, baseDateCosts),
    normalize(catalog, true, speedsDateCosts),
  ])
  const baseByID = new Map(baseSnapshots.map((snapshot) => [snapshot.info.id, JSON.stringify(snapshot)]))
  const speedDiff = withSpeedsSnapshots.filter(
    (snapshot) => baseByID.get(snapshot.info.id) !== JSON.stringify(snapshot),
  )
  const baseJson = JSON.stringify(baseSnapshots)
  const speedsJson = speedDiff.length > 0 ? JSON.stringify(speedDiff) : ""
  const dateCosts = { base: baseDateCosts, speeds: speedsDateCosts }
  return {
    base: baseSnapshots,
    withSpeeds: withSpeedsSnapshots,
    baseJson,
    speedsJson,
    dateCosts,
    digest: compiledDigest(baseJson, speedsJson, dateCosts),
  } satisfies NormalizedResult
})

function snapshotsFromNormalized(result: NormalizedResult, speeds: boolean, today = utcDay()) {
  return applyDateCosts(speeds ? result.withSpeeds : result.base, result.dateCosts[speeds ? "speeds" : "base"], today)
}

function applyDateCosts(snapshots: readonly Snapshot[], overrides: readonly DateCost[], today: string) {
  if (overrides.length === 0) return snapshots
  const byProvider = new Map<string, Map<string, Model.Info["cost"]>>()
  for (const override of overrides) {
    const matched = override.cases.find((item) => !item.date || matchesDate(item.date, today))
    if (!matched) continue
    const models = byProvider.get(override.providerID) ?? new Map<string, Model.Info["cost"]>()
    models.set(override.modelID, matched.cost)
    byProvider.set(override.providerID, models)
  }
  return snapshots.map((snapshot) => {
    const models = byProvider.get(snapshot.info.id)
    if (!models) return snapshot
    return {
      ...snapshot,
      models: snapshot.models.map((model) => {
        const updated = models.get(model.id)
        return updated ? { ...model, cost: updated } : model
      }),
    }
  })
}

export const decodeCompiledSnapshot = (compiled: CompiledSnapshot, speeds = false, today = utcDay()) =>
  Effect.promise(async () => {
    const [base, diff] =
      speeds && compiled.speeds
        ? await Promise.all([gunzipJson(compiled.base), gunzipJson(compiled.speeds)])
        : [await gunzipJson(compiled.base), undefined]
    if (!Array.isArray(base)) throw new Error("Invalid compiled models.dev snapshot")
    const baseSnapshots = base as readonly Snapshot[]
    if (!speeds || !diff) return applyDateCosts(baseSnapshots, compiled.dateCosts[speeds ? "speeds" : "base"], today)
    if (!Array.isArray(diff)) throw new Error("Invalid compiled models.dev speeds diff")
    const diffSnapshots = diff as readonly Snapshot[]
    const overrides = new Map(diffSnapshots.map((snapshot) => [snapshot.info.id, snapshot]))
    const seen = new Set(baseSnapshots.map((snapshot) => snapshot.info.id))
    const merged = [
      ...baseSnapshots.map((snapshot) => overrides.get(snapshot.info.id) ?? snapshot),
      ...diffSnapshots.filter((snapshot) => !seen.has(snapshot.info.id)),
    ]
    return applyDateCosts(merged, compiled.dateCosts.speeds, today)
  })

// Bundled snapshot of the catalog at `catalogPath`, committed at
// packages/core/src/models-dev/snapshot.txt and refreshed via
// `bun run script/update-models-snapshot.ts`. Production builds pre-normalize
// and gzip it into `models-dev/bundled.ts`, while dev and tests decode the raw
// snapshot directly. Cached once per flag value per isolate (invalidated on UTC
// day rollover for date-scoped promo prices) because one isolate can host many
// runtimes (Cloudflare colocates Durable Object instances).
const bundledCache: {
  day?: string
  rawDigest?: string
  compiledDigest?: string
  readonly values: Map<boolean, readonly Snapshot[]>
} = {
  values: new Map(),
}
const bundledRawDigest = () => {
  if (typeof bundled !== "string") return undefined
  bundledCache.rawDigest ??= bodyDigest(bundled)
  return bundledCache.rawDigest
}
const bundledCompiledDigest = () =>
  Effect.suspend(() => {
    if (typeof bundled !== "string") return Effect.succeed(bundled.digest)
    if (bundledCache.compiledDigest) return Effect.succeed(bundledCache.compiledDigest)
    return decodeCatalog(bundled).pipe(
      Effect.flatMap(normalizeForCompile),
      Effect.map((result) => {
        bundledCache.compiledDigest = result.digest
        return result.digest
      }),
      Effect.orElseSucceed(() => undefined),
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
// v3 no embedding or transcription models.
const cacheKey = (source: string) =>
  source === defaultSource ? "models-dev:v4:catalog" : `models-dev:v4:catalog:${Hash.fast(source)}`

export const bodyDigest = (text: string) => Hash.sha256(text)

const metaEntry = (updatedAt: number, digest?: string, etag?: string, version?: string): typeof CacheMeta.Type => ({
  updatedAt,
  ...(digest ? { digest } : {}),
  ...(etag ? { etag } : {}),
  ...(version ? { version } : {}),
})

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
      const useKV = !options?.file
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

      // Hand a refreshed catalog straight to populate() without rereading KV, and
      // keep working when KV rejects the payload (e.g. DO SQLite row limits).
      // `populated` resets each refresh so retired flag slots don't retain `pending`.
      const populated = new Set<boolean>()
      const memory: {
        pending?: { normalized: NormalizedResult; remaining: Set<boolean> }
        meta?: typeof CacheMeta.Type
      } = {}

      const loadFromCache = Effect.fnUntraced(function* (speeds: boolean) {
        if (!useKV) return
        const value = yield* kv.get(key)
        if (value === undefined) return
        const compiled = Schema.decodeUnknownOption(CompiledCache)(value)
        if (Option.isSome(compiled)) {
          if (compiled.value.version !== app.version) {
            yield* kv.remove(key)
            yield* kv.remove(metaKey)
            return
          }
          const decoded = yield* decodeCompiledSnapshot(compiled.value.compiled as CompiledSnapshot, speeds).pipe(
            Effect.catchCauseIf(
              (cause) => !Cause.hasInterruptsOnly(cause),
              () => Effect.undefined,
            ),
          )
          if (decoded) return decoded
          yield* kv.remove(key)
          yield* kv.remove(metaKey)
          return
        }
        const legacy = Schema.decodeUnknownOption(LegacyCache)(value)
        if (Option.isSome(legacy)) return yield* normalize(legacy.value.body, speeds)
        yield* kv.remove(key)
        yield* kv.remove(metaKey)
      })

      const fetchApi = Effect.fn("ModelsDev.fetchApi")(function* (etag?: string) {
        const request = (path: string) =>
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
        return yield* request(catalogPath).pipe(
          // A custom mirror may only serve the v1 catalog, which is converted when decoded.
          Effect.catchIf(
            (error) =>
              source !== defaultSource && HttpClientError.isHttpClientError(error) && error.response?.status === 404,
            () => request("/api.json"),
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

      // Best-effort: a cache-write failure must never kill catalog population
      // (Durable Object SQLite caps values below the full catalog size); a boot
      // without a cache hit just refetches.
      const writeCache = Effect.fn("ModelsDev.writeCache")(function* (
        catalog: Record<string, unknown>,
        text: string,
        etag: string | undefined,
        digest = bodyDigest(text),
      ) {
        const entry = metaEntry(yield* Clock.currentTimeMillis, digest, etag, app.version)
        const skipBundled = () =>
          tryKV(
            "Failed to cache models.dev metadata",
            kv.remove(key).pipe(Effect.andThen(kv.set(metaKey, entry))),
          ).pipe(
            Effect.tap((ok) =>
              Effect.sync(() => {
                memory.meta = ok ? undefined : entry
              }),
            ),
          )
        if (options?.snapshot !== false && digest === bundledRawDigest()) {
          yield* skipBundled()
          return undefined
        }
        const result = yield* normalizeForCompile(catalog)
        if (options?.snapshot !== false && result.digest === (yield* bundledCompiledDigest())) {
          yield* skipBundled()
          return result
        }
        const [base, speeds] = yield* Effect.promise(() =>
          Promise.all([
            gzipString(result.baseJson),
            result.speedsJson ? gzipString(result.speedsJson) : Promise.resolve(""),
          ]),
        )
        const compiled: CompiledSnapshot = {
          base,
          speeds,
          dateCosts: result.dateCosts,
          digest: result.digest,
        }
        const ok = yield* tryKV(
          "Failed to cache models.dev catalog",
          kv
            .set(key, { updatedAt: entry.updatedAt, digest, version: app.version, compiled })
            .pipe(Effect.andThen(kv.set(metaKey, entry))),
        )
        memory.meta = ok ? undefined : entry
        return result
      })

      const populate = Effect.fn("ModelsDev.populate")(function* (speeds: boolean) {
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
          return snapshotsFromNormalized(pending.normalized, speeds)
        }
        const cached = yield* loadFromCache(speeds)
        if (cached) return cached
        const bundled = options?.snapshot === false ? undefined : yield* bundledSnapshot(speeds)
        if (bundled) return bundled
        if (!fetch) return []
        return yield* lock.withPermit(
          Effect.gen(function* () {
            if (useKV && memory.pending) return snapshotsFromNormalized(memory.pending.normalized, speeds)
            const stored = yield* loadFromCache(speeds)
            if (stored) return stored
            const response = yield* fetchApi()
            if (!response) return []
            const decoded = yield* decodeCatalog(response.text)
            if (Object.keys(decoded).length === 0) return []
            const normalized = yield* writeCache(decoded, response.text, response.etag)
            if (normalized) return snapshotsFromNormalized(normalized, speeds)
            return yield* normalize(decoded, speeds)
          }),
        )
      }, Effect.orDie)

      const caches = yield* Effect.forEach([false, true], (speeds) =>
        Effect.cachedInvalidateWithTTL(populate(speeds), Duration.infinity),
      )
      const get = (speeds = false) => caches[Number(speeds)][0]

      const refresh = Effect.fn("ModelsDev.refresh")(function* (force = false) {
        yield* lock
          .withPermit(
            Effect.gen(function* () {
              const rawStored =
                memory.meta ??
                Option.getOrUndefined(
                  Schema.decodeUnknownOption(CacheMeta)((yield* kv.get(metaKey)) ?? (yield* kv.get(key))),
                )
              // A compiled cache entry stamped by a different app version must be re-fetched and re-normalized.
              const stored =
                rawStored && (rawStored.version === undefined || rawStored.version === app.version)
                  ? rawStored
                  : undefined
              if (!force && stored && (yield* Clock.currentTimeMillis) - stored.updatedAt < Duration.toMillis(ttl))
                return
              // Only revalidate with ETag when a digest backs the cached body, so a 304 can't preserve an empty cache.
              const response = yield* fetchApi(!force && stored?.digest ? stored.etag : undefined)
              const digest = response && bodyDigest(response.text)
              // Skip invalidation and Refreshed for a byte-identical or 304 response.
              if (!force && stored && (!response || stored.digest === digest)) {
                memory.pending = undefined
                const entry = metaEntry(
                  yield* Clock.currentTimeMillis,
                  stored.digest,
                  response?.etag ?? stored.etag,
                  stored.version,
                )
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
              const normalized = yield* writeCache(catalog, response.text, response.etag, digest)
              memory.pending = normalized ? { normalized, remaining: new Set(populated) } : undefined
              populated.clear()
              yield* Effect.forEach(caches, ([, invalidate]) => invalidate, { discard: true })
              yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
            }),
          )
          .pipe(
            Effect.tapCause((cause) => Effect.logError("Failed to fetch models.dev", { cause })),
            Effect.ignore,
          )
      })

      if (fetch && !process.argv.includes("--get-yargs-completions"))
        yield* Effect.forkScoped(refresh().pipe(Effect.repeat(Schedule.spaced(ttl)), Effect.ignore))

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

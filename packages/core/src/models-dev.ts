import { Cause, Clock, Context, Duration, Effect, Layer, Option, Result, Schedule, Schema, Semaphore } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { MaxTokensField, MediaInput, ToolUpdate } from "@opencode/schema/model-compatibility"
import { ModelsDev } from "@opencode/schema/models-dev"
import { Money } from "@opencode/schema/money"
import { FreeformFormat } from "@opencode/schema/tool"
import { App } from "./app.js"
import { bytesToBase64 } from "@opencode/util/base64"
import { Hash } from "@opencode/util/hash"
import { FSUtil } from "@opencode/util/fs-util"
import { Bus } from "./bus.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { Model } from "./model.js"
import { AISDKNative } from "./aisdk-native.js"
import { Provider } from "./provider.js"
import { ProviderPackages } from "./provider-packages.js"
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

const SourceReasoning = ConfigProvider.Reasoning.mapMembers(
  ([off, on]) => [off, on.mapFields((fields) => ({ ...fields, default: Schema.optional(Schema.Unknown) }))] as const,
)

// API entries and modes are lists models.dev keeps adding to, so each is decoded on its own and an
// entry this version doesn't understand is skipped instead of failing the model.
const SourceApi = Schema.Struct({
  base_url: Schema.optional(Schema.String),
  path: Schema.optional(Schema.String),
  capabilities: Schema.optional(
    Schema.Struct({
      // Format names this version doesn't know are skipped when the route is built.
      tools: Schema.optional(
        Schema.Struct({
          freeform: Schema.optional(Schema.Array(Schema.String)),
          // Unknown strings and legacy boolean forms are ignored when building the route.
          updates: Schema.optional(Schema.Unknown),
        }),
      ),
      reasoning: Schema.optional(SourceReasoning),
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

type SourceApi = typeof SourceApi.Type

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
    reasoning: SourceReasoning,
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
const TYPES: readonly string[] = [
  "chat",
  "decision",
  "image",
  "video",
  "realtime",
  "embedding",
  "transcription",
  "speech",
]

const ContextCondition = Schema.Struct({ gt: Schema.optional(Schema.Finite), gte: Schema.optional(Schema.Finite) })
const decodeModel = Schema.decodeUnknownResult(SourceModel)
const decodeApi = Schema.decodeUnknownOption(SourceApi)
const decodeMode = Schema.decodeUnknownOption(SourceMode)
const decodeProvider = Schema.decodeUnknownOption(SourceProvider)
const decodeContext = Schema.decodeUnknownOption(ContextCondition)
const decodeMaxTokensField = Schema.decodeUnknownOption(MaxTokensField)
const decodeMediaInput = Schema.decodeUnknownOption(MediaInput)
const knownFreeformFormat = Schema.is(FreeformFormat)
const knownToolUpdate = Schema.is(ToolUpdate)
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
  /**
   * The models when service tiers are offered as speeds of a model ("gpt-5.5-fast" marked as a speed of "gpt-5.5"),
   * when that differs from `models`. Read through `get(true)`.
   */
  readonly speeds?: readonly Model.Info[]
  readonly voices?: readonly VoiceModel[]
  readonly environment: readonly string[]
  /** On `openai` only: models and modes for each ChatGPT subscription sign-in. */
  readonly subscriptions?: Readonly<Record<string, readonly SubscriptionModel[]>>
}

type SubscriptionModel = {
  readonly id: string
  readonly modalities?: Pick<Model.Capabilities, "input" | "output">
}

// Temporary stopgap until the official v2 models.dev API, which returns these by default: the ChatGPT subscription
// sign-ins (Codex, Sign in with ChatGPT) serve a subset of OpenAI's models. models.dev lists each as a provider it hides
// unless asked for. They never become providers here: their models are attached to `openai`, for that sign-in's
// plugin to read (see plugin/provider/openai-subscription-models.ts).
const OPENAI_SUBSCRIPTIONS = ["openai-codex", "openai-chatgpt"]
const Subscription = Schema.Struct({
  models: Schema.Record(
    Schema.String,
    Schema.Struct({
      id: Schema.String,
      modalities: Schema.optional(Schema.Unknown),
      experimental: SourceModel.fields.experimental,
    }),
  ),
})
const decodeSubscription = Schema.decodeUnknownOption(Subscription)
const decodeModalities = Schema.decodeUnknownOption(SourceModel.fields.modalities)

type Route = {
  readonly protocol: string
  readonly reasoning?: typeof SourceReasoning.Type
  /** Unset for a realtime model: a voice session starts through its API, not a package. */
  readonly package?: string
  readonly freeform?: Model.Capabilities["freeform"]
  readonly baseURL?: string
  readonly path?: string
  readonly compatibility?: Model.Compatibility
}

// These packages build their URL from provider settings (region, resource, account, project…), which
// only happens when no baseURL is set. The catalog's URL for them is a template or SDK default.
const INTERACTIONS_IMAGE_PACKAGES = new Set([
  "@opencode/ai/providers/google/interactions-images",
  "@opencode/ai/providers/google-vertex/interactions-images",
])

const BUILDS_OWN_URL = new Set([
  "@opencode/ai/providers/amazon-bedrock",
  "@opencode/ai/providers/azure/chat",
  "@opencode/ai/providers/azure/decisions",
  "@opencode/ai/providers/azure/images",
  "@opencode/ai/providers/azure/messages",
  "@opencode/ai/providers/azure/responses",
  "@opencode/ai/providers/cloudflare-ai-gateway",
  "@opencode/ai/providers/cloudflare-ai-gateway/decisions",
  "@opencode/ai/providers/cloudflare-workers-ai",
  "@opencode/ai/providers/cloudflare-workers-ai/decisions",
  "@opencode/ai/providers/cloudflare-workers-ai/images",
  "@opencode/ai/providers/google-vertex/decisions",
  "@opencode/ai/providers/google-vertex/gemini",
  "@opencode/ai/providers/google-vertex/images",
  "@opencode/ai/providers/google-vertex/interactions-images",
  "@opencode/ai/providers/google-vertex/messages",
  ...AISDKNative.SAP_AI_CORE_PACKAGES.map(Provider.aisdk),
  "aisdk:watsonx-ai-provider",
])

const normalize = Effect.fnUntraced(function* (catalog: Record<string, unknown>, dateCosts?: DateCost[]) {
  const failed: { readonly model: string; readonly issue: unknown }[] = []
  const unknown = new Set<string>()
  const today = utcDay()
  const source = isV1(catalog) ? toV2(catalog) : catalog
  const subscriptions = Object.fromEntries(
    OPENAI_SUBSCRIPTIONS.flatMap((id) => {
      const list = Option.getOrUndefined(decodeSubscription(source[id]))
      if (!list) return []
      const models = Object.values(list.models).flatMap((model) => {
        const values = Option.getOrUndefined(decodeModalities(model.modalities))
        const modalities = values && modelModalities(values)
        return [
          { id: model.id, modalities },
          ...Object.keys(model.experimental?.modes ?? {}).map((mode) => ({ id: `${model.id}-${mode}`, modalities })),
        ]
      })
      return [[id, models]]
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
    // v2 lists APIs per model, so the provider defaults come from its chat models when it has any
    // (falling back to all packaged models otherwise), and its baseURL is paired with that package.
    // A model that builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
    const packaged = sources.filter(
      (source): source is typeof source & { readonly route: { readonly package: string } } =>
        source.route.package !== undefined,
    )
    const allHaveURL = packaged.every((source) => source.route.baseURL !== undefined)
    const chat = packaged.filter((source) => source.model.type === "chat")
    const candidates = chat.length > 0 ? chat : packaged
    const packageName = ProviderPackages.mostCommon(
      candidates.map((source) => source.route.package),
      (a, b) => ProviderPackages.comparePackage(providerID, a, b, allHaveURL ? undefined : BUILDS_OWN_URL),
    )
    if (!packageName) return []
    const baseURL = allHaveURL
      ? ProviderPackages.mostCommon(
          candidates.flatMap((source) =>
            source.route.package === packageName && source.route.baseURL !== undefined ? [source.route.baseURL] : [],
          ),
        )
      : undefined
    const info = {
      id: providerID,
      name: item.name,
      activation: "auto",
      package: packageName,
      ...(baseURL ? { settings: { baseURL } } : {}),
    } satisfies Provider.Info
    const ids = new Set(sources.map((source) => source.model.id))
    let needsSpeeds = false
    const build = (speeds: boolean) =>
      sources.flatMap((source) => {
        const baseCost = cost(source.model.cost)
        const id = Model.ID.make(source.model.id)
        // The base model's dated cases are added once, with the first list: the speeds list has the same base models.
        const promotion =
          speeds && dateCosts ? undefined : basePromotion(providerID, id, source.model, baseCost, today, dateCosts)
        const base = modelInfo(providerID, { packageName, baseURL }, id, source, { cost: baseCost, promotion })
        if (source.route.package === undefined) return [base]
        const variants = base.variants
        const modes = entries(source.model.experimental?.modes, decodeMode)
        // Each service tier is a model of its own ("gpt-5.5-fast"), marked as a speed of this one. Only the request
        // code of an @opencode/ai package knows where a tier goes in the request.
        const supported = Provider.isAISDK(source.route.package) ? undefined : source.model.capabilities.service_tier
        // Even non-tier modes can contribute dated prices on the second pass.
        if (modes.length || supported?.length) needsSpeeds = true
        const tiers = speeds && supported ? [...supported].sort((a, b) => tierRank(a) - tierRank(b)) : []
        const speed = (name: string, tier: string) => ({
          name: `${source.model.name} ${name.charAt(0).toUpperCase()}${name.slice(1)}`,
          variants,
          ...(speeds ? { speed: { base: id, id: name, faster: !SLOWER.has(tier) } } : {}),
        })
        return [
          base,
          ...tiers.flatMap((tier) => {
            // A mode the catalog already lists for the tier keeps its ID ("oci-priority"), so saved IDs still work.
            // Otherwise "priority" is named for what people know it as: fast.
            const [key, mode] = modes.find(([key, options]) => (options.service_tier ?? key) === tier) ?? []
            const name = key ?? (tier === "priority" && !tiers.includes("fast") ? "fast" : tier)
            const speedID = Model.ID.make(`${source.model.id}-${name}`)
            if (ids.has(speedID)) return []
            return [
              modelInfo(providerID, { packageName, baseURL }, speedID, source, {
                ...speed(name, tier),
                ...modeCost(providerID, speedID, source.model, baseCost, tier, { cost: mode?.cost }, today, dateCosts),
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
                ...modeCost(providerID, modeID, source.model, baseCost, mode, options, today, dateCosts),
                request: options,
              })
            }),
        ]
      })
    const models = build(false)
    const speeds = needsSpeeds ? build(true) : undefined
    return [
      {
        info,
        models,
        // Only providers with a model served at other speeds carry the second list.
        ...(speeds?.some((model) => model.experimental?.speed) ? { speeds } : {}),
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
  // A transcription model prefers its `transcriptions` API's entrypoint (`providers/<P>/transcriptions`). Without one,
  // a `chat-completions` entrypoint serves it through the language-model path; other protocols are skipped.
  if (model.type === "transcription") {
    const [, api, opencodeai] =
      apis.find(([protocol, , opencodeai]) => protocol === "transcriptions" && opencodeai) ?? []
    if (api && opencodeai)
      return {
        protocol: "transcriptions",
        package: opencodeai,
        ...(api.base_url ? { baseURL: api.base_url } : {}),
        ...(BUILDS_OWN_URL.has(opencodeai) || !api.path ? {} : { path: api.path }),
      }
    const [, chatApi, chatOpencodeai] =
      apis.find(([protocol, , opencodeai]) => protocol === "chat-completions" && opencodeai) ?? []
    if (!chatApi || !chatOpencodeai) return undefined
    const compatibility = routeCompatibility(chatApi)
    return {
      protocol: "chat-completions",
      package: chatOpencodeai,
      ...(BUILDS_OWN_URL.has(chatOpencodeai) || !chatApi.base_url ? {} : { baseURL: chatApi.base_url }),
      ...(BUILDS_OWN_URL.has(chatOpencodeai) || !chatApi.path ? {} : { path: chatApi.path }),
      ...(compatibility ? { compatibility } : {}),
    }
  }
  // An entrypoint is named for its type's plural, but speech is its own plural (`providers/<P>/speech`).
  const suffix = model.type === "speech" ? "/speech" : `/${model.type}s`
  const eligible = ([, entry, opencodeai]: (typeof apis)[number]) =>
    model.type === "chat"
      ? opencodeai || entry.sdk?.aisdk
      : opencodeai?.endsWith(suffix) ||
        (model.type === "image" && opencodeai !== undefined && INTERACTIONS_IMAGE_PACKAGES.has(opencodeai))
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
  const compatibility = routeCompatibility(api)
  return {
    protocol,
    reasoning: api.capabilities?.reasoning,
    package: packageName,
    freeform: api.capabilities?.tools?.freeform?.filter(knownFreeformFormat),
    // An empty base_url is how models.dev says it has no URL for the API.
    ...(BUILDS_OWN_URL.has(packageName) || !api.base_url ? {} : { baseURL: api.base_url }),
    ...(BUILDS_OWN_URL.has(packageName) || !api.path ? {} : { path: api.path }),
    ...(compatibility ? { compatibility } : {}),
  }
}

function routeCompatibility(api: SourceApi): Route["compatibility"] {
  const maxTokensField = Option.getOrUndefined(decodeMaxTokensField(api.compatibility?.max_tokens_field))
  const mediaInput = Option.getOrUndefined(decodeMediaInput(api.compatibility?.media_input))
  const rawToolUpdates = api.capabilities?.tools?.updates
  const supportsToolUpdates = Array.isArray(rawToolUpdates) ? [...new Set(rawToolUpdates.filter(knownToolUpdate))] : []
  const compatibility = {
    ...(api.compatibility?.reasoning_field ? { reasoningField: api.compatibility.reasoning_field } : {}),
    ...(maxTokensField ? { maxTokensField } : {}),
    ...(mediaInput ? { mediaInput } : {}),
    // Only a tested yes on this API turns one on. Unset or false keeps the protocol's own model-ID detection, and a
    // model-wide flag isn't read: it can describe another API, such as Chat Completions developer messages.
    ...(api.capabilities?.effort_updates === true ? { supportsEffortUpdates: true } : {}),
    ...(api.capabilities?.system_updates === true ? { supportsSystemUpdates: true } : {}),
    ...(supportsToolUpdates.length > 0 ? { supportsToolUpdates } : {}),
  }
  return Object.keys(compatibility).length > 0 ? compatibility : undefined
}

// Newer catalogs may name @opencode/ai entrypoints that older builds don't ship, so those count as no package.
function loadable(opencodeai: string | undefined, unknown: Set<string>) {
  const name = Provider.packageName(opencodeai)
  if (!name?.startsWith("@opencode/ai/") || Provider.builtinPackages.has(name)) return opencodeai
  unknown.add(name)
  return undefined
}

function released(date: string) {
  const time = Date.parse(date)
  return Number.isFinite(time) ? time : 0
}

const COMPATIBLE = new Set(["@opencode/ai/providers/openai-compatible", "@opencode/ai/providers/anthropic-compatible"])

const zero = Money.USDPerMillionTokens.zero

// Only per-token text prices are kept: per-image, per-second and similar prices have
// no place in opencode's cost yet, so models without them stay unpriced. Context
// overrides become tiers; other conditions (service tier, time of day…) are left out.
function cost(input: SourceCost | undefined): Model.Info["cost"] {
  const text = perTokenText(input)
  if (!text) return []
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
): Priced {
  const [baseDefault, ...baseTiers] = base
  if (mode.cost) {
    const first = cost(mode.cost)[0]
    return { cost: first ? [first, ...baseTiers] : [] }
  }
  if (!baseDefault) return { cost: base }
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
  const priced = withPromotions(cases)
  if (dated && dateCosts) {
    dateCosts.push({ providerID, modelID, cases: priced })
    // Deterministic placeholder in compiled snapshots; runtime applies dateCosts for the current UTC day.
    return { cost: fallback }
  }
  const now = priced.find((item) => !item.date || matchesDate(item.date, today))

  return { cost: now?.cost ?? fallback, promotion: now?.promotion }
}

type Priced = { readonly cost: Model.Info["cost"]; readonly promotion?: Model.Promotion }
type DateCase = { readonly date?: DateRange; readonly cost: Model.Info["cost"]; readonly promotion?: Model.Promotion }

// A price for a while that is below the price on the day it ends is a promotion: what it costs against that price,
// until that day.
function withPromotions(cases: readonly DateCase[]): DateCase[] {
  const price = (item: DateCase | undefined) => item?.cost[0]?.input

  return cases.map((item) => {
    const until = item.date?.lt ?? (item.date?.lte && nextDay(item.date.lte))
    const now = price(item)
    const after = until && price(cases.find((other) => !other.date || matchesDate(other.date, until)))

    if (!until || now === undefined || !after || now >= after) return item

    return { ...item, promotion: { factor: Math.round((now / after) * 100) / 100, until } }
  })
}

// models.dev dates are unvalidated strings: one that isn't a day, or whose next day is past the last Date, has none.
const nextDay = (day: string) => {
  const next = new Date(Date.parse(`${day}T00:00:00Z`) + 86_400_000)
  return Number.isNaN(next.getTime()) ? undefined : next.toISOString().slice(0, 10)
}

// A model's own price for a while ("half price until December"). Its price here stays the base price, as it always
// has; the promotion says what models.dev charges against it, and until when.
function basePromotion(
  providerID: Provider.ID,
  modelID: Model.ID,
  model: SourceModel,
  base: Model.Info["cost"],
  today: string,
  dateCosts?: DateCost[],
) {
  const cases = (model.cost?.multipliers ?? []).flatMap((multiplier) => {
    if (Object.keys(multiplier.when).length !== 1 || multiplier.when.date === undefined) return []
    const date = Option.getOrUndefined(decodeDate(multiplier.when.date))

    return date ? [{ date, cost: scaleModeCost(base, multiplier.factor) }] : []
  })
  if (cases.length === 0) return undefined
  const priced = withPromotions([...cases, { cost: base }]).map((item) => ({ ...item, cost: base }))
  if (dateCosts) {
    dateCosts.push({ providerID, modelID, cases: priced })

    return undefined
  }

  return priced.find((item) => !item.date || matchesDate(item.date, today))?.promotion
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
  // Non-token prices are left unpriced, so keep the base entry as is.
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

const DateCostSchema = Schema.Struct({
  providerID: Schema.String,
  modelID: Schema.String,
  cases: Schema.Array(
    Schema.Struct({
      date: Schema.optional(DateCondition),
      cost: Schema.Array(Model.Cost),
      promotion: Schema.optional(Model.Promotion),
    }),
  ),
})
export type DateCost = typeof DateCostSchema.Type

export type CompiledSnapshot = {
  /** Base64-encoded gzipped JSON of normalized snapshots. */
  readonly base: string
  readonly dateCosts: readonly DateCost[]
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

function modelModalities(values: SourceModel["modalities"]) {
  return { input: [...new Set(values.input.map(modality))], output: [...new Set(values.output.map(modality))] }
}

const isEffortDefault = Schema.is(
  Schema.Union([
    Schema.Struct({ type: Schema.Literal("effort"), value: Schema.String }),
    Schema.Struct({ type: Schema.Literal("toggle"), value: Schema.Boolean }),
  ]),
)

// A catalog can declare a default our selected API doesn't expose. Only advertise a selectable variant.
function defaultVariant(reasoning: SourceModel["capabilities"]["reasoning"], variants: Model.Info["variants"]) {
  if (!reasoning.supported || !isEffortDefault(reasoning.default)) return
  const value = reasoning.default.value
  const id = typeof value === "string" ? value : value ? "thinking" : "none"
  return variants.find((variant) => variant.id === id)?.id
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
    readonly promotion?: Model.Promotion
  } = {},
): Model.Info {
  const model = source.model
  // Per model, so it never merges into a model that overrides to a different package. Compatible
  // packages are told the real host, so requests and saved provider state carry its ID.
  const settings = {
    ...(source.route.baseURL !== undefined && source.route.baseURL !== provider.baseURL
      ? { baseURL: source.route.baseURL }
      : {}),
    ...(source.route.path !== undefined ? { path: source.route.path } : {}),
    ...(source.route.package && COMPATIBLE.has(source.route.package) ? { provider: providerID } : {}),
    ...input.request?.settings,
  }
  const info: Model.Info = {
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
      ...modelModalities(model.modalities),
      temperature: model.capabilities.temperature,
    },
    variants: input.variants ?? [],
    ...(input.speed || input.promotion
      ? {
          experimental: {
            ...(input.speed ? { speed: input.speed } : {}),
            ...(input.promotion ? { promotion: input.promotion } : {}),
          },
        }
      : {}),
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
  if (!source.route.package) return info
  const reasoning = source.route.reasoning ?? model.capabilities.reasoning
  const variants =
    input.variants ?? Variant.resolve({ ...info, package: source.route.package }, Variant.supports(reasoning))
  const preferred = defaultVariant(reasoning, variants)
  return {
    ...info,
    variants,
    ...(preferred && { experimental: { ...info.experimental, defaultVariant: preferred } }),
  }
}

export { Event } from "@opencode/schema/models-dev"

export interface Interface {
  /**
   * `speeds` also lists each of a model's service tiers as a model of its own, marked as a speed of it; `promotions`
   * keeps what models.dev says a model is on offer at.
   */
  readonly get: (speeds?: boolean, promotions?: boolean) => Effect.Effect<readonly Snapshot[]>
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
const Cache = Schema.Struct({
  ...CacheMeta.fields,
  version: Schema.String,
  base: Schema.String,
  dateCosts: Schema.Array(DateCostSchema),
})
const defaultSource = "https://models.opencode.ai"

// The experimental v2 API, limited to the model types opencode keeps, with the hidden OpenAI subscription lists included.
export const catalogPath = `/experimental/v2.0/api.json?type=${TYPES.join(",")}&include=${OPENAI_SUBSCRIPTIONS.join(",")}`

// Memoized per snapshot and flag pair so cross-Location WeakMap caches keep reference identity.
const views = new WeakMap<readonly Snapshot[], Map<number, readonly Snapshot[]>>()

/**
 * One cached catalog serves every view: with `speeds`, a provider's models are the list that offers its service tiers
 * as speeds of a model; without `promotions`, no model says it is on offer.
 */
export const view = (snapshots: readonly Snapshot[], speeds: boolean, promotions = false): readonly Snapshot[] => {
  const key = (speeds ? 1 : 0) | (promotions ? 2 : 0)
  const entries = views.get(snapshots) ?? new Map<number, readonly Snapshot[]>()
  const cached = entries.get(key)
  if (cached) return cached
  const result = snapshots.map(({ speeds: models, ...snapshot }) => {
    const listed = speeds && models ? models : snapshot.models

    return {
      ...snapshot,
      models:
        promotions || !listed.some((model) => model.experimental?.promotion)
          ? listed
          : listed.map((model) => (model.experimental?.promotion ? unpromoted(model) : model)),
    }
  })
  entries.set(key, result)
  views.set(snapshots, entries)
  return result
}

const unpromoted = (model: Model.Info): Model.Info => {
  const experimental = promoted(model.experimental, undefined)
  const { experimental: _, ...rest } = model

  return experimental ? { ...rest, experimental } : rest
}

export const decodeSnapshot = (text: string) =>
  decodeCatalog(text).pipe(Effect.flatMap((catalog) => normalize(catalog)))

export const decodeSnapshotForCompile = (text: string) =>
  decodeCatalog(text).pipe(
    Effect.flatMap((catalog) => {
      const dateCosts: DateCost[] = []
      return normalize(catalog, dateCosts).pipe(Effect.map((snapshots) => ({ snapshots, dateCosts })))
    }),
  )

function decodeBase64(input: string) {
  return Buffer.from(input, "base64")
}

async function gzipJson(value: unknown): Promise<string> {
  const stream = new Blob([JSON.stringify(value)]).stream().pipeThrough(new CompressionStream("gzip"))
  return bytesToBase64(new Uint8Array(await new Response(stream).arrayBuffer()))
}

async function gunzipJson(input: string): Promise<unknown> {
  const stream = new Blob([decodeBase64(input)]).stream().pipeThrough(new DecompressionStream("gzip"))
  return new Response(stream).json()
}

function isSnapshotArray(value: unknown): value is readonly Snapshot[] {
  return (
    Array.isArray(value) &&
    value.length > 0 &&
    value.every((item) => {
      if (typeof item !== "object" || item === null || !("info" in item) || !("models" in item)) return false
      return (
        typeof item.info === "object" &&
        item.info !== null &&
        "id" in item.info &&
        typeof item.info.id === "string" &&
        Array.isArray(item.models)
      )
    })
  )
}

// The day's promotion, if any, in place of the one a model had.
function promoted(experimental: Model.Info["experimental"], promotion: Model.Promotion | undefined) {
  const { promotion: _, ...rest } = experimental ?? {}
  const next = promotion ? { ...rest, promotion } : rest

  return Object.keys(next).length > 0 ? next : undefined
}

function applyDateCosts(snapshots: readonly Snapshot[], overrides: readonly DateCost[], today: string) {
  if (overrides.length === 0) return snapshots
  const byProvider = new Map<string, Map<string, DateCost["cases"][number]>>()
  for (const override of overrides) {
    const matched = override.cases.find((item) => !item.date || matchesDate(item.date, today))
    if (!matched) continue
    const models = byProvider.get(override.providerID) ?? new Map<string, DateCost["cases"][number]>()
    models.set(override.modelID, matched)
    byProvider.set(override.providerID, models)
  }
  return snapshots.map((snapshot) => {
    const models = byProvider.get(snapshot.info.id)
    if (!models) return snapshot
    const priced = (list: readonly Model.Info[]) =>
      list.map((model) => {
        const updated = models.get(model.id)
        return updated
          ? { ...model, cost: updated.cost, experimental: promoted(model.experimental, updated.promotion) }
          : model
      })
    return {
      ...snapshot,
      models: priced(snapshot.models),
      ...(snapshot.speeds ? { speeds: priced(snapshot.speeds) } : {}),
    }
  })
}

export const decodeCompiledSnapshot = (compiled: CompiledSnapshot, today = utcDay()) =>
  Effect.promise(async () =>
    applyDateCosts((await gunzipJson(compiled.base)) as readonly Snapshot[], compiled.dateCosts, today),
  )

// Bundled snapshot of the catalog at `catalogPath`, committed at
// packages/core/src/models-dev/snapshot.txt and refreshed via
// `bun run script/update-models-snapshot.ts`. Production builds pre-normalize
// and gzip it into `models-dev/bundled.ts`, while dev and tests decode the raw
// snapshot directly. Cached once per isolate (invalidated on UTC day rollover
// for date-scoped promo prices) because one isolate can host many runtimes
// (Cloudflare colocates Durable Object instances).
const bundledCache: { day?: string; value?: readonly Snapshot[] } = {}
const bundledSnapshot = Effect.suspend(() => {
  const day = utcDay()
  if (bundledCache.day !== day) {
    bundledCache.day = day
    bundledCache.value = undefined
  }
  if (bundledCache.value) return Effect.succeed(bundledCache.value)
  const load = typeof bundled === "string" ? decodeSnapshot(bundled) : decodeCompiledSnapshot(bundled, day)
  return load.pipe(Effect.tap((snapshot) => Effect.sync(() => (bundledCache.value = snapshot))))
})

// Versioned so an entry cached for another catalog query or format is never read: v1 was the v1 API, v2 had no
// realtime models, v3 no embedding or transcription models, v4 stored raw JSON bodies, v5 had no speeds, v6 no promotions,
// v7 only stored subscription model IDs, v8 omitted declared effort defaults, v9 omitted API-specific efforts,
// v10 stored zero cost instead of an empty list for models without per-token text pricing.
const cacheKey = (source: string) =>
  source === defaultSource ? "models-dev:v11:catalog" : `models-dev:v11:catalog:${Hash.fast(source)}`

export const bodyDigest = (text: string) => Hash.sha256(text)

const metaEntry = (updatedAt: number, version: string, digest?: string, etag?: string): typeof CacheMeta.Type => ({
  updatedAt,
  version,
  ...(digest ? { digest } : {}),
  ...(etag ? { etag } : {}),
})

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      const bus = yield* Bus.Service
      const app = yield* App.Service
      const kv = yield* KV.Service
      const client = yield* HttpClient.HttpClient
      const http = client.pipe(
        HttpClient.retryTransient({
          retryOn: "errors-and-responses",
          times: 2,
          schedule: Schedule.exponential(200).pipe(Schedule.jittered),
        }),
      )

      const source = options?.url || defaultSource
      const fetch = options?.fetch ?? true
      const background = fetch && !process.argv.includes("--get-yargs-completions")
      const scope = yield* Effect.scope
      const useKV = !options?.file
      const userAgent = App.useragent(app)
      const key = cacheKey(source)
      const metaKey = `${key}:meta`
      const ttl = Duration.minutes(5)
      const lock = Semaphore.makeUnsafe(1)

      // Free the multi-MB rows cached under earlier keys.
      yield* Effect.forEach(
        ["", "v2:", "v3:", "v4:", "v5:", "v6:", "v7:", "v8:", "v9:", "v10:"].map((version) =>
          key.replace("models-dev:v11:", `models-dev:${version}`),
        ),
        (old) => Effect.andThen(kv.remove(old), kv.remove(`${old}:meta`)),
        { discard: true },
      )

      // Hand a refreshed catalog straight to populate() without rereading KV or re-normalizing,
      // and keep working when KV rejects the payload (e.g. DO SQLite row limits).
      const memory: {
        pending?: {
          readonly snapshots: readonly Snapshot[]
          readonly dateCosts: readonly DateCost[]
        }
        meta?: typeof CacheMeta.Type
      } = {}

      const consumePending = () => {
        const pending = memory.pending
        if (!pending) return
        memory.pending = undefined
        return applyDateCosts(pending.snapshots, pending.dateCosts, utcDay())
      }

      const evictCache = () => Effect.andThen(kv.remove(key), kv.remove(metaKey))

      const loadFromCache = Effect.fnUntraced(function* () {
        if (!useKV) return
        const value = yield* kv.get(key, { onInvalid: null })
        const cached = Schema.decodeUnknownOption(Cache)(value)
        if (Option.isNone(cached)) {
          const meta = yield* kv.get(metaKey)
          if (value === undefined && meta === undefined) return
          yield* evictCache()
          // Startup refresh may already have trusted this metadata. Repair while serving the bundled snapshot.
          if (meta !== undefined && background && options?.snapshot !== false)
            yield* refresh(true).pipe(Effect.forkIn(scope))
          return
        }
        if (cached.value.version !== app.version) {
          yield* evictCache()
          return
        }
        const parsed = yield* Effect.tryPromise(() => gunzipJson(cached.value.base)).pipe(
          Effect.orElseSucceed(() => undefined),
        )
        if (!isSnapshotArray(parsed)) {
          yield* evictCache()
          return
        }
        return applyDateCosts(parsed, cached.value.dateCosts, utcDay())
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

      const tryKV = <A, E>(message: string, effect: Effect.Effect<A, E>) =>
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
        snapshots: readonly Snapshot[],
        dateCosts: readonly DateCost[],
        etag: string | undefined,
        digest: string,
      ) {
        const entry = metaEntry(yield* Clock.currentTimeMillis, app.version, digest, etag)
        const ok = yield* tryKV(
          "Failed to cache models.dev catalog",
          Effect.tryPromise(() => gzipJson(snapshots)).pipe(
            Effect.flatMap((base) =>
              kv.set(key, { updatedAt: entry.updatedAt, digest, version: app.version, base, dateCosts }),
            ),
            Effect.andThen(kv.set(metaKey, entry)),
          ),
        )
        memory.meta = ok ? undefined : entry
      })

      const populate = Effect.fn("ModelsDev.populate")(function* () {
        const fromFile = options?.file
          ? yield* fs.readJson(options.file).pipe(
              Effect.flatMap(Schema.decodeUnknownEffect(Catalog)),
              Effect.orElseSucceed(() => undefined),
            )
          : undefined
        if (fromFile) return yield* normalize(fromFile)
        const pending = useKV ? consumePending() : undefined
        if (pending) return pending
        const cached = yield* loadFromCache()
        if (cached) return cached
        const bundled = options?.snapshot === false ? undefined : yield* bundledSnapshot
        if (bundled) return bundled
        if (!fetch) return []
        return yield* lock.withPermit(
          Effect.gen(function* () {
            const stored = (useKV ? consumePending() : undefined) ?? (yield* loadFromCache())
            if (stored) return stored
            const response = yield* fetchApi()
            if (!response) return []
            const catalog = yield* decodeCatalog(response.text)
            const dateCosts: DateCost[] = []
            const snapshots = yield* normalize(catalog, dateCosts)
            if (snapshots.length === 0) return []
            yield* writeCache(snapshots, dateCosts, response.etag, bodyDigest(response.text))
            return applyDateCosts(snapshots, dateCosts, utcDay())
          }),
        )
      }, Effect.orDie)

      const [cached, invalidate] = yield* Effect.cachedInvalidateWithTTL(populate(), Duration.infinity)
      const get = (speeds = false, promotions = false) =>
        cached.pipe(Effect.map((snapshots) => view(snapshots, speeds, promotions)))

      const refresh: Interface["refresh"] = Effect.fn("ModelsDev.refresh")(function* (force = false) {
        yield* lock
          .withPermit(
            Effect.gen(function* () {
              const kvMeta = memory.meta
                ? undefined
                : Option.getOrUndefined(
                    Schema.decodeUnknownOption(CacheMeta)((yield* kv.get(metaKey)) ?? (yield* kv.get(key))),
                  )
              const stored = memory.meta ?? (kvMeta?.version === app.version ? kvMeta : undefined)
              if (!force && stored && (yield* Clock.currentTimeMillis) - stored.updatedAt < Duration.toMillis(ttl))
                return
              // Only revalidate with ETag when a digest backs the cached body, so a 304 can't preserve an empty cache.
              const response = yield* fetchApi(!force && stored?.digest ? stored.etag : undefined)
              const digest = response ? bodyDigest(response.text) : undefined
              // Skip invalidation and Refreshed for a byte-identical or 304 response.
              if (!force && stored && (!response || stored.digest === digest)) {
                memory.pending = undefined
                const entry = metaEntry(
                  yield* Clock.currentTimeMillis,
                  app.version,
                  stored.digest,
                  response?.etag ?? stored.etag,
                )
                if (memory.meta) {
                  memory.meta = entry
                  return
                }
                yield* tryKV("Failed to cache models.dev metadata", kv.set(metaKey, entry))
                return
              }
              if (!response || !digest) return
              const catalog = yield* decodeCatalog(response.text)
              const dateCosts: DateCost[] = []
              const snapshots = yield* normalize(catalog, dateCosts)
              // A nonempty response (e.g. an error object) can still have no usable providers.
              if (snapshots.length === 0) {
                yield* Effect.logWarning("Ignored empty models.dev catalog")
                return
              }
              yield* writeCache(snapshots, dateCosts, response.etag, digest)
              memory.pending = { snapshots, dateCosts }
              yield* invalidate
              yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
            }),
          )
          .pipe(
            Effect.tapCause((cause) => Effect.logError("Failed to fetch models.dev", { cause })),
            Effect.ignore,
          )
      })

      if (background) yield* Effect.forkScoped(refresh().pipe(Effect.repeat(Schedule.spaced(ttl)), Effect.ignore))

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

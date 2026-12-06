import { Cause, Clock, Context, Duration, Effect, Layer, Schedule, Schema, Semaphore } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import type { ConfigProvider } from "@opencode/schema/config/provider"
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
import { isV1, toV2 } from "./models-dev/v1.js"

// Only the fields opencode reads are decoded. Unknown keys are ignored, and a model that
// doesn't match is skipped rather than failing the whole catalog.
type CacheWrite = Money.USDPerMillionTokens | Readonly<Record<string, Money.USDPerMillionTokens>>
type CachePrices = {
  readonly read?: Money.USDPerMillionTokens
  readonly write?: CacheWrite
  readonly explicit?: { readonly write?: CacheWrite }
}
// A number scales every price below it; an object scales only the prices it names.
type Factor = number | { readonly [key: string]: Factor }
type InputOverride = {
  readonly when: Record<string, unknown>
  readonly price?: Money.USDPerMillionTokens
  readonly cache?: CachePrices
}
type OutputOverride = {
  readonly when: Record<string, unknown>
  readonly price?: Money.USDPerMillionTokens
}
type SourceCost = {
  readonly text?: {
    readonly input?: {
      readonly unit?: string
      readonly price: Money.USDPerMillionTokens
      readonly cache?: CachePrices
      readonly overrides?: readonly InputOverride[]
    }
    readonly output?: {
      readonly unit?: string
      readonly price: Money.USDPerMillionTokens
      readonly overrides?: readonly OutputOverride[]
    }
  }
  readonly multipliers?: readonly { readonly when: Record<string, unknown>; readonly factor: Factor }[]
}

// API entries and modes are lists models.dev keeps adding to, so each is decoded on its own and an
// entry this version doesn't understand is skipped instead of failing the model.
type SourceApi = {
  readonly base_url?: string
  readonly capabilities?: {
    // Format names this version doesn't know are skipped when the route is built.
    readonly tools?: { readonly freeform?: readonly string[] }
    // Mid-conversation changes the API takes without breaking the prompt cache.
    readonly effort_updates?: boolean
    readonly system_updates?: boolean
  }
  readonly sdk?: { readonly aisdk?: string; readonly opencodeai?: string }
  readonly compatibility?: {
    readonly reasoning_field?: string
    readonly max_tokens_field?: string
    readonly media_input?: string
  }
}

type SourceMode = {
  readonly service_tier?: string
  readonly cost?: SourceCost
  readonly body?: Record<string, unknown>
  readonly headers?: Record<string, string>
}

type SourceModel = {
  readonly id: string
  readonly type: string
  readonly name: string
  readonly family?: string
  readonly release_date: string
  readonly status?: string
  readonly modalities: { readonly input: readonly string[]; readonly output: readonly string[] }
  readonly capabilities: {
    readonly tools: { readonly supported: boolean }
    readonly reasoning: ConfigProvider.Reasoning
    readonly temperature?: boolean
    // The faster and slower ways the provider serves the model, such as "priority" or "flex".
    readonly service_tier?: readonly string[]
  }
  readonly limit?: {
    readonly context?: number
    readonly input?: number
    readonly output?: number
  }
  readonly cost?: SourceCost
  // Ordered: the first API is the model's default.
  readonly api: Record<string, unknown>
  readonly recommended_api?: unknown
  readonly experimental?: { readonly modes?: Record<string, unknown> }
}

type SourceProvider = {
  readonly id: string
  readonly name: string
  readonly env: readonly string[]
  readonly models: Record<string, unknown>
}

// Direct validators avoid Effect Schema AST overhead over ~10k models during cold catalog normalization.
const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value)

const isFiniteNumber = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value)

const isStringArray = (value: unknown): value is readonly string[] => {
  if (!Array.isArray(value)) return false
  for (let i = 0; i < value.length; i++) {
    if (typeof value[i] !== "string") return false
  }
  return true
}

const isOptionalString = (value: unknown): value is string | undefined =>
  value === undefined || typeof value === "string"

const isOptionalBoolean = (value: unknown): value is boolean | undefined =>
  value === undefined || typeof value === "boolean"

const isOptionalFinite = (value: unknown): value is number | undefined =>
  value === undefined || isFiniteNumber(value)

const isOptionalInt = (value: unknown): value is number | undefined =>
  value === undefined || (typeof value === "number" && Number.isInteger(value))

function isFactor(value: unknown): value is Factor {
  if (isFiniteNumber(value)) return true
  if (!isRecord(value)) return false
  for (const key of Object.keys(value)) {
    if (!isFactor(value[key])) return false
  }
  return true
}

function isCacheWrite(value: unknown): value is CacheWrite {
  if (isFiniteNumber(value)) return true
  if (!isRecord(value)) return false
  for (const key of Object.keys(value)) {
    if (!isFiniteNumber(value[key])) return false
  }
  return true
}

function isCachePrices(value: unknown): value is CachePrices {
  if (!isRecord(value)) return false
  if (value.read !== undefined && !isFiniteNumber(value.read)) return false
  if (value.write !== undefined && !isCacheWrite(value.write)) return false
  if (value.explicit !== undefined) {
    if (!isRecord(value.explicit)) return false
    if (value.explicit.write !== undefined && !isCacheWrite(value.explicit.write)) return false
  }
  return true
}

function isSourceCost(value: unknown): value is SourceCost {
  if (!isRecord(value)) return false
  if (value.text !== undefined) {
    if (!isRecord(value.text)) return false
    const input = value.text.input
    if (input !== undefined) {
      if (!isRecord(input)) return false
      if (!isOptionalString(input.unit)) return false
      if (!isFiniteNumber(input.price)) return false
      if (input.cache !== undefined && !isCachePrices(input.cache)) return false
      if (input.overrides !== undefined) {
        if (!Array.isArray(input.overrides)) return false
        for (let i = 0; i < input.overrides.length; i++) {
          const item = input.overrides[i]
          if (!isRecord(item) || !isRecord(item.when)) return false
          if (item.price !== undefined && !isFiniteNumber(item.price)) return false
          if (item.cache !== undefined && !isCachePrices(item.cache)) return false
        }
      }
    }
    const output = value.text.output
    if (output !== undefined) {
      if (!isRecord(output)) return false
      if (!isOptionalString(output.unit)) return false
      if (!isFiniteNumber(output.price)) return false
      if (output.overrides !== undefined) {
        if (!Array.isArray(output.overrides)) return false
        for (let i = 0; i < output.overrides.length; i++) {
          const item = output.overrides[i]
          if (!isRecord(item) || !isRecord(item.when)) return false
          if (item.price !== undefined && !isFiniteNumber(item.price)) return false
        }
      }
    }
  }
  if (value.multipliers !== undefined) {
    if (!Array.isArray(value.multipliers)) return false
    for (let i = 0; i < value.multipliers.length; i++) {
      const item = value.multipliers[i]
      if (!isRecord(item) || !isRecord(item.when) || !isFactor(item.factor)) return false
    }
  }
  return true
}

function isReasoning(value: unknown): value is ConfigProvider.Reasoning {
  if (!isRecord(value)) return false
  if (value.supported === false) return true
  if (value.supported !== true) return false
  if (!isOptionalBoolean(value.toggle)) return false
  if (value.effort !== undefined && !isStringArray(value.effort)) return false
  if (value.budget !== undefined) {
    if (!isRecord(value.budget)) return false
    if (!isOptionalInt(value.budget.min) || !isOptionalInt(value.budget.max)) return false
  }
  return true
}

function parseApi(value: unknown): SourceApi | undefined {
  if (!isRecord(value)) return undefined
  if (!isOptionalString(value.base_url)) return undefined
  if (value.capabilities !== undefined) {
    if (!isRecord(value.capabilities)) return undefined
    if (value.capabilities.tools !== undefined) {
      if (!isRecord(value.capabilities.tools)) return undefined
      if (value.capabilities.tools.freeform !== undefined && !isStringArray(value.capabilities.tools.freeform))
        return undefined
    }
    if (!isOptionalBoolean(value.capabilities.effort_updates)) return undefined
    if (!isOptionalBoolean(value.capabilities.system_updates)) return undefined
  }
  if (value.sdk !== undefined) {
    if (!isRecord(value.sdk)) return undefined
    if (!isOptionalString(value.sdk.aisdk) || !isOptionalString(value.sdk.opencodeai)) return undefined
  }
  if (value.compatibility !== undefined) {
    if (!isRecord(value.compatibility)) return undefined
    if (
      !isOptionalString(value.compatibility.reasoning_field) ||
      !isOptionalString(value.compatibility.max_tokens_field) ||
      !isOptionalString(value.compatibility.media_input)
    )
      return undefined
  }
  return value as SourceApi
}

function parseMode(value: unknown): SourceMode | undefined {
  if (!isRecord(value)) return undefined
  if (!isOptionalString(value.service_tier)) return undefined
  if (value.cost !== undefined && !isSourceCost(value.cost)) return undefined
  if (value.body !== undefined && !isRecord(value.body)) return undefined
  if (value.headers !== undefined) {
    if (!isRecord(value.headers)) return undefined
    for (const key of Object.keys(value.headers)) {
      if (typeof value.headers[key] !== "string") return undefined
    }
  }
  return {
    ...(value.service_tier !== undefined ? { service_tier: value.service_tier } : {}),
    ...(value.cost !== undefined ? { cost: value.cost } : {}),
    ...(value.body !== undefined ? { body: value.body } : {}),
    ...(value.headers !== undefined ? { headers: value.headers as Record<string, string> } : {}),
  }
}

function parseModel(value: unknown): SourceModel | string {
  if (!isRecord(value)) return "Expected object"
  if (typeof value.id !== "string") return 'Expected string at "id"'
  if (typeof value.type !== "string") return 'Expected string at "type"'
  if (typeof value.name !== "string") return 'Expected string at "name"'
  if (!isOptionalString(value.family)) return 'Expected string at "family"'
  if (typeof value.release_date !== "string") return 'Expected string at "release_date"'
  if (!isOptionalString(value.status)) return 'Expected string at "status"'
  if (!isRecord(value.modalities) || !isStringArray(value.modalities.input) || !isStringArray(value.modalities.output))
    return 'Invalid "modalities"'
  if (
    !isRecord(value.capabilities) ||
    !isRecord(value.capabilities.tools) ||
    typeof value.capabilities.tools.supported !== "boolean" ||
    !isReasoning(value.capabilities.reasoning) ||
    !isOptionalBoolean(value.capabilities.temperature) ||
    (value.capabilities.service_tier !== undefined && !isStringArray(value.capabilities.service_tier))
  )
    return 'Invalid "capabilities"'
  if (value.limit !== undefined) {
    if (
      !isRecord(value.limit) ||
      !isOptionalFinite(value.limit.context) ||
      !isOptionalFinite(value.limit.input) ||
      !isOptionalFinite(value.limit.output)
    )
      return 'Invalid "limit"'
  }
  if (value.cost !== undefined && !isSourceCost(value.cost)) return 'Invalid "cost"'
  if (!isRecord(value.api)) return 'Invalid "api"'
  if (value.experimental !== undefined) {
    if (!isRecord(value.experimental)) return 'Invalid "experimental"'
    if (value.experimental.modes !== undefined && !isRecord(value.experimental.modes))
      return 'Invalid "experimental.modes"'
  }
  return value as SourceModel
}

function parseProvider(value: unknown): SourceProvider | undefined {
  if (!isRecord(value)) return undefined
  if (typeof value.id !== "string" || typeof value.name !== "string") return undefined
  if (!isStringArray(value.env) || !isRecord(value.models)) return undefined
  return value as SourceProvider
}

function parseContext(value: unknown): { readonly gt?: number; readonly gte?: number } | undefined {
  if (!isRecord(value)) return undefined
  if (!isOptionalFinite(value.gt) || !isOptionalFinite(value.gte)) return undefined
  return value as { readonly gt?: number; readonly gte?: number }
}

function parseServiceTier(value: unknown): { readonly equals?: string } | undefined {
  if (!isRecord(value) || !isOptionalString(value.equals)) return undefined
  return value as { readonly equals?: string }
}

function parseDate(value: unknown): DateRange | undefined {
  if (!isRecord(value)) return undefined
  if (
    !isOptionalString(value.lt) ||
    !isOptionalString(value.lte) ||
    !isOptionalString(value.gt) ||
    !isOptionalString(value.gte)
  )
    return undefined
  return value as DateRange
}

function parseSubscription(value: unknown): readonly string[] | undefined {
  if (!isRecord(value) || !isRecord(value.models)) return undefined
  const ids: string[] = []
  for (const key of Object.keys(value.models)) {
    const model = value.models[key]
    if (!isRecord(model) || typeof model.id !== "string") return undefined
    if (model.experimental !== undefined) {
      if (!isRecord(model.experimental)) return undefined
      if (model.experimental.modes !== undefined && !isRecord(model.experimental.modes)) return undefined
    }
    ids.push(model.id)
    const modes = isRecord(model.experimental) && isRecord(model.experimental.modes) ? model.experimental.modes : undefined
    if (modes) {
      for (const mode of Object.keys(modes)) ids.push(`${model.id}-${mode}`)
    }
  }
  return ids
}

// The model types opencode keeps. Only chat models are offered for sessions; the others are listed by type, realtime
// ones that answer in speech also as voice models.
const TYPES: readonly string[] = ["chat", "decision", "image", "video", "realtime", "embedding", "transcription"]
const TYPE_SET = new Set(TYPES)
const MAX_TOKENS_FIELDS = new Set<string>(MaxTokensField.literals)
const MEDIA_INPUTS = new Set<string>(MediaInput.literals)
const FREEFORM_FORMATS = new Set<string>(FreeformFormat.literals)
const knownFreeformFormat = (value: string): value is typeof FreeformFormat.Type => FREEFORM_FORMATS.has(value)

function parseMaxTokensField(value: string | undefined): MaxTokensField | undefined {
  return value !== undefined && MAX_TOKENS_FIELDS.has(value) ? (value as MaxTokensField) : undefined
}

function parseMediaInput(value: string | undefined): MediaInput | undefined {
  return value !== undefined && MEDIA_INPUTS.has(value) ? (value as MediaInput) : undefined
}

function parseStatus(value: string | undefined): "active" | "alpha" | "beta" | "deprecated" {
  if (value === "alpha" || value === "beta" || value === "deprecated") return value
  return "active"
}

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

type SpeedDiff =
  | {
      readonly id: string
      /** Integer indexes reuse the corresponding model from `base`; objects are new or speed-annotated models. */
      readonly models: readonly (number | Model.Info)[]
    }
  | {
      readonly id: string
      readonly snapshot: Snapshot
    }

type NormalizedPair = {
  readonly base: readonly Snapshot[]
  readonly speeds: readonly Snapshot[]
  readonly speedDiffs: readonly SpeedDiff[]
  readonly dateCosts: {
    readonly base: readonly DateCost[]
    readonly speeds: readonly DateCost[]
  }
}

function collectSubscriptions(source: Record<string, unknown>) {
  const result: Record<string, readonly string[]> = {}
  for (const id of OPENAI_SUBSCRIPTIONS) {
    const ids = parseSubscription(source[id])
    if (ids) result[id] = ids
  }
  return result
}

function decodeProviderSources(
  item: SourceProvider,
  providerID: Provider.ID,
  failed: { readonly model: string; readonly issue: string }[],
  unknown: Set<string>,
) {
  // Vertex needs separate handling for location and Express Mode.
  const prefer = providerID !== Provider.ID.googleVertex
  const voices: VoiceModel[] = []
  const sources: { readonly model: SourceModel; readonly route: Route }[] = []
  for (const key of Object.keys(item.models)) {
    const parsed = parseModel(item.models[key])
    if (typeof parsed === "string") {
      failed.push({ model: `${item.id}/${key}`, issue: parsed })
      continue
    }
    // Translation and streaming models are realtime too, but don't answer in speech or call tools.
    if (parsed.type === "realtime" && parsed.capabilities.tools.supported && parsed.status !== "deprecated") {
      const api = firstKey(parsed.api)
      if (api && parsed.modalities.output.some((output) => output.startsWith("audio")))
        voices.push({ id: parsed.id, name: parsed.name, api, releaseDate: parsed.release_date })
    }
    // The fetch already asks for these types, but custom files and v1 catalogs may hold any type.
    if (!TYPE_SET.has(parsed.type)) continue
    const target = route(providerID, parsed, unknown, prefer)
    if (target) sources.push({ model: parsed, route: target })
  }
  return { voices, sources }
}

function firstKey(record: Record<string, unknown>) {
  for (const key of Object.keys(record)) return key
  return undefined
}

function providerDefaults(sources: readonly { readonly model: SourceModel; readonly route: Route }[]) {
  const packages: string[] = []
  const urls: string[] = []
  let allHaveUrl = true
  for (const source of sources) {
    const pkg = source.route.package
    if (pkg === undefined) continue
    packages.push(pkg)
    if (source.route.baseURL === undefined) {
      allHaveUrl = false
      continue
    }
    if (allHaveUrl) urls.push(source.route.baseURL)
  }
  const packageName = mostCommon(packages)
  if (!packageName) return undefined
  const baseURL = allHaveUrl ? mostCommon(urls) : undefined
  return { packageName, baseURL }
}

const logNormalizeIssues = Effect.fnUntraced(function* (
  failed: readonly { readonly model: string; readonly issue: string }[],
  unknown: ReadonlySet<string>,
) {
  if (failed.length > 0)
    yield* Effect.logWarning("Skipped models.dev models that failed to parse", {
      count: failed.length,
      models: failed.slice(0, 10).map((item) => item.model),
      issue: failed[0]?.issue,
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
  const failed: { readonly model: string; readonly issue: string }[] = []
  const unknown = new Set<string>()
  const releaseDates = new Map<string, number>()
  const today = utcDay()
  const source = isV1(catalog) ? toV2(catalog) : catalog
  const subscriptions = collectSubscriptions(source)
  const hasSubscriptions = Object.keys(subscriptions).length > 0
  const snapshots: Snapshot[] = []

  for (const key of Object.keys(source)) {
    const item = parseProvider(source[key])
    if (!item || OPENAI_SUBSCRIPTIONS.includes(item.id)) continue
    const providerID = item.id as Provider.ID
    const { voices, sources } = decodeProviderSources(item, providerID, failed, unknown)
    if (sources.length === 0) continue
    // v2 lists APIs per model, so the provider defaults are what most of its models use. A model that
    // builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
    const defaults = providerDefaults(sources)
    if (!defaults) continue
    const info = {
      id: providerID,
      name: item.name,
      activation: "auto",
      package: defaults.packageName,
      ...(defaults.baseURL ? { settings: { baseURL: defaults.baseURL } } : {}),
    } satisfies Provider.Info
    const ids = new Set<string>()
    for (const entry of sources) ids.add(entry.model.id)
    const models: Model.Info[] = []
    for (const entry of sources) {
      const baseCost = cost(entry.model.cost)
      const id = entry.model.id as Model.ID
      const base = modelInfo(providerID, defaults, id, entry, { cost: baseCost }, releaseDates)
      if (entry.route.package === undefined) {
        models.push(base)
        continue
      }
      const variants = Variant.resolve(
        entry.route.package === defaults.packageName ? { ...base, package: entry.route.package } : base,
        Variant.supports(entry.model.capabilities.reasoning),
      )
      const modes = parseEntries(entry.model.experimental?.modes, parseMode)
      // Each service tier is a model of its own ("gpt-5.5-fast"), marked as a speed of this one. Only the request
      // code of an @opencode/ai package knows where a tier goes in the request.
      const tiers =
        speeds && !Provider.isAISDK(entry.route.package) && entry.model.capabilities.service_tier
          ? [...entry.model.capabilities.service_tier].sort((a, b) => tierRank(a) - tierRank(b))
          : []
      const speed = (name: string, tier: string) => ({
        name: `${entry.model.name} ${name.charAt(0).toUpperCase()}${name.slice(1)}`,
        variants,
        ...(speeds ? { speed: { base: id, id: name, faster: !SLOWER.has(tier) } } : {}),
      })
      models.push(variants.length > 0 ? { ...base, variants } : base)
      for (const tier of tiers) {
        // "priority" is the tier people know as fast.
        const name = tier === "priority" && !tiers.includes("fast") ? "fast" : tier
        const speedID = `${entry.model.id}-${name}` as Model.ID
        if (ids.has(speedID)) continue
        // Until every tier has a multiplier, a mode for the tier may still carry its price.
        const mode = modes.find(([modeKey, options]) => (options.service_tier ?? modeKey) === tier)?.[1]
        models.push(
          modelInfo(
            providerID,
            defaults,
            speedID,
            entry,
            {
              ...speed(name, tier),
              cost: modeCost(providerID, speedID, entry.model, baseCost, tier, { cost: mode?.cost }, today, dateCosts),
              request: tierRequest(entry.route.protocol, tier),
            },
            releaseDates,
          ),
        )
      }
      // A mode says how to ask for it itself. models.dev keeps the modes of a service tier for versions that
      // don't read the tiers, so here they only add what the tiers don't cover, such as OpenAI's "pro".
      for (const [mode, options] of modes) {
        if (tiers.includes(options.service_tier ?? mode)) continue
        const modeID = `${entry.model.id}-${mode}` as Model.ID
        models.push(
          modelInfo(
            providerID,
            defaults,
            modeID,
            entry,
            {
              ...(TIERS.includes(mode)
                ? speed(mode, mode)
                : { name: `${entry.model.name} ${mode.charAt(0).toUpperCase()}${mode.slice(1)}`, variants }),
              cost: modeCost(providerID, modeID, entry.model, baseCost, mode, options, today, dateCosts),
              request: options,
            },
            releaseDates,
          ),
        )
      }
    }
    snapshots.push({
      info,
      models,
      ...(voices.length > 0 ? { voices } : {}),
      environment: [...item.env],
      ...(providerID === Provider.ID.openai && hasSubscriptions ? { subscriptions } : {}),
    })
  }

  yield* logNormalizeIssues(failed, unknown)
  return snapshots as readonly Snapshot[]
})

// Single-pass normalization building compiled `speeds = false` and `speeds = true` snapshots plus a
// minimal index-referenced model diff so unchanged providers and models are computed and stored once.
const normalizePair = Effect.fnUntraced(function* (catalog: Record<string, unknown>) {
  const failed: { readonly model: string; readonly issue: string }[] = []
  const unknown = new Set<string>()
  const releaseDates = new Map<string, number>()
  const today = utcDay()
  const source = isV1(catalog) ? toV2(catalog) : catalog
  const subscriptions = collectSubscriptions(source)
  const hasSubscriptions = Object.keys(subscriptions).length > 0
  const baseSnapshots: Snapshot[] = []
  const speedsSnapshots: Snapshot[] = []
  const speedDiffs: SpeedDiff[] = []
  const baseDateCosts: DateCost[] = []
  const speedsDateCosts: DateCost[] = []

  for (const key of Object.keys(source)) {
    const item = parseProvider(source[key])
    if (!item || OPENAI_SUBSCRIPTIONS.includes(item.id)) continue
    const providerID = item.id as Provider.ID
    const { voices, sources } = decodeProviderSources(item, providerID, failed, unknown)
    if (sources.length === 0) continue
    const defaults = providerDefaults(sources)
    if (!defaults) continue
    const info = {
      id: providerID,
      name: item.name,
      activation: "auto",
      package: defaults.packageName,
      ...(defaults.baseURL ? { settings: { baseURL: defaults.baseURL } } : {}),
    } satisfies Provider.Info
    const ids = new Set<string>()
    for (const entry of sources) ids.add(entry.model.id)
    const baseModels: Model.Info[] = []
    const speedsModels: Model.Info[] = []
    const diffEntries: (number | Model.Info)[] = []
    let providerDiffers = false

    for (const entry of sources) {
      const baseCost = cost(entry.model.cost)
      const id = entry.model.id as Model.ID
      const base = modelInfo(providerID, defaults, id, entry, { cost: baseCost }, releaseDates)
      if (entry.route.package === undefined) {
        const index = baseModels.length
        baseModels.push(base)
        speedsModels.push(base)
        diffEntries.push(index)
        continue
      }
      const variants = Variant.resolve(
        entry.route.package === defaults.packageName ? { ...base, package: entry.route.package } : base,
        Variant.supports(entry.model.capabilities.reasoning),
      )
      const baseModel = variants.length > 0 ? { ...base, variants } : base
      const baseIndex = baseModels.length
      baseModels.push(baseModel)
      speedsModels.push(baseModel)
      diffEntries.push(baseIndex)

      const modes = parseEntries(entry.model.experimental?.modes, parseMode)
      const tiers =
        !Provider.isAISDK(entry.route.package) && entry.model.capabilities.service_tier
          ? [...entry.model.capabilities.service_tier].sort((a, b) => tierRank(a) - tierRank(b))
          : []

      // Emit base mode models (speeds = false) and retain their index and dateCost for reuse when speeds = true.
      const baseModeEntries: {
        readonly mode: string
        readonly options: SourceMode
        readonly modeID: Model.ID
        readonly index: number
        readonly model: Model.Info
        readonly dateCost?: DateCost
      }[] = []
      for (const [mode, options] of modes) {
        const modeID = `${entry.model.id}-${mode}` as Model.ID
        const before = baseDateCosts.length
        const modeModel = modelInfo(
          providerID,
          defaults,
          modeID,
          entry,
          {
            name: `${entry.model.name} ${mode.charAt(0).toUpperCase()}${mode.slice(1)}`,
            variants,
            cost: modeCost(providerID, modeID, entry.model, baseCost, mode, options, today, baseDateCosts),
            request: options,
          },
          releaseDates,
        )
        const index = baseModels.length
        baseModels.push(modeModel)
        baseModeEntries.push({
          mode,
          options,
          modeID,
          index,
          model: modeModel,
          dateCost: baseDateCosts.length > before ? baseDateCosts[before] : undefined,
        })
      }

      for (const tier of tiers) {
        const name = tier === "priority" && !tiers.includes("fast") ? "fast" : tier
        const speedID = `${entry.model.id}-${name}` as Model.ID
        if (ids.has(speedID)) continue
        providerDiffers = true
        const mode = modes.find(([modeKey, options]) => (options.service_tier ?? modeKey) === tier)?.[1]
        const speedModel = modelInfo(
          providerID,
          defaults,
          speedID,
          entry,
          {
            name: `${entry.model.name} ${name.charAt(0).toUpperCase()}${name.slice(1)}`,
            variants,
            speed: { base: id, id: name, faster: !SLOWER.has(tier) },
            cost: modeCost(providerID, speedID, entry.model, baseCost, tier, { cost: mode?.cost }, today, speedsDateCosts),
            request: tierRequest(entry.route.protocol, tier),
          },
          releaseDates,
        )
        speedsModels.push(speedModel)
        diffEntries.push(speedModel)
      }

      for (const modeEntry of baseModeEntries) {
        if (tiers.includes(modeEntry.options.service_tier ?? modeEntry.mode)) {
          providerDiffers = true
          continue
        }
        if (modeEntry.dateCost) speedsDateCosts.push(modeEntry.dateCost)
        if (!TIERS.includes(modeEntry.mode)) {
          speedsModels.push(modeEntry.model)
          diffEntries.push(modeEntry.index)
          continue
        }
        providerDiffers = true
        const annotated = modelInfo(
          providerID,
          defaults,
          modeEntry.modeID,
          entry,
          {
            name: modeEntry.model.name,
            variants,
            speed: { base: id, id: modeEntry.mode, faster: !SLOWER.has(modeEntry.mode) },
            cost: modeEntry.model.cost,
            request: modeEntry.options,
          },
          releaseDates,
        )
        speedsModels.push(annotated)
        diffEntries.push(annotated)
      }
    }

    const baseSnapshot: Snapshot = {
      info,
      models: baseModels,
      ...(voices.length > 0 ? { voices } : {}),
      environment: [...item.env],
      ...(providerID === Provider.ID.openai && hasSubscriptions ? { subscriptions } : {}),
    }
    baseSnapshots.push(baseSnapshot)
    if (!providerDiffers) {
      speedsSnapshots.push(baseSnapshot)
      continue
    }
    speedsSnapshots.push({ ...baseSnapshot, models: speedsModels })
    speedDiffs.push({ id: providerID, models: diffEntries })
  }

  yield* logNormalizeIssues(failed, unknown)
  return {
    base: baseSnapshots,
    speeds: speedsSnapshots,
    speedDiffs,
    dateCosts: { base: baseDateCosts, speeds: speedsDateCosts },
  } satisfies NormalizedPair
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

function parseEntries<A>(record: Record<string, unknown> | undefined, decode: (input: unknown) => A | undefined) {
  if (!record) return [] as readonly (readonly [string, A])[]
  const result: (readonly [string, A])[] = []
  for (const key of Object.keys(record)) {
    const entry = decode(record[key])
    if (entry !== undefined) result.push([key, entry])
  }
  return result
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
  const apis = parseEntries(model.api, parseApi).map(
    ([protocol, entry]) => [protocol, entry, loadable(entry.sdk?.opencodeai, unknown)] as const,
  )
  // A voice session starts through the model's first API, by the API's name, with no package.
  if (model.type === "realtime") {
    const first = apis[0]
    if (!first) return undefined
    return { protocol: first[0], ...(first[1].base_url ? { baseURL: first[1].base_url } : {}) }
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
  const suffix = model.type === "chat" ? undefined : `/${model.type}s`
  const eligible = (item: (typeof apis)[number]) =>
    suffix === undefined ? item[2] || item[1].sdk?.aisdk : item[2]?.endsWith(suffix)
  const preferred = recommended ? apis.find((api) => api[0] === model.recommended_api && eligible(api)) : undefined
  const chosen = preferred ?? apis.find(eligible)
  if (!chosen) return undefined
  const protocol = chosen[0]
  const api = chosen[1]
  const opencodeai = chosen[2]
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
  const maxTokensField = parseMaxTokensField(api.compatibility?.max_tokens_field)
  const mediaInput = parseMediaInput(api.compatibility?.media_input)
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
  let best: T | undefined
  let bestCount = 0
  for (const [value, count] of counts) {
    if (count > bestCount) {
      best = value
      bestCount = count
    }
  }
  return best
}

function released(date: string, cache?: Map<string, number>) {
  const hit = cache?.get(date)
  if (hit !== undefined) return hit
  const time = Date.parse(date)
  const value = Number.isFinite(time) ? time : 0
  cache?.set(date, value)
  return value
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
  if (!textInput.overrides?.length && !textOutput.overrides?.length) return [base]
  // An override merges field by field, so a tier keeps every base price it doesn't set.
  const tiers = new Map<number, Model.Info["cost"][number]>()
  const tier = (when: Record<string, unknown>) => {
    const context = Object.keys(when).length === 1 ? parseContext(when.context) : undefined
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
function cacheWrite(cache: CachePrices | undefined) {
  const first = (write: CacheWrite | undefined) => (typeof write === "object" ? Object.values(write)[0] : write)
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
    (Math.round(price * factorAt(factor, path) * 1e10) / 1e10) as Money.USDPerMillionTokens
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
    if (parseServiceTier(multiplier.when.service_tier)?.equals !== tier) continue
    if (multiplier.when.date === undefined) {
      cases.push({ cost: scaleModeCost(base, multiplier.factor) })
      break
    }
    const date = parseDate(multiplier.when.date)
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
    const context = parseContext(when.context)
    return (
      Object.keys(when).length === (base.tier ? 2 : 1) &&
      parseServiceTier(when.service_tier)?.equals === tier &&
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

// ISO dates (YYYY-MM-DD), which compare as strings.
type DateRange = {
  readonly lt?: string
  readonly lte?: string
  readonly gt?: string
  readonly gte?: string
}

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
  const slash = value.indexOf("/")
  const kind = slash === -1 ? value : value.slice(0, slash)
  return kind === "text" || kind === "image" || kind === "audio" || kind === "video" ? kind : value
}

function modalities(values: readonly string[]) {
  if (values.length === 0) return []
  if (values.length === 1) return [modality(values[0])]
  const result: string[] = []
  for (let i = 0; i < values.length; i++) {
    const mapped = modality(values[i])
    if (!result.includes(mapped)) result.push(mapped)
  }
  return result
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
  releaseDates?: Map<string, number>,
): Model.Info {
  const model = source.model
  // Per model, so it never merges into a model that overrides to a different package. Compatible
  // packages are told the real host, so requests and saved provider state carry its ID.
  const hasBaseURL = source.route.baseURL !== undefined && source.route.baseURL !== provider.baseURL
  const isCompat = source.route.package !== undefined && COMPATIBLE.has(source.route.package)
  const reqSettings = input.request?.settings
  const settings =
    hasBaseURL || isCompat || reqSettings
      ? {
          ...(hasBaseURL ? { baseURL: source.route.baseURL } : {}),
          ...(isCompat ? { provider: providerID } : {}),
          ...reqSettings,
        }
      : undefined
  const resolvedCost = input.cost ?? cost(model.cost)
  return {
    id,
    modelID: model.id as Model.ID,
    providerID,
    type: model.type,
    name: input.name ?? model.name,
    compatibility: source.route.compatibility,
    family: model.family ? (model.family as Model.Family) : undefined,
    package: source.route.package !== provider.packageName ? source.route.package : undefined,
    settings: settings && Object.keys(settings).length > 0 ? settings : undefined,
    capabilities: {
      tools: model.capabilities.tools.supported,
      ...(source.route.freeform && { freeform: source.route.freeform }),
      input: modalities(model.modalities.input),
      output: modalities(model.modalities.output),
      temperature: model.capabilities.temperature,
    },
    variants: input.variants ? [...input.variants] : [],
    ...(input.speed ? { experimental: { speed: input.speed } } : {}),
    time: { released: released(model.release_date, releaseDates) },
    cost: resolvedCost.map((item) => ({
      ...item,
      tier: item.tier && { ...item.tier },
      cache: { ...item.cache },
    })),
    status: parseStatus(model.status),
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
const decodeCatalogSchema = Schema.decodeUnknownEffect(CatalogJson)

function parseJsonRecord(text: string): Record<string, unknown> | undefined {
  try {
    const parsed: unknown = JSON.parse(text)
    return isRecord(parsed) ? parsed : undefined
  } catch {
    return undefined
  }
}

const decodeCatalog = (text: string) =>
  Effect.suspend(() => {
    const parsed = parseJsonRecord(text)
    if (parsed) return Effect.succeed(parsed)
    return decodeCatalogSchema(text)
  })

type CacheMetaEntry = {
  readonly updatedAt: number
  readonly digest?: string
  readonly etag?: string
  readonly buildVersion?: string
}

type CompiledCachePayload = {
  readonly base: string
  readonly speeds: string
  readonly dateCosts: {
    readonly base: readonly DateCost[]
    readonly speeds: readonly DateCost[]
  }
}

type CompiledCacheEntry = CacheMetaEntry & {
  readonly compiled: CompiledCachePayload
}

type LegacyCacheEntry = CacheMetaEntry & {
  readonly body: Record<string, unknown>
}

function parseCacheMeta(value: unknown): CacheMetaEntry | undefined {
  if (!isRecord(value) || !isFiniteNumber(value.updatedAt)) return undefined
  if (!isOptionalString(value.digest) || !isOptionalString(value.etag) || !isOptionalString(value.buildVersion))
    return undefined
  return {
    updatedAt: value.updatedAt,
    ...(value.digest !== undefined ? { digest: value.digest } : {}),
    ...(value.etag !== undefined ? { etag: value.etag } : {}),
    ...(value.buildVersion !== undefined ? { buildVersion: value.buildVersion } : {}),
  }
}

function parseCompiledCache(value: unknown): CompiledCacheEntry | undefined {
  const meta = parseCacheMeta(value)
  if (!meta || !isRecord(value)) return undefined
  const compiled = value.compiled
  if (!isRecord(compiled) || typeof compiled.base !== "string" || typeof compiled.speeds !== "string") return undefined
  const dateCosts = compiled.dateCosts
  if (!isRecord(dateCosts) || !Array.isArray(dateCosts.base) || !Array.isArray(dateCosts.speeds)) return undefined
  return {
    ...meta,
    compiled: {
      base: compiled.base,
      speeds: compiled.speeds,
      dateCosts: {
        base: dateCosts.base as readonly DateCost[],
        speeds: dateCosts.speeds as readonly DateCost[],
      },
    },
  }
}

function parseLegacyCache(value: unknown): LegacyCacheEntry | undefined {
  const meta = parseCacheMeta(value)
  if (!meta || !isRecord(value) || typeof value.body !== "string") return undefined
  const body = parseJsonRecord(value.body)
  if (!body) return undefined
  return { ...meta, body }
}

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

const asBuffer = (bytes: Uint8Array) => Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength)

function gunzipJsonSync(input: string): { readonly hit: true; readonly value: unknown } | { readonly hit: false } {
  const bytes = Buffer.from(input, "base64")
  if (typeof Bun !== "undefined") return { hit: true, value: JSON.parse(asBuffer(Bun.gunzipSync(bytes)).toString("utf8")) }
  const zlib = globalThis.process?.getBuiltinModule?.("node:zlib")
  if (zlib) return { hit: true, value: JSON.parse(zlib.gunzipSync(bytes).toString("utf8")) }
  return { hit: false }
}

async function gunzipJsonStream(input: string): Promise<unknown> {
  const bytes = Buffer.from(input, "base64")
  const stream = new Blob([new Uint8Array(bytes)]).stream().pipeThrough(new DecompressionStream("gzip"))
  return new Response(stream).json()
}

function gunzipJsonOption(input: string): Effect.Effect<unknown | undefined> {
  return Effect.suspend(() => {
    try {
      const sync = gunzipJsonSync(input)
      if (sync.hit) return Effect.succeed(sync.value)
    } catch {
      return Effect.succeed(undefined)
    }
    return Effect.tryPromise(() => gunzipJsonStream(input)).pipe(Effect.orElseSucceed(() => undefined))
  })
}

async function gunzipJson(input: string): Promise<unknown> {
  const sync = gunzipJsonSync(input)
  if (sync.hit) return sync.value
  return gunzipJsonStream(input)
}

function gzipJson(value: unknown): Effect.Effect<string> {
  return Effect.suspend(() => {
    const json = JSON.stringify(value)
    if (typeof Bun !== "undefined")
      return Effect.succeed(asBuffer(Bun.gzipSync(Buffer.from(json, "utf8"), { level: 6 })).toString("base64"))
    const zlib = globalThis.process?.getBuiltinModule?.("node:zlib")
    if (zlib) return Effect.succeed(zlib.gzipSync(json, { level: 6 }).toString("base64"))
    return Effect.promise(async () => {
      const stream = new Blob([json]).stream().pipeThrough(new CompressionStream("gzip"))
      return Buffer.from(await new Response(stream).arrayBuffer()).toString("base64")
    })
  })
}

const compilePair = Effect.fnUntraced(function* (pair: NormalizedPair) {
  const base = yield* gzipJson(pair.base)
  const speeds = pair.speedDiffs.length > 0 ? yield* gzipJson(pair.speedDiffs) : ""
  return { base, speeds, dateCosts: pair.dateCosts } satisfies CompiledCachePayload
})

function mergeSpeedDiffs(baseSnapshots: readonly Snapshot[], diffs: readonly SpeedDiff[]): readonly Snapshot[] {
  if (diffs.length === 0) return baseSnapshots
  const byID = new Map<string, SpeedDiff>()
  for (const diff of diffs) byID.set(diff.id, diff)
  const seen = new Set<string>()
  const merged = baseSnapshots.map((snapshot) => {
    seen.add(snapshot.info.id)
    const diff = byID.get(snapshot.info.id)
    if (!diff) return snapshot
    if ("snapshot" in diff) return diff.snapshot
    const models = diff.models.map((item) => (typeof item === "number" ? snapshot.models[item] : item))
    return { ...snapshot, models }
  })
  for (const diff of diffs) {
    if (!seen.has(diff.id) && "snapshot" in diff) merged.push(diff.snapshot)
  }
  return merged
}

function mergeProviderDiffs(baseSnapshots: readonly Snapshot[], diffSnapshots: readonly Snapshot[]): readonly Snapshot[] {
  const overrides = new Map(diffSnapshots.map((snapshot) => [snapshot.info.id, snapshot]))
  const seen = new Set(baseSnapshots.map((snapshot) => snapshot.info.id))
  return [
    ...baseSnapshots.map((snapshot) => overrides.get(snapshot.info.id) ?? snapshot),
    ...diffSnapshots.filter((snapshot) => !seen.has(snapshot.info.id)),
  ]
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
  if (byProvider.size === 0) return snapshots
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
  Effect.suspend(() => {
    const syncBase = gunzipJsonSync(compiled.base)
    if (syncBase.hit) {
      const baseSnapshots = syncBase.value as readonly Snapshot[]
      if (!speeds || !compiled.speeds)
        return Effect.succeed(applyDateCosts(baseSnapshots, compiled.dateCosts[speeds ? "speeds" : "base"], today))
      const syncDiff = gunzipJsonSync(compiled.speeds)
      if (syncDiff.hit)
        return Effect.succeed(
          applyDateCosts(mergeProviderDiffs(baseSnapshots, syncDiff.value as readonly Snapshot[]), compiled.dateCosts.speeds, today),
        )
    }
    return Effect.promise(async () => {
      const [base, diff] =
        speeds && compiled.speeds
          ? await Promise.all([gunzipJson(compiled.base), gunzipJson(compiled.speeds)])
          : [await gunzipJson(compiled.base), undefined]
      const baseSnapshots = base as readonly Snapshot[]
      if (!speeds || !diff) return applyDateCosts(baseSnapshots, compiled.dateCosts[speeds ? "speeds" : "base"], today)
      return applyDateCosts(mergeProviderDiffs(baseSnapshots, diff as readonly Snapshot[]), compiled.dateCosts.speeds, today)
    })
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
  baseRaw?: readonly Snapshot[]
  readonly values: Map<boolean, readonly Snapshot[]>
} = { values: new Map() }

const bundledSnapshot = (speeds: boolean) =>
  Effect.gen(function* () {
    const day = utcDay()
    if (bundledCache.day !== day) {
      bundledCache.day = day
      bundledCache.values.clear()
    }
    const cached = bundledCache.values.get(speeds)
    if (cached) return cached
    const { bundled } = yield* Effect.promise(() => import("./models-dev/bundled.js"))
    if (typeof bundled === "string") {
      const catalog = yield* decodeCatalog(bundled)
      const pair = yield* normalizePair(catalog)
      const base = applyDateCosts(pair.base, pair.dateCosts.base, day)
      const withSpeeds = applyDateCosts(pair.speeds, pair.dateCosts.speeds, day)
      bundledCache.values.set(false, base)
      bundledCache.values.set(true, withSpeeds)
      return speeds ? withSpeeds : base
    }
    const baseRaw =
      bundledCache.baseRaw ?? ((yield* Effect.promise(() => gunzipJson(bundled.base))) as readonly Snapshot[])
    bundledCache.baseRaw = baseRaw
    if (!speeds || !bundled.speeds) {
      const result = applyDateCosts(baseRaw, bundled.dateCosts[speeds ? "speeds" : "base"], day)
      bundledCache.values.set(speeds, result)
      return result
    }
    const diff = (yield* Effect.promise(() => gunzipJson(bundled.speeds))) as readonly Snapshot[]
    const result = applyDateCosts(mergeProviderDiffs(baseRaw, diff), bundled.dateCosts.speeds, day)
    bundledCache.values.set(true, result)
    return result
  })

// Versioned so an entry cached for another catalog query or format is never misread: v1 was the v1 API,
// v2 had no realtime models, v3 no embedding or transcription models, v4 stored raw JSON text,
// v5 stores pre-normalized gzipped snapshots with index-referenced speed diffs.
const cacheKey = (source: string) =>
  source === defaultSource ? "models-dev:v5:catalog" : `models-dev:v5:catalog:${Hash.fast(source)}`

const legacyV4Key = (key: string) => key.replace("models-dev:v5:", "models-dev:v4:")

const earlierKeys = (key: string) =>
  ["models-dev:", "models-dev:v2:", "models-dev:v3:"].map((prefix) => key.replace("models-dev:v5:", prefix))

// Track which (KV instance, key) pairs have already purged v1-v3 entries so cold Location builds
// don't repeat 6 DELETE statements on every startup.
const cleanedLegacy = new WeakMap<KV.Interface, Set<string>>()

// Bump when catalog normalization or compiled v5 cache layout changes without an app.version bump.
const NORMALIZER_REVISION = 1

export const bodyDigest = (text: string) => Hash.sha256(text)

const metaEntry = (updatedAt: number, digest?: string, etag?: string, buildVersion?: string): CacheMetaEntry => ({
  updatedAt,
  ...(digest ? { digest } : {}),
  ...(etag ? { etag } : {}),
  ...(buildVersion ? { buildVersion } : {}),
})

type SharedPayload =
  | {
      readonly kind: "compiled"
      readonly baseRaw: readonly Snapshot[]
      readonly speedsEncoded: string
      readonly dateCosts: CompiledCachePayload["dateCosts"]
    }
  | {
      readonly kind: "normalized"
      readonly baseRaw: readonly Snapshot[]
      readonly speedsRaw: readonly Snapshot[]
      readonly dateCosts: CompiledCachePayload["dateCosts"]
    }

type SharedLoad = SharedPayload & { readonly remaining: Set<boolean> }

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      const bus = yield* Bus.Service
      const app = yield* App.Service
      const kv = yield* KV.Service
      const rawHttp = yield* HttpClient.HttpClient
      const http = rawHttp.pipe(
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
      const buildVersion = `${app.version}:${NORMALIZER_REVISION}`
      const key = cacheKey(source)
      const metaKey = `${key}:meta`
      const v4Key = legacyV4Key(key)
      const v4MetaKey = `${v4Key}:meta`
      const ttl = Duration.minutes(5)
      const lock = Semaphore.makeUnsafe(1)
      const loadLock = Semaphore.makeUnsafe(1)

      const tryKV = <A>(message: string, effect: Effect.Effect<A>) =>
        effect.pipe(
          Effect.as(true),
          Effect.catchCauseIf(
            (cause) => !Cause.hasInterruptsOnly(cause),
            (cause) => Effect.logWarning(message, { cause }).pipe(Effect.as(false)),
          ),
        )

      // Free the multi-MB rows cached under earlier keys once per KV instance, skipped on v5 warm hits.
      const cleanupEarlier = Effect.fnUntraced(function* () {
        const seen = cleanedLegacy.get(kv)
        if (seen?.has(key)) return
        const next = seen ?? new Set<string>()
        next.add(key)
        cleanedLegacy.set(kv, next)
        yield* Effect.forEach(
          earlierKeys(key),
          (old) => Effect.andThen(kv.remove(old), kv.remove(`${old}:meta`)),
          { discard: true },
        )
      })

      // Hand a refreshed catalog straight to populate() without rereading KV, and share a single
      // cold KV/file load across `speeds = false` and `speeds = true` until both slots read it.
      // `populated` resets each refresh so retired flag slots don't retain `pending`.
      const populated = new Set<boolean>()
      const memory: {
        pending?: {
          readonly baseRaw: readonly Snapshot[]
          readonly speedsRaw: readonly Snapshot[]
          readonly dateCosts: CompiledCachePayload["dateCosts"]
          readonly remaining: Set<boolean>
        }
        shared?: SharedLoad
        meta?: CacheMetaEntry
        refreshEpoch: number
      } = { refreshEpoch: 0 }

      const shareIfNeeded = (speeds: boolean, epoch: number, entry: SharedPayload) => {
        if (epoch !== memory.refreshEpoch || populated.has(!speeds)) return
        memory.shared = { ...entry, remaining: new Set([!speeds]) }
      }

      const consumeShared = Effect.fnUntraced(function* (speeds: boolean, epoch: number) {
        const shared = memory.shared
        if (!shared || !shared.remaining.has(speeds)) return undefined
        shared.remaining.delete(speeds)
        if (shared.remaining.size === 0) memory.shared = undefined
        const day = utcDay()
        if (shared.kind === "normalized") {
          return applyDateCosts(
            speeds ? shared.speedsRaw : shared.baseRaw,
            shared.dateCosts[speeds ? "speeds" : "base"],
            day,
          )
        }
        if (!speeds || !shared.speedsEncoded)
          return applyDateCosts(shared.baseRaw, shared.dateCosts[speeds ? "speeds" : "base"], day)
        const diffs = yield* gunzipJsonOption(shared.speedsEncoded)
        if (!Array.isArray(diffs)) {
          if (epoch === memory.refreshEpoch) {
            yield* kv.remove(key)
            yield* kv.remove(metaKey)
          }
          return undefined
        }
        return applyDateCosts(mergeSpeedDiffs(shared.baseRaw, diffs as readonly SpeedDiff[]), shared.dateCosts.speeds, day)
      })

      const writeCompiledEntry = Effect.fnUntraced(function* (
        compiled: CompiledCachePayload,
        entry: CacheMetaEntry,
        removeLegacyV4 = false,
      ) {
        yield* cleanupEarlier()
        const ok = yield* tryKV(
          "Failed to cache models.dev catalog",
          kv
            .set(key, {
              updatedAt: entry.updatedAt,
              ...(entry.digest ? { digest: entry.digest } : {}),
              ...(entry.buildVersion ? { buildVersion: entry.buildVersion } : {}),
              compiled,
            } as KV.Value)
            .pipe(Effect.andThen(kv.set(metaKey, entry as KV.Value))),
        )
        if (ok && removeLegacyV4) {
          yield* tryKV("Failed to remove legacy models.dev catalog", Effect.andThen(kv.remove(v4Key), kv.remove(v4MetaKey)))
        }
        return ok
      })

      const loadFromCache = Effect.fnUntraced(function* (speeds: boolean, epoch: number, holdsLock = false) {
        if (!useKV) return undefined
        const value = yield* kv.get(key)
        if (value !== undefined) {
          const cached = parseCompiledCache(value)
          if (cached && cached.buildVersion === buildVersion) {
            const baseParsed = yield* gunzipJsonOption(cached.compiled.base)
            if (Array.isArray(baseParsed)) {
              const baseRaw = baseParsed as readonly Snapshot[]
              const day = utcDay()
              if (!speeds || !cached.compiled.speeds) {
                shareIfNeeded(speeds, epoch, {
                  kind: "compiled",
                  baseRaw,
                  speedsEncoded: cached.compiled.speeds,
                  dateCosts: cached.compiled.dateCosts,
                })
                return applyDateCosts(baseRaw, cached.compiled.dateCosts[speeds ? "speeds" : "base"], day)
              }
              const diffsParsed = yield* gunzipJsonOption(cached.compiled.speeds)
              if (Array.isArray(diffsParsed)) {
                shareIfNeeded(speeds, epoch, {
                  kind: "compiled",
                  baseRaw,
                  speedsEncoded: "",
                  dateCosts: cached.compiled.dateCosts,
                })
                return applyDateCosts(
                  mergeSpeedDiffs(baseRaw, diffsParsed as readonly SpeedDiff[]),
                  cached.compiled.dateCosts.speeds,
                  day,
                )
              }
            }
          }
          if (epoch === memory.refreshEpoch) {
            yield* kv.remove(key)
            yield* kv.remove(metaKey)
          }
        }

        // Only check legacy v1-v3 cleanup and lazy v4 migration when v5 is absent.
        yield* cleanupEarlier()
        const legacyValue = yield* kv.get(v4Key)
        if (legacyValue === undefined) return undefined
        const legacy = parseLegacyCache(legacyValue)
        if (!legacy) {
          yield* kv.remove(v4Key)
          yield* kv.remove(v4MetaKey)
          return undefined
        }
        const pair = yield* normalizePair(legacy.body)
        const compiled = yield* compilePair(pair)
        const legacyMeta = parseCacheMeta(yield* kv.get(v4MetaKey))
        const entry = metaEntry(
          legacyMeta?.updatedAt ?? legacy.updatedAt,
          legacy.digest ?? legacyMeta?.digest,
          legacy.etag ?? legacyMeta?.etag,
          buildVersion,
        )
        // Guard lazy v4->v5 migration under `lock` so a concurrent refresh cannot be overwritten by stale v4 data.
        const migrate = Effect.gen(function* () {
          if (epoch !== memory.refreshEpoch) return
          if ((yield* kv.get(key)) !== undefined) return
          yield* writeCompiledEntry(compiled, entry, true)
        })
        yield* holdsLock ? migrate : lock.withPermit(migrate)
        shareIfNeeded(speeds, epoch, {
          kind: "normalized",
          baseRaw: pair.base,
          speedsRaw: pair.speeds,
          dateCosts: pair.dateCosts,
        })
        const day = utcDay()
        return applyDateCosts(speeds ? pair.speeds : pair.base, pair.dateCosts[speeds ? "speeds" : "base"], day)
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

      // Best-effort: a cache-write failure must never kill catalog population
      // (Durable Object SQLite caps values below the full catalog size); a boot
      // without a cache hit just refetches.
      const writeCache = Effect.fn("ModelsDev.writeCache")(function* (
        compiled: CompiledCachePayload,
        etag: string | undefined,
        digest: string,
        removeLegacyV4 = false,
      ) {
        const entry = metaEntry(yield* Clock.currentTimeMillis, digest, etag, buildVersion)
        const ok = yield* writeCompiledEntry(compiled, entry, removeLegacyV4)
        memory.meta = ok ? undefined : entry
      })

      const populate = Effect.fn("ModelsDev.populate")(function* (speeds: boolean) {
        return yield* loadLock.withPermit(
          Effect.gen(function* () {
            const epoch = memory.refreshEpoch
            populated.add(speeds)
            if (options?.file) {
              const sharedFile = yield* consumeShared(speeds, epoch)
              if (sharedFile) return sharedFile
              const fromFile = yield* fs.readJson(options.file).pipe(
                Effect.flatMap(Schema.decodeUnknownEffect(Catalog)),
                Effect.orElseSucceed(() => undefined),
              )
              if (fromFile) {
                const pair = yield* normalizePair(fromFile)
                shareIfNeeded(speeds, epoch, {
                  kind: "normalized",
                  baseRaw: pair.base,
                  speedsRaw: pair.speeds,
                  dateCosts: pair.dateCosts,
                })
                const day = utcDay()
                return applyDateCosts(speeds ? pair.speeds : pair.base, pair.dateCosts[speeds ? "speeds" : "base"], day)
              }
            }
            if (useKV && memory.pending) {
              const pending = memory.pending
              pending.remaining.delete(speeds)
              if (pending.remaining.size === 0) memory.pending = undefined
              const day = utcDay()
              return applyDateCosts(
                speeds ? pending.speedsRaw : pending.baseRaw,
                pending.dateCosts[speeds ? "speeds" : "base"],
                day,
              )
            }
            const shared = yield* consumeShared(speeds, epoch)
            if (shared) return shared
            const cached = yield* loadFromCache(speeds, epoch)
            if (cached) return cached
            const bundled = options?.snapshot === false ? undefined : yield* bundledSnapshot(speeds)
            if (bundled) return bundled
            if (!fetch) return []
            return yield* lock.withPermit(
              Effect.gen(function* () {
                const lockedEpoch = memory.refreshEpoch
                if (useKV && memory.pending) {
                  const pending = memory.pending
                  pending.remaining.delete(speeds)
                  if (pending.remaining.size === 0) memory.pending = undefined
                  const day = utcDay()
                  return applyDateCosts(
                    speeds ? pending.speedsRaw : pending.baseRaw,
                    pending.dateCosts[speeds ? "speeds" : "base"],
                    day,
                  )
                }
                const stored = yield* loadFromCache(speeds, lockedEpoch, true)
                if (stored) return stored
                const response = yield* fetchApi()
                if (!response) return []
                const decoded = yield* decodeCatalog(response.text)
                if (Object.keys(decoded).length === 0) return []
                const pair = yield* normalizePair(decoded)
                const compiled = yield* compilePair(pair)
                yield* writeCache(compiled, response.etag, bodyDigest(response.text))
                shareIfNeeded(speeds, lockedEpoch, {
                  kind: "normalized",
                  baseRaw: pair.base,
                  speedsRaw: pair.speeds,
                  dateCosts: pair.dateCosts,
                })
                const day = utcDay()
                return applyDateCosts(speeds ? pair.speeds : pair.base, pair.dateCosts[speeds ? "speeds" : "base"], day)
              }),
            )
          }),
        )
      }, Effect.orDie)

      const caches = yield* Effect.forEach([false, true], (speeds) =>
        Effect.cachedInvalidateWithTTL(populate(speeds), Duration.infinity),
      )
      const get = (speeds = false) => caches[Number(speeds)][0]

      const readStoredMeta = Effect.fnUntraced(function* () {
        if (memory.meta) return { meta: memory.meta, fromLegacy: false }
        const v5Meta = parseCacheMeta(yield* kv.get(metaKey))
        if (v5Meta) return { meta: v5Meta, fromLegacy: false }
        const v5 = parseCacheMeta(yield* kv.get(key))
        if (v5) return { meta: v5, fromLegacy: false }
        const v4Meta = parseCacheMeta(yield* kv.get(v4MetaKey))
        if (v4Meta) return { meta: v4Meta, fromLegacy: true }
        const v4 = parseCacheMeta(yield* kv.get(v4Key))
        if (v4) return { meta: v4, fromLegacy: true }
        return { meta: undefined, fromLegacy: false }
      })

      const refresh = Effect.fn("ModelsDev.refresh")(function* (force = false) {
        yield* lock
          .withPermit(
            Effect.gen(function* () {
              const { meta: stored, fromLegacy } = yield* readStoredMeta()
              const versionMatches = fromLegacy || stored?.buildVersion === buildVersion
              if (
                !force &&
                stored &&
                versionMatches &&
                (yield* Clock.currentTimeMillis) - stored.updatedAt < Duration.toMillis(ttl)
              )
                return
              // Only revalidate with ETag when a digest backs the cached body and buildVersion matches,
              // so a 304 can't preserve an empty or outdated pre-normalized cache.
              const response = yield* fetchApi(!force && versionMatches && stored?.digest ? stored.etag : undefined)
              const digest = response && bodyDigest(response.text)
              // Skip invalidation and Refreshed for a byte-identical or 304 response when buildVersion matches.
              if (!force && stored && versionMatches && (!response || stored.digest === digest)) {
                memory.refreshEpoch += 1
                memory.pending = undefined
                memory.shared = undefined
                const entry = metaEntry(
                  yield* Clock.currentTimeMillis,
                  stored.digest,
                  response?.etag ?? stored.etag,
                  fromLegacy ? undefined : buildVersion,
                )
                if (memory.meta) {
                  memory.meta = entry
                  return
                }
                yield* tryKV(
                  "Failed to cache models.dev metadata",
                  kv.set(fromLegacy ? v4MetaKey : metaKey, entry as KV.Value),
                )
                return
              }
              if (!response) return
              const catalog = yield* decodeCatalog(response.text)
              if (Object.keys(catalog).length === 0) {
                yield* Effect.logWarning("Ignored empty models.dev catalog")
                return
              }
              const pair = yield* normalizePair(catalog)
              const compiled = yield* compilePair(pair)
              yield* writeCache(compiled, response.etag, digest ?? bodyDigest(response.text), fromLegacy)
              memory.refreshEpoch += 1
              memory.pending = {
                baseRaw: pair.base,
                speedsRaw: pair.speeds,
                dateCosts: pair.dateCosts,
                remaining: new Set(populated),
              }
              memory.shared = undefined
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
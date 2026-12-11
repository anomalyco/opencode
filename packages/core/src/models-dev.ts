import { Cause, Clock, Context, Duration, Effect, Layer, Option, Result, Schedule, Schema, Semaphore } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { ModelsDev } from "@opencode/schema/models-dev"
import { Money } from "@opencode/schema/money"
import { App } from "./app.js"
import { bytesToBase64 } from "@opencode/util/base64"
import { Hash } from "@opencode/util/hash"
import { FSUtil } from "@opencode/util/fs-util"
import { Bus } from "./bus.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { Model } from "./model.js"
import { Provider } from "./provider.js"
import { ProviderPackages } from "./provider-packages.js"
import { Variant } from "./variant.js"
import { KV } from "./kv.js"
import { bundled } from "./models-dev/bundled.js"
import { routeModel, shouldPreferRecommended, tierRequest, type PackagedRoute, type Route } from "./models-dev/route.js"
import {
  type CachePrices,
  type CacheWrite,
  Catalog,
  type DateCost,
  DateCostSchema,
  type DateRange,
  type Factor,
  OPENAI_SUBSCRIPTIONS,
  type SourceCost,
  type SourceMode,
  type SourceModel,
  TYPES,
  decodeCatalog,
  decodeContext,
  decodeDate,
  decodeMode,
  decodeModel,
  decodeProvider,
  decodeServiceTier,
  decodeStatus,
  decodeSubscription,
  entries,
  isModelType,
} from "./models-dev/schema.js"
import { isV1, toV2 } from "./models-dev/v1.js"

export type { DateCost } from "./models-dev/schema.js"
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
  /** On `openai` only: the model IDs (modes included) each ChatGPT subscription sign-in can use; see `OPENAI_SUBSCRIPTIONS`. */
  readonly subscriptions?: Readonly<Record<string, readonly string[]>>
}

const normalize = Effect.fnUntraced(function* (catalog: Record<string, unknown>, dateCosts?: DateCost[]) {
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
    if (!item || (OPENAI_SUBSCRIPTIONS as readonly string[]).includes(item.id)) return []
    const providerID = Provider.ID.make(item.id)
    const prefer = shouldPreferRecommended(providerID)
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
      const target = model && isModelType(model.type) ? routeModel(providerID, model, model.type, unknown, prefer) : undefined
      return model && target ? [{ model, route: target }] : []
    })
    if (sources.length === 0) return []
    // v2 lists APIs per model, so the provider defaults are what most of its models use. A model that
    // builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
    const packaged = sources.filter(
      (source): source is { readonly model: SourceModel; readonly route: PackagedRoute } => source.route.kind === "packaged",
    )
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
    const build = (speeds: boolean) =>
      sources.flatMap((source) => {
        const baseCost = cost(source.model.cost)
        const id = Model.ID.make(source.model.id)
        // The base model's dated cases are added once, with the first list: the speeds list has the same base models.
        const promotion =
          speeds && dateCosts ? undefined : basePromotion(providerID, id, source.model, baseCost, today, dateCosts)
        const base = modelInfo(providerID, { packageName, baseURL }, id, source, { cost: baseCost, promotion })
        if (source.route.kind !== "packaged") return [base]
        const routePackage = source.route.package
        const variants = Variant.resolve(
          { ...base, package: routePackage },
          Variant.supports(source.model.capabilities.reasoning),
        )
        const modes = entries(source.model.experimental?.modes, decodeMode)
        // Each service tier is a model of its own ("gpt-5.5-fast"), marked as a speed of this one. Only the request
        // code of an @opencode/ai package knows where a tier goes in the request.
        const tiers =
          speeds && !Provider.isAISDK(routePackage)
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
    const speeds = build(true)
    return [
      {
        info,
        models,
        // Only providers with a model served at other speeds carry the second list.
        ...(speeds.some((model) => model.experimental?.speed) ? { speeds } : {}),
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
): Priced {
  const [baseDefault, ...baseTiers] = base
  if (mode.cost) return { cost: [cost(mode.cost)[0], ...baseTiers] }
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

const nextDay = (day: string) => new Date(Date.parse(`${day}T00:00:00Z`) + 86_400_000).toISOString().slice(0, 10)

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
    readonly promotion?: Model.Promotion
  } = {},
): Model.Info {
  const model = source.model
  const packaged = source.route.kind === "packaged" ? source.route : undefined
  // Per model, so it never merges into a model that overrides to a different package. Compatible
  // packages are told the real host, so requests and saved provider state carry its ID.
  const settings = {
    ...(source.route.baseURL !== undefined && source.route.baseURL !== provider.baseURL
      ? { baseURL: source.route.baseURL }
      : {}),
    ...(ProviderPackages.injectsProviderID(packaged?.package) ? { provider: providerID } : {}),
    ...input.request?.settings,
  }
  return {
    id,
    modelID: Model.ID.make(model.id),
    providerID,
    type: model.type,
    name: input.name ?? model.name,
    compatibility: packaged?.compatibility,
    family: model.family ? Model.Family.make(model.family) : undefined,
    package: packaged?.package !== provider.packageName ? packaged?.package : undefined,
    settings: Object.keys(settings).length === 0 ? undefined : settings,
    capabilities: {
      tools: model.capabilities.tools.supported,
      ...(packaged?.freeform && { freeform: packaged.freeform }),
      input: modalities(model.modalities.input),
      output: modalities(model.modalities.output),
      temperature: model.capabilities.temperature,
    },
    variants: [...(input.variants ?? [])],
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

/**
 * One cached catalog serves every view: with `speeds`, a provider's models are the list that offers its service tiers
 * as speeds of a model; without `promotions`, no model says it is on offer.
 */
export const view = (snapshots: readonly Snapshot[], speeds: boolean, promotions = false): readonly Snapshot[] =>
  snapshots.map(({ speeds: models, ...snapshot }) => {
    const listed = speeds && models ? models : snapshot.models

    return {
      ...snapshot,
      models: promotions ? listed : listed.map((model) => (model.experimental?.promotion ? unpromoted(model) : model)),
    }
  })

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
// realtime models, v3 no embedding or transcription models, v4 stored raw JSON bodies, v5 had no speeds, v6 no promotions.
const cacheKey = (source: string) =>
  source === defaultSource ? "models-dev:v7:catalog" : `models-dev:v7:catalog:${Hash.fast(source)}`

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
        ["models-dev:", "models-dev:v2:", "models-dev:v3:", "models-dev:v4:", "models-dev:v5:", "models-dev:v6:"].map(
          (prefix) => key.replace("models-dev:v7:", prefix),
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
        const value = yield* kv.get(key)
        if (value === undefined) return
        const cached = Schema.decodeUnknownOption(Cache)(value)
        if (Option.isNone(cached) || cached.value.version !== app.version) {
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
            if (Object.keys(catalog).length === 0) return []
            const dateCosts: DateCost[] = []
            const snapshots = yield* normalize(catalog, dateCosts)
            yield* writeCache(snapshots, dateCosts, response.etag, bodyDigest(response.text))
            return applyDateCosts(snapshots, dateCosts, utcDay())
          }),
        )
      }, Effect.orDie)

      const [cached, invalidate] = yield* Effect.cachedInvalidateWithTTL(populate(), Duration.infinity)
      const get = (speeds = false, promotions = false) =>
        cached.pipe(Effect.map((snapshots) => view(snapshots, speeds, promotions)))

      const refresh = Effect.fn("ModelsDev.refresh")(function* (force = false) {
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
              if (Object.keys(catalog).length === 0) {
                yield* Effect.logWarning("Ignored empty models.dev catalog")
                return
              }
              const dateCosts: DateCost[] = []
              const snapshots = yield* normalize(catalog, dateCosts)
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

import { Effect, Option, Result } from "effect"
import { Model } from "../model.js"
import { Provider } from "../provider.js"
import { ProviderPackages } from "../provider-packages.js"
import { Variant } from "../variant.js"
import { basePromotion, cost, modeCost, promoted, utcDay } from "./cost.js"
import { routeModel, shouldPreferRecommended, tierRequest, type PackagedRoute, type Route } from "./route.js"
import {
  type DateCost,
  OPENAI_SUBSCRIPTIONS,
  type SourceMode,
  type SourceModel,
  type SourceProvider,
  decodeMode,
  decodeModel,
  decodeProvider,
  decodeStatus,
  decodeSubscription,
  entries,
  isModelType,
} from "./schema.js"
import { isV1, toV2 } from "./v1.js"

/** A realtime model that answers in speech and calls tools, by the API it speaks (`live`, `realtime`...). */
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

// The service tiers models.dev names, slowest first. Any other tier counts as faster than the standard one.
const TIERS = ["standby", "flex", "priority", "fast", "ultrafast"]
const SLOWER = new Set(["standby", "flex"])
const tierRank = (tier: string) => (TIERS.includes(tier) ? TIERS.indexOf(tier) : TIERS.length)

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

export const normalizeCatalog = Effect.fnUntraced(function* (
  catalog: Record<string, unknown>,
  collectDateCosts = false,
) {
  const failed: { readonly model: string; readonly issue: unknown }[] = []
  const unknown = new Set<string>()
  const dateCosts = new Map<string, DateCost>()
  const today = utcDay()
  const source = isV1(catalog) ? toV2(catalog) : catalog
  const subscriptions = extractSubscriptions(source)
  const snapshots = Object.values(source).flatMap((value) => {
    const item = Option.getOrUndefined(decodeProvider(value))
    if (!item || (OPENAI_SUBSCRIPTIONS as readonly string[]).includes(item.id)) return []
    const normalized = normalizeProvider(item, subscriptions, today, collectDateCosts, failed, unknown)
    if (!normalized) return []
    for (const entry of normalized.dateCosts) {
      dateCosts.set(`${entry.providerID}\0${entry.modelID}`, entry)
    }
    return [normalized.snapshot]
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
  return {
    snapshots: snapshots as readonly Snapshot[],
    dateCosts: Array.from(dateCosts.values()),
  }
})

function extractSubscriptions(source: Record<string, unknown>) {
  return Object.fromEntries(
    OPENAI_SUBSCRIPTIONS.flatMap((id) => {
      const list = Option.getOrUndefined(decodeSubscription(source[id]))
      if (!list) return []
      const ids = Object.values(list.models).flatMap((model) => [
        model.id,
        ...Object.keys(model.experimental?.modes ?? {}).map((mode) => `${model.id}-${mode}`),
      ])
      return [[id, ids] as const]
    }),
  )
}

function extractVoice(model: SourceModel): VoiceModel | undefined {
  // Translation and streaming models are realtime too, but don't answer in speech or call tools.
  const api = model.type === "realtime" ? Object.keys(model.api)[0] : undefined
  const speaks = model.modalities.output.some((output) => output.startsWith("audio"))
  if (!api || !speaks || !model.capabilities.tools.supported || model.status === "deprecated") return undefined
  return { id: model.id, name: model.name, api, releaseDate: model.release_date }
}

type PreparedModel =
  | { readonly kind: "realtime"; readonly base: Model.Info }
  | {
      readonly kind: "packaged"
      readonly id: Model.ID
      readonly source: { readonly model: SourceModel; readonly route: PackagedRoute }
      readonly baseCost: Model.Info["cost"]
      readonly baseWithVariants: Model.Info
      readonly variants: NonNullable<Model.Info["variants"]>
      readonly modes: readonly (readonly [string, SourceMode])[]
      readonly tiers: readonly string[]
      readonly hasSpeeds: boolean
    }

function normalizeProvider(
  item: SourceProvider,
  subscriptions: Readonly<Record<string, readonly string[]>>,
  today: string,
  collectDateCosts: boolean,
  failed: { readonly model: string; readonly issue: unknown }[],
  unknown: Set<string>,
): { readonly snapshot: Snapshot; readonly dateCosts: readonly DateCost[] } | undefined {
  const providerID = Provider.ID.make(item.id)
  const prefer = shouldPreferRecommended(providerID)
  const voices: VoiceModel[] = []
  const sources = Object.entries(item.models).flatMap(([key, value]) => {
    const decoded = decodeModel(value)
    if (Result.isFailure(decoded)) {
      failed.push({ model: `${item.id}/${key}`, issue: decoded.failure })
      return []
    }
    const model = decoded.success
    const voice = extractVoice(model)
    if (voice) voices.push(voice)
    // The fetch already asks for these types, but custom files and v1 catalogs may hold any type.
    const target = isModelType(model.type) ? routeModel(providerID, model, model.type, unknown, prefer) : undefined
    return target ? [{ model, route: target }] : []
  })
  if (sources.length === 0) return undefined

  // v2 lists APIs per model, so the provider defaults are what most of its models use. A model that
  // builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
  const packaged = sources.filter(
    (source): source is { readonly model: SourceModel; readonly route: PackagedRoute } =>
      source.route.kind === "packaged",
  )
  const packageName = mostCommon(packaged.map((source) => source.route.package))
  if (!packageName) return undefined
  const urls = packaged.map((source) => source.route.baseURL)
  const baseURL = urls.every((url) => url !== undefined) ? mostCommon(urls) : undefined
  const defaults = { packageName, baseURL }
  const info = {
    id: providerID,
    name: item.name,
    activation: "auto",
    package: packageName,
    ...(baseURL ? { settings: { baseURL } } : {}),
  } satisfies Provider.Info

  const ids = new Set(sources.map((source) => source.model.id))
  const collected: DateCost[] = []

  // Prepare each base model once: cost, promotion, variants, modes, and sorted service tiers.
  const prepared: PreparedModel[] = sources.map((source) => {
    const baseCost = cost(source.model.cost)
    const id = Model.ID.make(source.model.id)
    const promo = basePromotion(providerID, id, source.model, baseCost, today, collectDateCosts)
    if (promo.dateCost) collected.push(promo.dateCost)
    const base = modelInfo(providerID, defaults, id, source, { cost: baseCost, promotion: promo.promotion })
    if (source.route.kind !== "packaged") return { kind: "realtime", base }
    const variants = Variant.resolve(
      { ...base, package: source.route.package },
      Variant.supports(source.model.capabilities.reasoning),
    )
    const modes = entries(source.model.experimental?.modes, decodeMode)
    // Each service tier is a model of its own ("gpt-5.5-fast"), marked as a speed of this one. Only the request
    // code of an @opencode/ai package knows where a tier goes in the request.
    const tiers = !Provider.isAISDK(source.route.package)
      ? [...(source.model.capabilities.service_tier ?? [])].sort((a, b) => tierRank(a) - tierRank(b))
      : []
    const hasSpeeds =
      tiers.some((tier) => {
        const [key] = modes.find(([modeKey, options]) => (options.service_tier ?? modeKey) === tier) ?? []
        const name = key ?? (tier === "priority" && !tiers.includes("fast") ? "fast" : tier)
        return !ids.has(`${source.model.id}-${name}`)
      }) || modes.some(([mode, options]) => !tiers.includes(options.service_tier ?? mode) && TIERS.includes(mode))
    return {
      kind: "packaged",
      id,
      source: { model: source.model, route: source.route },
      baseCost,
      baseWithVariants: { ...base, variants },
      variants,
      modes,
      tiers,
      hasSpeeds,
    }
  })

  const expand = (speeds: boolean) =>
    prepared.flatMap((item) => {
      if (item.kind === "realtime") return [item.base]
      const activeTiers = speeds ? item.tiers : []
      const speedMeta = (name: string, tier: string) => ({
        name: `${item.source.model.name} ${name.charAt(0).toUpperCase()}${name.slice(1)}`,
        variants: item.variants,
        ...(speeds ? { speed: { base: item.id, id: name, faster: !SLOWER.has(tier) } } : {}),
      })
      return [
        item.baseWithVariants,
        ...activeTiers.flatMap((tier) => {
          // A mode the catalog already lists for the tier keeps its ID ("oci-priority"), so saved IDs still work.
          // Otherwise "priority" is named for what people know it as: fast.
          const [key, mode] = item.modes.find(([modeKey, options]) => (options.service_tier ?? modeKey) === tier) ?? []
          const name = key ?? (tier === "priority" && !activeTiers.includes("fast") ? "fast" : tier)
          const speedID = Model.ID.make(`${item.source.model.id}-${name}`)
          if (ids.has(speedID)) return []
          const priced = modeCost(
            providerID,
            speedID,
            item.source.model,
            item.baseCost,
            tier,
            { cost: mode?.cost },
            today,
            collectDateCosts,
          )
          if (priced.dateCost) collected.push(priced.dateCost)
          return [
            modelInfo(providerID, defaults, speedID, item.source, {
              ...speedMeta(name, tier),
              cost: priced.cost,
              promotion: priced.promotion,
              request: tierRequest(item.source.route.protocol, tier),
            }),
          ]
        }),
        // A mode says how to ask for it itself. models.dev keeps the modes of a service tier for versions that
        // don't read the tiers, so here they only add what the tiers don't cover, such as OpenAI's "pro".
        ...item.modes
          .filter(([mode, options]) => !activeTiers.includes(options.service_tier ?? mode))
          .map(([mode, options]) => {
            const modeID = Model.ID.make(`${item.source.model.id}-${mode}`)
            const priced = modeCost(
              providerID,
              modeID,
              item.source.model,
              item.baseCost,
              mode,
              options,
              today,
              collectDateCosts,
            )
            if (priced.dateCost) collected.push(priced.dateCost)
            return modelInfo(providerID, defaults, modeID, item.source, {
              ...(TIERS.includes(mode)
                ? speedMeta(mode, mode)
                : {
                    name: `${item.source.model.name} ${mode.charAt(0).toUpperCase()}${mode.slice(1)}`,
                    variants: item.variants,
                  }),
              cost: priced.cost,
              promotion: priced.promotion,
              request: options,
            })
          }),
      ]
    })

  const models = expand(false)
  const speeds = prepared.some((item) => item.kind === "packaged" && item.hasSpeeds) ? expand(true) : undefined

  return {
    snapshot: {
      info,
      models,
      // Only providers with a model served at other speeds carry the second list.
      ...(speeds ? { speeds } : {}),
      ...(voices.length > 0 ? { voices } : {}),
      environment: [...item.env],
      ...(providerID === Provider.ID.openai && Object.keys(subscriptions).length > 0 ? { subscriptions } : {}),
    },
    dateCosts: collected,
  }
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

// v2 lists exact MIME types; opencode's capabilities use the broad kind.
function modality(value: string) {
  if (value === "application/pdf") return "pdf"
  const kind = value.split("/")[0]
  return kind === "text" || kind === "image" || kind === "audio" || kind === "video" ? kind : value
}

function modalities(values: readonly string[]) {
  return [...new Set(values.map(modality))]
}
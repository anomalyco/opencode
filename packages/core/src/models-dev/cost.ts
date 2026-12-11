import { Option } from "effect"
import { Money } from "@opencode/schema/money"
import { Model } from "../model.js"
import { Provider } from "../provider.js"
import {
  type CachePrices,
  type CacheWrite,
  type DateCost,
  type DateRange,
  type Factor,
  type SourceCost,
  type SourceMode,
  type SourceModel,
  decodeContext,
  decodeDate,
  decodeServiceTier,
} from "./schema.js"

const zero = Money.USDPerMillionTokens.zero

export const utcDay = () => new Date().toISOString().slice(0, 10)

export function matchesDate(date: DateRange, today: string) {
  return (
    (date.lt === undefined || today < date.lt) &&
    (date.lte === undefined || today <= date.lte) &&
    (date.gt === undefined || today > date.gt) &&
    (date.gte === undefined || today >= date.gte)
  )
}

export type Priced = {
  readonly cost: Model.Info["cost"]
  readonly promotion?: Model.Promotion
  readonly dateCost?: DateCost
}

type DateCase = {
  readonly date?: DateRange
  readonly cost: Model.Info["cost"]
  readonly promotion?: Model.Promotion
}

// Only per-token text prices are kept: per-image, per-second and similar prices have
// no place in opencode's cost yet. Context overrides become tiers; other conditions
// (service tier, time of day...) are left out.
export function cost(input: SourceCost | undefined): Model.Info["cost"] {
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

// A model's own price for a while ("half price until December"). Its price here stays the base price, as it always
// has; the promotion says what models.dev charges against it, and until when.
export function basePromotion(
  providerID: Provider.ID,
  modelID: Model.ID,
  model: SourceModel,
  base: Model.Info["cost"],
  today: string,
  collectDateCosts: boolean,
): { readonly promotion?: Model.Promotion; readonly dateCost?: DateCost } {
  const cases = (model.cost?.multipliers ?? []).flatMap((multiplier) => {
    if (Object.keys(multiplier.when).length !== 1 || multiplier.when.date === undefined) return []
    const date = Option.getOrUndefined(decodeDate(multiplier.when.date))
    return date ? [{ date, cost: scaleModeCost(base, multiplier.factor) }] : []
  })
  if (cases.length === 0) return {}
  const priced = withPromotions([...cases, { cost: base }]).map((item) => ({ ...item, cost: base }))
  if (collectDateCosts) return { dateCost: { providerID, modelID, cases: priced } }
  return { promotion: priced.find((item) => !item.date || matchesDate(item.date, today))?.promotion }
}

// A mode (a speed, or a mode listed as its own model) without its own cost takes the base prices scaled by its
// service tier's multiplier (the mode name by default), or else the tier's own prices, context tiers included. The base
// context tiers are otherwise kept as they are.
export function modeCost(
  providerID: Provider.ID,
  modelID: Model.ID,
  model: SourceModel,
  base: Model.Info["cost"],
  name: string,
  mode: SourceMode,
  today: string,
  collectDateCosts: boolean,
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
  if (dated && collectDateCosts) {
    // Deterministic placeholder in compiled snapshots; runtime applies dateCosts for the current UTC day.
    return { cost: fallback, dateCost: { providerID, modelID, cases: priced } }
  }
  const now = priced.find((item) => !item.date || matchesDate(item.date, today))
  return { cost: now?.cost ?? fallback, promotion: now?.promotion }
}

// The day's promotion, if any, in place of the one a model had.
export function promoted(experimental: Model.Info["experimental"], promotion: Model.Promotion | undefined) {
  const { promotion: _, ...rest } = experimental ?? {}
  const next = promotion ? { ...rest, promotion } : rest
  return Object.keys(next).length > 0 ? next : undefined
}

export function applyDateCosts<
  S extends {
    readonly info: { readonly id: string }
    readonly models: readonly Model.Info[]
    readonly speeds?: readonly Model.Info[]
  },
>(snapshots: readonly S[], overrides: readonly DateCost[], today: string): readonly S[] {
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

const nextDay = (day: string) => {
  const time = Date.parse(`${day}T00:00:00Z`)
  return Number.isFinite(time) ? new Date(time + 86_400_000).toISOString().slice(0, 10) : undefined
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
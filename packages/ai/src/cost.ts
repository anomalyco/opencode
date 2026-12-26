import type { Cost, CostCondition, CostFactor, CostWhen, ModalityCost } from "./schema/options.js"
import type { Usage } from "./schema/events.js"
import { isRecord } from "./utils/record.js"

/** What a request ran with, by models.dev condition key. A rule naming a key with no fact here is skipped. */
export type Facts = { readonly [key: string]: string | number | boolean | undefined }

type Modality = "text" | "image" | "audio" | "video"
type Side = "input" | "output"

/**
 * The USD a call cost by models.dev v2 pricing: matching overrides merge over each side's prices in order, then every
 * matching multiplier scales them. Prices are per million tokens or characters, and per unit otherwise.
 */
export const estimateCost = (cost: Cost, usage: Usage, facts: Facts) => {
  const multipliers = (cost.multipliers ?? []).filter((rule) => matches(rule.when, facts) === true)
  const factor = (path: ReadonlyArray<string>) =>
    multipliers.reduce((product, rule) => product * factorAt(rule.factor, path), 1)
  const media = (["image", "audio", "video"] as const).flatMap((modality) =>
    (["input", "output"] as const).map((side) => price(cost, usage, facts, factor, modality, side)),
  )
  // Tokens a modality prices on its own leave the text count.
  const tokens = (side: Side) =>
    media.filter((item) => item.side === side && item.unit === "token").reduce((sum, item) => sum + item.quantity, 0)
  const text = (["input", "output"] as const).map((side) =>
    price(cost, usage, facts, factor, "text", side, tokens(side)),
  )
  const search = cost.webSearch && override(cost.webSearch, facts)
  return (
    [...text, ...media].reduce((sum, item) => sum + item.usd, 0) +
    ((usage.webSearches ?? 0) * (search?.price ?? 0) * factor(["webSearch", "price"])) / 1000
  )
}

const price = (
  cost: Cost,
  usage: Usage,
  facts: Facts,
  factor: (path: ReadonlyArray<string>) => number,
  modality: Modality,
  side: Side,
  pricedElsewhere = 0,
) => {
  const source: ModalityCost[Side] = cost[modality]?.[side]
  const unit = source?.unit ?? "token"
  if (source === undefined) return { side, unit, quantity: 0, usd: 0 }
  const prices = override(source, facts)
  const perUnit = unit === "token" || unit === "character" ? 1_000_000 : 1
  const at = (amount: number, value: number | undefined, path: ReadonlyArray<string>) =>
    (amount * (value ?? 0) * factor([modality, side, ...path])) / perUnit
  if (modality !== "text" || unit !== "token") {
    const quantity = quantityOf(usage, modality, side, unit)
    return { side, unit, quantity, usd: at(quantity, prices.price, ["price"]) }
  }
  if (side === "output") {
    const reasoning = usage.reasoningTokens ?? 0
    const visible = Math.max(0, (usage.outputTokens ?? 0) - reasoning - pricedElsewhere)
    const reasoningPrice = "reasoning" in prices ? prices.reasoning : undefined
    const usd =
      at(visible, prices.price, ["price"]) +
      at(reasoning, reasoningPrice ?? prices.price, reasoningPrice === undefined ? ["price"] : ["reasoning"])
    return { side, unit, quantity: visible + reasoning, usd }
  }
  const cache = "cache" in prices ? prices.cache : undefined
  const read = usage.cacheReadInputTokens ?? 0
  const write = usage.cacheWriteInputTokens ?? 0
  const fresh = Math.max(0, (usage.nonCachedInputTokens ?? (usage.inputTokens ?? 0) - read - write) - pricedElsewhere)
  const writePrice = cache?.write ?? cache?.explicit?.write
  const ttl = typeof facts.cacheTTL === "string" ? facts.cacheTTL : undefined
  const matchedTTL = typeof writePrice === "object" && ttl !== undefined && Object.hasOwn(writePrice, ttl)
  const usd =
    at(fresh, prices.price, ["price"]) +
    at(read, cache?.read ?? cache?.explicit?.read ?? prices.price, ["cache", "read"]) +
    // Match the request's cache lifetime when listed; otherwise fall back to the first listed lifetime.
    at(
      write,
      typeof writePrice === "object"
        ? matchedTTL
          ? writePrice[ttl]
          : Object.values(writePrice)[0]
        : (writePrice ?? prices.price),
      matchedTTL ? ["cache", "write", ttl] : ["cache", "write"],
    )
  return { side, unit, quantity: fresh + read + write, usd }
}

const quantityOf = (usage: Usage, modality: Modality, side: Side, unit: string) => {
  if (modality === "text")
    return unit === "character" && side === "input" ? (usage.experimental?.inputCharacters ?? 0) : 0
  const meter = usage[modality]?.[side]
  if (unit === "token") return meter?.tokens ?? 0
  if (unit === "image") return (meter && "images" in meter ? meter.images : undefined) ?? 0
  if (unit === "megapixel") return (meter && "megapixels" in meter ? meter.megapixels : undefined) ?? 0
  const seconds = (meter && "seconds" in meter ? meter.seconds : undefined) ?? 0
  if (unit === "second") return seconds
  if (unit === "minute") return seconds / 60
  return 0
}

// Matching overrides merge field by field, nested objects included, in order.
const override = <Prices extends { readonly overrides?: ReadonlyArray<{ readonly when: CostWhen }> }>(
  prices: Prices,
  facts: Facts,
): Prices =>
  (prices.overrides ?? [])
    .filter((item) => matches(item.when, facts) === true)
    .reduce((merged, item) => merge(merged, item), prices)

// `Object.fromEntries` can't carry `A`'s keys back to the type.
const merge = <A extends object>(base: A, patch: object): A => {
  const left = new Map<string, unknown>(Object.entries(base))
  const right = new Map<string, unknown>(Object.entries(patch))
  return Object.fromEntries(
    [...left.keys(), ...right.keys()].map((key) => {
      const before = left.get(key)
      const after = right.get(key)
      if (key === "when" || after === undefined) return [key, before]
      return [key, isRecord(before) && isRecord(after) ? merge(before, after) : after]
    }),
  ) as A
}

// True or false when every key it names has a fact; undefined otherwise, which skips the rule.
const matches = (when: CostWhen, facts: Facts): boolean | undefined => {
  const { all, any, not, ...conditions } = when
  const anyOf = any?.map((item) => matches(item, facts))
  const notOf = not === undefined ? undefined : matches(not, facts)
  return every([
    ...(all ?? []).map((item) => matches(item, facts)),
    ...(anyOf === undefined ? [] : [anyOf.includes(undefined) ? undefined : anyOf.includes(true)]),
    ...(not === undefined ? [] : [notOf === undefined ? undefined : !notOf]),
    ...Object.entries(conditions).flatMap(([key, condition]) => {
      if (condition === undefined) return []
      const fact = facts[key]
      return [fact === undefined ? undefined : holds(condition, fact)]
    }),
  ])
}

const every = (results: ReadonlyArray<boolean | undefined>) =>
  results.includes(undefined) ? undefined : results.every((result) => result === true)

const holds = (condition: CostCondition, fact: string | number | boolean) => {
  if ("equals" in condition) return fact === condition.equals
  if ("in" in condition) return condition.in.includes(fact)
  if ("gt" in condition) return order(fact, condition.gt) > 0
  if ("gte" in condition) return order(fact, condition.gte) >= 0
  if ("lt" in condition) return order(fact, condition.lt) < 0
  if ("lte" in condition) return order(fact, condition.lte) <= 0
  return false
}

// Strings compare lexicographically, so ISO dates and "HH:MM" times work. Mixed types never match.
const order = (fact: string | number | boolean, value: string | number) => {
  if (typeof fact === "number" && typeof value === "number") return fact - value
  if (typeof fact === "string" && typeof value === "string") return fact < value ? -1 : fact > value ? 1 : 0
  return Number.NaN
}

// A number scales every price; an object scales the ones its path names, a cache write by its first lifetime.
const factorAt = (factor: CostFactor, path: ReadonlyArray<string>): number => {
  const node = path.reduce<CostFactor | undefined>(
    (node, key) => (node === undefined || typeof node === "number" ? node : node[key]),
    factor,
  )
  if (node === undefined) return 1
  if (typeof node === "number") return node
  const first = Object.values(node)[0]
  return typeof first === "number" ? first : 1
}

/** The facts a finished call ran with: its context size and date, and the service tier its body asked for. */
export const costFacts = (
  usage: Usage,
  body: unknown,
  now = new Date(),
  cacheTTL?: string,
  overlay?: Readonly<Record<string, unknown>>,
): Facts => {
  const sent = isRecord(body) ? body : undefined
  // Match mergeJsonRecords in Send.jsonParts without copying the body: undefined keeps the compiled field, null replaces it.
  const serviceTier = sent && (overlay?.service_tier !== undefined ? overlay.service_tier : sent.service_tier)
  const speed = sent && (overlay?.speed !== undefined ? overlay.speed : sent.speed)
  const tier = typeof serviceTier === "string" ? serviceTier : speed === "fast" ? "fast" : undefined
  return {
    context: usage.contextTokens ?? usage.inputTokens,
    serviceTier: tier,
    cacheTTL,
    batch: false,
    date: now.toISOString().slice(0, 10),
    utcDays: ["sun", "mon", "tue", "wed", "thu", "fri", "sat"][now.getUTCDay()],
    utcHours: now.toISOString().slice(11, 16),
  }
}

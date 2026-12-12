import { isFreeModel } from "./models"

/** A model with the effort and speed to run it at: one row of the preset menu, switched to in one action. */
export type Preset = {
  readonly providerID: string
  /** The model at its standard speed. */
  readonly modelID: string
  /** None is the model's Default. */
  readonly variant?: string
  /** None is the model's standard speed. */
  readonly speed?: string
}

/** Presets a number key can reach. */
export const PRESET_SLOTS = 9

// Effort levels lowest first. A catalog's other variant names list after these, by name.
const EFFORT_ORDER = ["none", "thinking", "minimal", "low", "medium", "high", "xhigh", "max"]

export function samePreset(a: Preset | undefined, b: Preset | undefined) {
  return (
    !!a &&
    !!b &&
    a.providerID === b.providerID &&
    a.modelID === b.modelID &&
    a.variant === b.variant &&
    a.speed === b.speed
  )
}

/** Every variant the models offer, once each, lowest first. */
export function effortScale(models: readonly { readonly variants?: object }[]) {
  const names = new Set(models.flatMap((model) => Object.keys(model.variants ?? {})))

  return [
    ...EFFORT_ORDER.filter((name) => names.has(name)),
    ...[...names].filter((name) => !EFFORT_ORDER.includes(name)).toSorted(),
  ]
}

/** The variant one step up or down the scale from `current`, staying put at either end. Default sits below them all. */
export function stepEffort(input: {
  scale: readonly string[]
  variants: readonly string[]
  current: string | undefined
  delta: 1 | -1
}) {
  const options = [undefined, ...input.scale.filter((name) => input.variants.includes(name))]
  const index = options.indexOf(input.current)

  return options[Math.max(0, Math.min(options.length - 1, (index < 0 ? 0 : index) + input.delta))]
}

/** A speed a model can run at, with its price as a multiple of the standard speed's when known. */
export type Speed = {
  readonly id: string
  readonly faster: boolean
  readonly factor?: number | undefined
  readonly promotion?: Promotion | undefined
}

/** A price below the regular one for a while: the share of it (0 is free), until the day it ends. */
export type Promotion = { readonly factor: number; readonly until: string }

/** What a model is on offer at: free, or a share of its price off, until a day when that ends. */
export type Offer = { readonly free: boolean; readonly off: number; readonly until?: string }

/** A model's offer: free for good (OpenCode's free models), or a promotion models.dev lists for it. */
export function offerOf(model: {
  readonly provider: { readonly id: string }
  readonly cost?: { readonly input: number }
  readonly promotion?: Promotion
}): Offer | undefined {
  if (model.promotion && model.promotion.factor < 1)
    return { free: model.promotion.factor === 0, off: 1 - model.promotion.factor, until: model.promotion.until }

  if (isFreeModel(model)) return { free: true, off: 1 }

  return undefined
}

// Words that ask for what's on offer rather than name a model.
const OFFER_WORDS = new Map([
  ["free", "free"],
  ["deal", "any"],
  ["deals", "any"],
  ["offer", "any"],
  ["offers", "any"],
  ["discount", "any"],
  ["sale", "any"],
  ["promo", "any"],
])

/** A search split into the offers it asks for, if any ("free" or any), and the rest of its words. */
export function offerQuery(query: string) {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean)
  const word = words.find((item) => OFFER_WORDS.has(item))

  return { offers: word ? OFFER_WORDS.get(word) : undefined, text: words.filter((item) => item !== word).join(" ") }
}

// Words that ask for a speed rather than name a model. "Priority" is the tier people know as fast.
const SPEED_WORDS = new Map([
  ["fast", ["fast", "priority"]],
  ["priority", ["priority", "fast"]],
  ["ultrafast", ["ultrafast"]],
  ["ultra", ["ultrafast"]],
  ["flex", ["flex"]],
  ["standby", ["standby"]],
])

/**
 * A search split into the speed it asks for, if any, and the rest of its words: "sol fast" is Sol models that offer
 * fast. The speeds are the IDs that answer it, in order of preference.
 */
export function speedQuery(query: string) {
  const words = query
    .trim()
    .toLowerCase()
    .replace(/ultra[\s-]+f(a(st?)?)?\b/g, "ultrafast")
    .split(/\s+/)
    .filter(Boolean)

  // A word still being typed counts once it has three letters: "ultr" is ultrafast.
  const known = (item: string) =>
    [...SPEED_WORDS.keys()].find((key) => key === item || (item.length >= 3 && key.startsWith(item)))

  const word = words.find(known)

  return {
    speeds: word ? SPEED_WORDS.get(known(word)!) : undefined,
    text: words.filter((item) => item !== word).join(" "),
  }
}

/** The speed a search for `speeds` turns on for a model, if the model has one of them. */
export function speedFor(speeds: readonly string[], offered: readonly Speed[]) {
  return speeds.find((id) => offered.some((speed) => speed.id === id))
}

/** The speed one press of the speed toggle turns on: the cheapest faster one, else the only one. */
export function toggleSpeed(offered: readonly Speed[]) {
  const faster = offered.filter((speed) => speed.faster)

  return (faster.toSorted((a, b) => (a.factor ?? 2) - (b.factor ?? 2))[0] ?? offered[0])?.id
}

/** How many bolts mark a speed: two for the fastest of several faster speeds, one for another faster one. */
export function boltsOf(speed: string, offered: readonly Speed[]) {
  const faster = offered.filter((item) => item.faster)

  if (!faster.some((item) => item.id === speed)) return 0

  return faster.length > 1 && speed !== toggleSpeed(offered) ? 2 : 1
}

export function movePreset(presets: readonly Preset[], from: number, to: number) {
  if (from === to || from < 0 || to < 0 || from >= presets.length || to >= presets.length) return presets
  const rest = presets.filter((_, index) => index !== from)

  return [...rest.slice(0, to), presets[from], ...rest.slice(to)]
}

type CatalogModel = { readonly id: string; readonly name: string; readonly provider: { readonly id: string } }

// "anthropic/claude-opus-5.5" and "claude-opus-5-5" are one model served by two providers.
const comparable = (value: string) =>
  value
    .slice(value.lastIndexOf("/") + 1)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "")

/** The same model as each connected provider serves it, `model` included, in catalog order. */
export function sameModels<M extends CatalogModel>(model: M, catalog: readonly M[]) {
  const id = comparable(model.id)
  const name = comparable(model.name)

  return catalog.filter(
    (item) => item === model || comparable(item.id) === id || (name.length > 0 && comparable(item.name) === name),
  )
}

/**
 * Who pays for a model: Go's allowance, Console credits, nobody (OpenCode's free models), a subscription to another
 * product, or the provider billing a key per token.
 */
export type Payer = "go" | "console" | "free" | "plan" | "key"

export function payerOf(
  model: {
    readonly provider: { readonly id: string; readonly integrationID?: string }
    readonly cost?: { readonly input: number }
  },
  /** Providers signed in to with a subscription rather than a key, such as OpenAI with a ChatGPT plan. */
  plans: ReadonlySet<string>,
): Payer {
  if (model.provider.id === "opencode-go") return "go"

  if (isFreeModel(model)) return "free"

  if (model.provider.integrationID === "opencode") return "console"

  if (
    plans.has(model.provider.id) ||
    model.provider.id === "claude-agent" ||
    model.provider.id.startsWith("github-copilot") ||
    model.provider.id.endsWith("-plan")
  )
    return "plan"

  return "key"
}

const NO_PLANS = new Set<string>()

/**
 * Who a model is paid to, which is how the menu groups models: OpenCode Go's allowance, OpenCode Console's credits
 * whichever provider serves the model, nobody for OpenCode's free models, else the provider itself.
 */
export function accountOf(model: Parameters<typeof payerOf>[0]) {
  const payer = payerOf(model, NO_PLANS)

  return payer === "go" || payer === "console" || payer === "free" ? payer : model.provider.id
}

// The icon of whoever makes a model, by the start of its family or ID, so a model looks the same from any provider.
const MAKERS: readonly (readonly [RegExp, string])[] = [
  [/^claude/, "anthropic"],
  [/^(gpt|o[134]\b|codex|chatgpt)/, "openai"],
  [/^(gemini|gemma)/, "google"],
  [/^grok/, "xai"],
  [/^deepseek/, "deepseek"],
  [/^(kimi|moonshot)/, "moonshotai"],
  [/^glm/, "zhipuai"],
  [/^(qwen|qwq)/, "alibaba"],
  [/^(mistral|codestral|devstral|magistral|ministral|pixtral)/, "mistral"],
  [/^llama/, "meta"],
  [/^minimax/, "minimax"],
  [/^nova/, "nova"],
  [/^command/, "cohere"],
  [/^sonar/, "perplexity"],
]

export function makerOf(model: { readonly id: string; readonly family?: string }) {
  const names = [model.family, comparableID(model.id)].flatMap((name) => (name ? [name.toLowerCase()] : []))

  return MAKERS.find(([pattern]) => names.some((name) => pattern.test(name)))?.[1]
}

const comparableID = (id: string) => id.slice(id.lastIndexOf("/") + 1)

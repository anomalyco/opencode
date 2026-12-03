export * as HiveStack from "./stack.js"

import { Hive } from "@opencode/schema/hive"

/**
 * Pure stack generation and route resolution. No IO: callers pass the connected models and detected harnesses.
 *
 * Heuristics (kept deliberately small; each is covered by test/hive/stack.test.ts):
 * - Family: a term from `families` matched as a whole token in `family id name`. The longest term wins, so
 *   `flash-lite` beats `flash`.
 * - Maker: a term from `makers` matched the same way. Unknown makers are skipped by autoStacks.
 * - Same model across providers: native ids are normalized (lowercase, `vendor/` prefix, `anthropic.` and
 *   `claude-code-` prefixes, `-v1:0` and `-YYYYMMDD` suffixes removed) and compared for equality.
 * - ACP harness models match a native model when maker and family are equal and the harness version is either
 *   absent (an alias such as `opus`) or equal to the native version (the numeric tokens, e.g. `5-5`).
 * - Native models without a family tier are placed by cost quartile among their maker's priced models.
 */
export interface ModelEntry {
  providerID: string
  id: string
  name: string
  family?: string
  /** Output $/M; undefined when unknown. */
  cost?: number
}

export interface HarnessEntry {
  /** `acp-<id>`. */
  providerID: string
  models: ReadonlyArray<{ id: string; name: string }>
}

type Identity = { id: string; name: string; family?: string }

const familyTable: ReadonlyArray<readonly [string, Hive.Tier]> = [
  ["haiku", "$"],
  ["luna", "$"],
  ["flash-lite", "$"],
  ["mini", "$"],
  ["nano", "$"],
  ["sonnet", "$$"],
  ["sol", "$$"],
  ["flash", "$$"],
  ["opus", "$$$"],
  ["astra", "$$$"],
  ["pro", "$$$"],
  ["fable", "$$$$"],
  ["mythos", "$$$$"],
]
// Longest term first, so the most specific family wins (flash-lite before flash).
const families = familyTable.toSorted((a, b) => b[0].length - a[0].length)

const makers: ReadonlyArray<{ key: string; display: string; terms: string }> = [
  { key: "anthropic", display: "Anthropic", terms: "claude|haiku|sonnet|opus|fable|mythos" },
  { key: "openai", display: "OpenAI", terms: "gpt|o\\d|luna|sol|astra|codex" },
  { key: "google", display: "Google", terms: "gemini|gemma" },
  { key: "deepseek", display: "DeepSeek", terms: "deepseek" },
  { key: "xai", display: "xAI", terms: "grok" },
  { key: "qwen", display: "Qwen", terms: "qwen" },
  { key: "moonshot", display: "Moonshot", terms: "kimi" },
  { key: "zai", display: "Z.ai", terms: "glm" },
  { key: "mistral", display: "Mistral", terms: "mistral|devstral|codestral" },
]

function text(model: Identity) {
  return [model.family, model.id, model.name].filter((part) => part !== undefined).join(" ").toLowerCase()
}

function token(term: string, haystack: string) {
  return new RegExp(`(^|[^a-z0-9])(?:${term})(?![a-z])`).test(haystack)
}

function family(model: Identity) {
  const haystack = text(model)
  return families.find(([term]) => token(term, haystack))
}

export function maker(model: Identity) {
  const haystack = text(model)
  return makers.find((entry) => token(entry.terms, haystack))?.key
}

export function familyTier(model: Identity): Hive.Tier | undefined {
  return family(model)?.[1]
}

/** Provider-independent model key: lowercase, without `vendor/`, `anthropic.`, `claude-code-`, `-v1:0` or `-YYYYMMDD`. */
function normalizeID(id: string) {
  return id
    .toLowerCase()
    .replace(/^.*\//u, "")
    .replace(/^(anthropic\.|claude-code-)/u, "")
    .replace(/-v\d+:\d+$/u, "")
    .replace(/-\d{8}$/u, "")
}

/** The numeric tokens of a normalized id joined by `-`, e.g. `5-5` for `claude-opus-5-5`. */
function versionOf(normalized: string) {
  return normalized
    .split(/[-.]/u)
    .filter((part) => /^\d+$/u.test(part))
    .join("-")
}

function byCostThenID(a: ModelEntry, b: ModelEntry) {
  return (b.cost ?? -1) - (a.cost ?? -1) || b.id.localeCompare(a.id)
}

function quartileTiers(models: ReadonlyArray<ModelEntry>) {
  const tiers = new Map<ModelEntry, Hive.Tier>()
  const priced = models
    .filter((model) => model.cost !== undefined)
    .toSorted((a, b) => (a.cost ?? 0) - (b.cost ?? 0) || a.id.localeCompare(b.id))
  priced.forEach((model, rank) => {
    const quartile = Math.min(3, Math.floor((4 * rank) / priced.length))
    tiers.set(model, Hive.tiers[quartile])
  })
  return tiers
}

function apiRoutes(models: ReadonlyArray<ModelEntry>, best: ModelEntry, own: string) {
  const key = normalizeID(best.id)
  return models
    .filter((model) => normalizeID(model.id) === key)
    .toSorted((a, b) => Number(a.providerID !== own) - Number(b.providerID !== own) || a.providerID.localeCompare(b.providerID))
    .map((model) => `${model.providerID}/${model.id}`)
}

/** Harness aliases (no version) and same-version models match; a versioned alias for another version does not. */
function acpRoutes(harnesses: ReadonlyArray<HarnessEntry>, key: string, familyName: string, version: string) {
  return harnesses.flatMap((harness) =>
    harness.models
      .filter((model) => {
        const harnessVersion = versionOf(normalizeID(model.id))
        return (
          familyName === family(model)?.[0] &&
          key === maker(model) &&
          (harnessVersion === "" || harnessVersion === version)
        )
      })
      .map((model) => `${harness.providerID}/${model.id}`),
  )
}

export function autoStacks(models: ReadonlyArray<ModelEntry>, harnesses: ReadonlyArray<HarnessEntry>): Hive.Stack[] {
  const natives = models.flatMap((model) => {
    const key = maker(model)
    return key ? [{ model, key }] : []
  })
  const harnessModels = harnesses.flatMap((harness) =>
    harness.models.flatMap((model) => {
      const key = maker(model)
      return key && familyTier(model) ? [{ model, key, harness }] : []
    }),
  )
  const keys = [...new Set([...natives.map((entry) => entry.key), ...harnessModels.map((entry) => entry.key)])]

  return keys
    .flatMap((key) => {
      const own = natives.filter((entry) => entry.key === key).map((entry) => entry.model)
      const tiers = quartileTiers(own.filter((model) => familyTier(model) === undefined))
      const placed = (model: ModelEntry) => familyTier(model) ?? tiers.get(model)
      const pick = (tier: Hive.Tier): Hive.StackModel | undefined => {
        const native = own.filter((model) => placed(model) === tier).toSorted(byCostThenID)[0]
        if (native) {
          const version = versionOf(normalizeID(native.id))
          const familyName = family(native)?.[0] ?? ""
          return {
            name: native.name,
            api: apiRoutes(models, native, key),
            acp: acpRoutes(harnesses, key, familyName, version),
          }
        }
        const alias = harnessModels
          .filter((entry) => entry.key === key && familyTier(entry.model) === tier)
          .map((entry) => entry.model)
          .toSorted((a, b) => b.id.localeCompare(a.id))[0]
        if (!alias) return undefined
        return {
          name: alias.name,
          api: [],
          acp: acpRoutes(harnesses, key, family(alias)?.[0] ?? "", versionOf(normalizeID(alias.id))),
        }
      }
      const stackTiers = {
        $: pick("$"),
        $$: pick("$$"),
        $$$: pick("$$$"),
        $$$$: pick("$$$$"),
      }
      const display = makers.find((entry) => entry.key === key)?.display ?? key
      if (!Object.values(stackTiers).some((model) => model !== undefined)) return []
      return [{ name: display, source: "auto" as const, tiers: stackTiers, problems: [] }]
    })
    .toSorted((a, b) => a.name.localeCompare(b.name))
}

export function customStack(file: Hive.StackFile, available: ReadonlySet<string>): Hive.Stack {
  const routes = [file.tiers.$, file.tiers.$$, file.tiers.$$$, file.tiers.$$$$].filter((route) => route !== undefined)
  const tiers = {
    $: customModel(file.tiers.$),
    $$: customModel(file.tiers.$$),
    $$$: customModel(file.tiers.$$$),
    $$$$: customModel(file.tiers.$$$$),
  }
  const problems = routes.flatMap((route) => {
    const key = route.split("#")[0]
    if (available.has(key)) return []
    if (providerOf(route).startsWith("acp-")) return [`Harness route ${key} is not available: its harness was not found.`]
    return [`Model ${key} is not available: its provider is not connected.`]
  })
  return { name: file.name, description: file.description, source: "custom", tiers, problems }
}

function customModel(route: Hive.Route | undefined): Hive.StackModel | undefined {
  if (route === undefined) return undefined
  const id = route.split("#")[0].slice(providerOf(route).length + 1)
  const isAcp = providerOf(route).startsWith("acp-")
  return { name: id, api: isAcp ? [] : [route], acp: isAcp ? [route] : [] }
}

function providerOf(route: string) {
  return route.slice(0, route.indexOf("/"))
}

export function tierModel(stack: Hive.Stack, tier: Hive.Tier): Hive.StackModel | undefined {
  const index = Hive.tiers.indexOf(tier)
  const order = [...Hive.tiers.slice(0, index + 1).toReversed(), ...Hive.tiers.slice(index + 1)]
  return order.map((candidate) => stack.tiers[candidate]).find((model) => model !== undefined)
}

export function pickRoute(model: Hive.StackModel, kind: Hive.RouteKind | undefined): Hive.Route | undefined {
  const preferred = kind ?? "acp"
  const other = preferred === "acp" ? "api" : "acp"
  return model[preferred].at(0) ?? model[other].at(0)
}

export function resolve(input: {
  stack: Hive.Stack | undefined
  state: Hive.State
  swarm: string
  agent: { name: string; tier: Hive.Tier }
}): Hive.Route | undefined {
  const pin = input.state.pins[input.swarm]?.[input.agent.name]
  if (pin) return pin
  if (input.stack === undefined) return undefined
  const model = tierModel(input.stack, input.agent.tier)
  if (model === undefined) return undefined
  return pickRoute(model, input.state.routeKind[input.stack.name])
}

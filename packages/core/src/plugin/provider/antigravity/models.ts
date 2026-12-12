import { Model } from "@opencode/schema/model"
import { Effect } from "effect"

type Choice = { id: string; name: string }

type ContextLimit = { readonly size: number; readonly observed?: true }

type LimitListener = {
  readonly limits: Map<string, ContextLimit>
  readonly reload: (modelID: string, size: number) => Effect.Effect<void>
}
const registries = new Map<string, Set<LimitListener>>()

export function registerContextLimitReloader(
  directory: string,
  limits: Map<string, ContextLimit>,
  reload: (modelID: string, size: number) => Effect.Effect<void>,
) {
  const listener: LimitListener = { limits, reload }
  const group = registries.get(directory) ?? new Set<LimitListener>()
  group.add(listener)
  registries.set(directory, group)
  return () => {
    group.delete(listener)
    if (group.size === 0) registries.delete(directory)
  }
}

export const hydrateContextLimit = Effect.fnUntraced(function* <E>(
  limits: Map<string, ContextLimit>,
  modelID: string,
  read: Effect.Effect<unknown, E>,
) {
  const stored = yield* read
  const current = limits.get(modelID)
  // A live observation takes precedence even if its write has not reached storage yet.
  if (current?.observed) return false
  if (typeof stored !== "number" || !Number.isFinite(stored) || stored <= 0) return false
  const size = Math.floor(stored)
  if (current?.size === size) return false
  limits.set(modelID, { size })
  return true
})

export function recordContextLimit(directory: string, modelID: string, size: number): Effect.Effect<void> {
  if (!Number.isFinite(size) || size <= 0) return Effect.void
  const normalized = Math.floor(size)
  const group = registries.get(directory)
  if (!group) return Effect.void
  const reloads: Effect.Effect<void>[] = []
  for (const listener of group) {
    const previous = listener.limits.get(modelID)
    if (!previous?.observed || previous.size !== normalized)
      listener.limits.set(modelID, { size: normalized, observed: true })
    if (previous?.size !== normalized) reloads.push(listener.reload(modelID, normalized))
  }
  return reloads.length ? Effect.forEach(reloads, (effect) => effect, { discard: true }) : Effect.void
}

const GEMINI_4_CONTEXT_CAP = 512_000
const CLAUDE_5_5_CONTEXT_CAP = 840_000

function contextCap(modelID: string) {
  if (
    modelID.startsWith("gemini-4-") ||
    modelID === "gemini-pro-orchestrator" ||
    modelID.startsWith("gemini-pro-orchestrator-")
  )
    return GEMINI_4_CONTEXT_CAP
  if (modelID.startsWith("claude-") && /(?:^|-)5-5(?:$|-)/.test(modelID)) return CLAUDE_5_5_CONTEXT_CAP
  return undefined
}

// agy acp reports the underlying model's physical window in usage_update.size (e.g. 1M),
// whereas Antigravity compacts active context earlier (512K for Gemini 4 / Orchestrator,
// 840K for Claude 5.5). Cap the published limit while keeping raw observations in storage
// so opencode.json overrides still win and future ceiling changes stay easy to adjust.
export function effectiveContextLimit(modelID: string, reported: number) {
  if (!Number.isFinite(reported) || reported <= 0) return 0
  const cap = contextCap(modelID)
  return cap ? Math.min(Math.floor(reported), cap) : Math.floor(reported)
}

const efforts = ["low", "medium", "high", "xhigh"] as const
const label = (effort: (typeof efforts)[number]) =>
  effort === "xhigh" ? "XHigh" : effort[0].toUpperCase() + effort.slice(1)
const wireID = (model: string, effort: string) => `${model}-${effort}`

function parseEffortChoice(choice: Choice) {
  for (const effort of efforts) {
    const idSuffix = `-${effort}`
    const nameSuffix = ` (${label(effort)})`
    if (!choice.id.endsWith(idSuffix) || !choice.name.endsWith(nameSuffix)) continue
    const baseID = choice.id.slice(0, -idSuffix.length)
    const baseName = choice.name.slice(0, -nameSuffix.length)
    if (!baseID || !baseName) continue
    return { baseID, baseName, effort }
  }
  return undefined
}

export function catalog(choices: readonly Choice[], legacy: boolean) {
  const models = new Map<string, Choice & { modelID: string; variants: Model.Variant[] }>(
    choices.map((choice) => [choice.id, { ...choice, modelID: choice.id, variants: [] }]),
  )
  if (!legacy) return [...models.values()]
  const grouped = new Map<string, { name: string; efforts: Set<(typeof efforts)[number]> }>()
  for (const choice of choices) {
    const parsed = parseEffortChoice(choice)
    if (!parsed || models.has(parsed.baseID)) continue
    const entry = grouped.get(parsed.baseID)
    if (entry && entry.name !== parsed.baseName) continue
    const next = entry ?? { name: parsed.baseName, efforts: new Set() }
    next.efforts.add(parsed.effort)
    grouped.set(parsed.baseID, next)
  }
  for (const [baseID, entry] of grouped) {
    const variants = efforts.filter((effort) => entry.efforts.has(effort))
    if (variants.length < 2) continue
    for (const effort of variants) models.delete(wireID(baseID, effort))
    models.set(baseID, {
      id: baseID,
      // Keep the most common explicit legacy selection resolvable as the request ID.
      modelID: wireID(baseID, variants.includes("high") ? "high" : variants[0]),
      name: entry.name,
      variants: variants.map((effort) => ({
        id: Model.VariantID.make(effort),
        settings: { acpModelID: wireID(baseID, effort) },
      })),
    })
  }
  return [...models.values()]
}

export function antigravityRoute(models: readonly Model.Info[], ref: Model.Ref) {
  const offered = models.filter((model) => model.providerID === ref.providerID)
  const exact = offered.find((model) => model.id === ref.id)
  if (exact) {
    if (!ref.variant || ref.variant === "default") return { modelID: exact.modelID, catalogModelID: exact.id }
    const target = exact.variants.find((variant) => variant.id === ref.variant)?.settings?.acpModelID
    if (typeof target === "string") return { modelID: target, catalogModelID: exact.id }
    return
  }
  // Old IDs name an exact choice, independently of any stale variant in saved clients.
  for (const model of offered) {
    if (model.variants.some((variant) => variant.settings?.acpModelID === ref.id)) {
      return { modelID: ref.id, catalogModelID: model.id }
    }
  }
}

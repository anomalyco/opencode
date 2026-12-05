import { Model } from "@opencode/schema/model"
import { Effect } from "effect"

type Choice = { id: string; name: string }

type LimitListener = {
  readonly limits: Map<string, number>
  readonly reload: (modelID: string, size: number) => Effect.Effect<void>
}
const registries = new Map<string, Set<LimitListener>>()

export function registerContextLimitReloader(
  directory: string,
  limits: Map<string, number>,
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

export function recordContextLimit(directory: string, modelID: string, size: number): Effect.Effect<void> {
  if (!Number.isFinite(size) || size <= 0) return Effect.void
  const normalized = Math.floor(size)
  const group = registries.get(directory)
  if (!group) return Effect.void
  const reloads: Effect.Effect<void>[] = []
  for (const listener of group) {
    if (listener.limits.get(modelID) === normalized) continue
    listener.limits.set(modelID, normalized)
    reloads.push(listener.reload(modelID, normalized))
  }
  return reloads.length ? Effect.forEach(reloads, (effect) => effect, { discard: true }) : Effect.void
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
    if (!ref.variant || ref.variant === "default") return exact.modelID
    const target = exact.variants.find((variant) => variant.id === ref.variant)?.settings?.acpModelID
    if (typeof target === "string") return target
    return
  }
  // Old IDs name an exact choice, independently of any stale variant in saved clients.
  for (const model of offered) {
    if (model.variants.some((variant) => variant.settings?.acpModelID === ref.id)) return ref.id
  }
}

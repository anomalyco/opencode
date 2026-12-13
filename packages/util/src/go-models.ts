type ModelRef = { providerID: string; modelID: string }

/** A reason Console's gateway would refuse a Go model to the workspace right now. */
export type GoModelUnavailable = "region" | "training"

export type GoModelRef = ModelRef & {
  status?: string
  /** Console's 1-based place among featured Go models, in the registry's own order. */
  featuredRank?: number
  /** Reasons Console's gateway would refuse this model to the workspace now; absent on an old Console. */
  unavailable?: readonly GoModelUnavailable[]
}

/**
 * Go models Console serves only to workspaces whose privacy settings allow Global regions ("Allow models hosted in
 * China"), which a new workspace has off: inference refuses one with `Account.RegionUnavailable`. Older Consoles send
 * no `unavailable` reasons, so onboarding still skips these because the client is told neither a workspace's regions
 * nor a model's. This mirrors Console's `globalRegionDefaults` (`anomalyco/opencode-console`,
 * `packages/schema/src/model-compliance.ts`), which a live registry entry can override, so keep it in sync when a Go
 * model starts or stops needing Global regions. Once a model carries `unavailable`, Console's answer replaces this list.
 */
const GLOBAL_REGION_MODELS: ReadonlySet<string> = new Set(["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-flash"])

/**
 * The Go model onboarding selects for a workspace: the lowest `featuredRank` among the Go models the workspace can
 * use, else the first usable one in catalog order (what a Console without hints gets). A model is usable when it is
 * not deprecated, `unavailable` names no reason, and, when an old Console sends no reasons at all, it is not one that
 * needs Global regions. Undefined when the list has none, so callers offer a model picker instead of selecting a
 * model inference would refuse.
 */
export function firstAllowedGoModel<T>(models: readonly T[], ref: (model: T) => GoModelRef) {
  const candidates = models.filter((model) => {
    const value = ref(model)

    if (value.providerID !== "opencode-go" || value.status === "deprecated") return false

    return value.unavailable === undefined ? !GLOBAL_REGION_MODELS.has(value.modelID) : value.unavailable.length === 0
  })

  return candidates.reduce<T | undefined>((best, model) => {
    if (best === undefined) return model

    const rank = ref(model).featuredRank

    if (rank === undefined) return best

    const bestRank = ref(best).featuredRank

    return bestRank === undefined || rank < bestRank ? model : best
  }, undefined)
}

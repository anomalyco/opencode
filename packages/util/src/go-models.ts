type ModelRef = { providerID: string; modelID: string }

/**
 * Go models Console serves only to workspaces whose privacy settings allow Global regions ("Allow models hosted in
 * China"), which a new workspace has off: inference refuses one with `Account.RegionUnavailable`. Onboarding skips
 * them because the client is told neither a workspace's regions nor a model's. This mirrors Console's
 * `globalRegionDefaults` (`anomalyco/opencode-console`, `packages/schema/src/model-compliance.ts`), which a live
 * registry entry can override, so keep it in sync when a Go model starts or stops needing Global regions.
 */
const GLOBAL_REGION_MODELS: ReadonlySet<string> = new Set(["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-flash"])

/**
 * The first Go model a workspace with the default privacy regions can use, in catalog order: not deprecated, and not
 * one Console serves only where Global regions are allowed. Undefined when the list has none, so callers offer a model
 * picker instead of selecting a model inference would refuse.
 */
export function firstAllowedGoModel<T>(models: readonly T[], ref: (model: T) => ModelRef & { status?: string }) {
  return models.find((model) => {
    const value = ref(model)

    return (
      value.providerID === "opencode-go" &&
      value.status !== "deprecated" &&
      !GLOBAL_REGION_MODELS.has(value.modelID)
    )
  })
}

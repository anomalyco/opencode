import type { ConfigEntry } from "@opencode/client/promise"
import { onCleanup } from "solid-js"
import { useServerSDK } from "@/runtime/server/client"
import { createExtensionLoad } from "@/settings/extension-load"

const NONE: ReadonlySet<string> = new Set()

/**
 * The model IDs each provider lists in the global configuration documents. The provider test only asks these models,
 * so changing a provider's catalog never spends requests on models the user did not configure.
 */
export function useConfigModels() {
  const sdk = useServerSDK()
  const load = createExtensionLoad({
    key: () => "global",
    task: async (_, signal) => configuredModels(await sdk.api.config.get(undefined, { signal })),
  })

  onCleanup(sdk.event.on("config.updated", () => load.invalidate()))

  return {
    status: () => load.view().status,
    ready: () => load.view().status === "ready",
    retry: () => load.retry(),
    reload: () => load.invalidate(),
    models: (providerID: string) => {
      const current = load.view()
      if (current.status !== "ready") return NONE
      return current.value.get(providerID) ?? NONE
    },
  }
}

export type ConfigModels = ReturnType<typeof useConfigModels>

/** Models named in configuration documents before the first directory, which are the global ones. */
export function configuredModels(entries: readonly ConfigEntry[]) {
  const boundary = entries.findIndex((entry) => entry.type === "directory")
  const global = boundary === -1 ? entries : entries.slice(0, boundary)
  const result = new Map<string, Set<string>>()

  for (const entry of global) {
    if (entry.type !== "document") continue
    for (const [providerID, provider] of Object.entries(entry.info.providers ?? {})) {
      const models = result.get(providerID) ?? new Set<string>()
      result.set(providerID, models)
      for (const modelID of Object.keys(provider.models ?? {})) models.add(modelID)
    }
  }

  return result
}

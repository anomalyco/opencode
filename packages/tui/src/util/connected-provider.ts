import type { IntegrationInfo, ModelInfo, ProviderInfo } from "@opencode/client"

export function hasConnectedProvider(input: {
  integrations: readonly Pick<IntegrationInfo, "connections" | "metadata">[]
  providers: readonly Pick<ProviderInfo, "id" | "source">[]
  models: readonly Pick<ModelInfo, "providerID" | "status">[]
}) {
  if (
    input.integrations.some(
      (integration) =>
        integration.metadata?.source !== "mcp" && integration.connections.some((connection) => !connection.status),
    )
  )
    return true

  const hasConfigProvider = input.providers.some(
    (provider) => provider.source === "config",
  )
  if (hasConfigProvider) return true

  const providers = new Set(input.providers.map((provider) => provider.id))
  return input.models.some(
    (model) => model.providerID !== "opencode" && model.status !== "deprecated" && providers.has(model.providerID),
  )
}

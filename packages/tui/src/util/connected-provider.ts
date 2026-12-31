import type { IntegrationInfo, ModelInfo, ProviderInfo } from "@opencode/client"

// Any healthy stored or detected non-MCP connection, or a listed provider with models beyond the keyless OpenCode
// catalog, such as one declared only in config.
export function hasConnectedProvider(input: {
  integrations: readonly Pick<IntegrationInfo, "connections" | "metadata">[]
  providers: readonly Pick<ProviderInfo, "id">[]
  models: readonly Pick<ModelInfo, "providerID" | "status">[]
}) {
  if (
    input.integrations.some(
      (integration) =>
        integration.metadata?.source !== "mcp" && integration.connections.some((connection) => !connection.status),
    )
  )
    return true
  const providers = new Set(input.providers.map((provider) => provider.id))
  return input.models.some(
    (model) => model.providerID !== "opencode" && model.status !== "deprecated" && providers.has(model.providerID),
  )
}

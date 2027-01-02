import type { IntegrationInfo, ModelInfo, ProviderInfo } from "@opencode/client"

// Any healthy stored or detected non-MCP connection, or a listed provider with models beyond the keyless OpenCode
// catalog, such as one declared only in config.
export function hasConnectedProvider(input: {
  integrations: readonly Pick<IntegrationInfo, "connections" | "metadata">[]
  providers: readonly Pick<ProviderInfo, "id" | "source">[]
  models: readonly Pick<ModelInfo, "providerID" | "status">[]
}) {
  // Check for healthy stored or detected non-MCP connections first
  if (
    input.integrations.some(
      (integration) =>
        integration.metadata?.source !== "mcp" && integration.connections.some((connection) => !connection.status),
    )
  )
    return true

  // Check if any provider is config-declared (source: "config").
  // Config-declared providers are user-configured in opencode.json and should
  // always show provider grouping and names in the model picker.
  const hasConfigProvider = input.providers.some(
    (provider) => provider.source === "config",
  )
  if (hasConfigProvider) return true

  const providers = new Set(input.providers.map((provider) => provider.id))
  return input.models.some(
    (model) => model.providerID !== "opencode" && model.status !== "deprecated" && providers.has(model.providerID),
  )
}

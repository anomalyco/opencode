import { Struct } from "effect"
import { Provider } from "../provider.js"
import { ProviderPackages } from "../provider-packages.js"

// models.dev and Console name a transcription model's wire protocol instead of a provider package. The generic entrypoint
// serves that protocol on any host at the model's base URL.
export const transcriptionEntrypoints: ReadonlyMap<string, string> = new Map([
  ["@opencode/ai/protocols/openai-transcription", "@opencode/ai/providers/openai-compatible/transcriptions"],
])

// Include legacy AWS settings when an alias switches packages before Bedrock can translate them.
const bedrock = [
  "profile",
  "credentials",
  "auth",
  "accessKeyId",
  "secretAccessKey",
  "sessionToken",
  "credentialProvider",
  "bearerToken",
  "endpoint",
]
const regional = [...bedrock, "region"]

// An alias may set its own option with the same name as a connection setting it would inherit.
// Remember just the names on this provider snapshot, across config layers.
const explicit = new WeakMap<Provider.Info, Set<string>>()

export function aliasSettings(
  provider: Provider.Info | undefined,
  settings: Provider.Settings | undefined,
  changed: boolean,
) {
  if (!provider) return
  if (changed) explicit.delete(provider)
  if (!settings || (provider.canonical !== "cloudflare-ai-gateway" && provider.canonical !== Provider.ID.gitlab)) return
  const keys = provider.canonical === Provider.ID.gitlab ? ["instanceUrl"] : ["accountId", "gatewayId"]
  const added = keys.filter((key) => settings[key] !== undefined)
  if (added.length) explicit.set(provider, new Set([...(explicit.get(provider) ?? []), ...added]))
}

// Filter before both provider overlays so explicit model and variant settings still win.
export function inheritedSettings(provider: Provider.Info | undefined, specifier: string | undefined) {
  if (!provider?.settings) return
  const id = provider.canonical ?? provider.id
  const source = ProviderPackages.get(Provider.packageName(provider.package))?.provider
  const aws = id === Provider.ID.amazonBedrock || source === Provider.ID.amazonBedrock
  if (!aws && id !== "cloudflare-ai-gateway" && id !== Provider.ID.gitlab) return provider.settings

  const name = Provider.packageName(specifier ?? provider.package)
  const target = ProviderPackages.get(transcriptionEntrypoints.get(name) ?? name)?.provider
  // Custom packages own their settings, including the GitLab SDK's instance URL.
  if (!target) return provider.settings

  // Alibaba also reads region to select its endpoint.
  const settings: Provider.Settings =
    aws && target !== Provider.ID.amazonBedrock
      ? Struct.omit(provider.settings, target === "alibaba" ? bedrock : regional)
      : provider.settings
  // IDs set on a native Cloudflare provider still belong to the connection.
  const keys = source && source !== id && source !== "cloudflare-workers-ai" ? explicit.get(provider) : undefined
  if (id === Provider.ID.gitlab) return keys?.has("instanceUrl") ? settings : Struct.omit(settings, ["instanceUrl"])
  if (id !== "cloudflare-ai-gateway" || target === id) return settings
  // Workers AI still uses accountId to build its URL.
  const omit = target === "cloudflare-workers-ai" ? ["gatewayApiKey"] : ["accountId", "gatewayId", "gatewayApiKey"]
  return Struct.omit(settings, keys ? omit.filter((key) => !keys.has(key)) : omit)
}

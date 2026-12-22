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

// Filter before both provider overlays so explicit model and variant settings still win.
export function inheritedSettings(provider: Provider.Info | undefined, specifier: string | undefined) {
  if (!provider?.settings) return
  if (
    (provider.canonical ?? provider.id) !== Provider.ID.amazonBedrock &&
    ProviderPackages.get(Provider.packageName(provider.package))?.provider !== Provider.ID.amazonBedrock
  )
    return provider.settings

  const name = Provider.packageName(specifier ?? provider.package)
  const target = ProviderPackages.get(transcriptionEntrypoints.get(name) ?? name)?.provider
  // Custom packages own their settings. Alibaba also reads region to select its endpoint.
  if (!target || target === Provider.ID.amazonBedrock) return provider.settings
  return Struct.omit(provider.settings, target === "alibaba" ? bedrock : regional)
}

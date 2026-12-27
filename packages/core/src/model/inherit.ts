import { Struct } from "effect"
import { AISDKNative } from "../aisdk-native.js"
import { Provider } from "../provider.js"
import { ProviderPackages } from "../provider-packages.js"

// models.dev and Console name a transcription model's wire protocol instead of a provider package. The generic entrypoint
// serves that protocol on any host at the model's base URL.
export const transcriptionEntrypoints: ReadonlyMap<string, string> = new Map([
  ["@opencode/ai/protocols/openai-transcription", "@opencode/ai/providers/openai-compatible/transcriptions"],
])

type Rule<K extends string = string> = {
  readonly keys: readonly K[]
  readonly owners: readonly string[]
  readonly inheritOnly?: true
}

// Connection settings a provider's plugin or config sets for the whole provider, which models on other packages would
// otherwise forward as request options. `inheritOnly` preserves explicit model and variant overrides (`region`).
const CONNECTION_SETTINGS = {
  alibaba: [
    { keys: ["workspaceID"], owners: ["alibaba"] },
    { keys: ["region"], owners: ["alibaba", "amazon-bedrock"], inheritOnly: true },
  ],
  "amazon-bedrock": [
    {
      keys: [
        "profile",
        "credentials",
        "auth",
        "accessKeyId",
        "secretAccessKey",
        "sessionToken",
        "credentialProvider",
        "bearerToken",
        "endpoint",
      ],
      owners: ["amazon-bedrock"],
    },
    { keys: ["region"], owners: ["amazon-bedrock", "alibaba"], inheritOnly: true },
  ],
  azure: [{ keys: ["resourceName", "apiVersion", "useDeploymentBasedUrls"], owners: ["azure"] }],
  "cloudflare-ai-gateway": [
    { keys: ["accountId", "gatewayId"], owners: ["cloudflare-ai-gateway", "cloudflare-workers-ai"] },
  ],
  "cloudflare-workers-ai": [
    { keys: ["accountId", "gatewayId"], owners: ["cloudflare-workers-ai", "cloudflare-ai-gateway"] },
  ],
  gitlab: [{ keys: ["instanceUrl"], owners: ["gitlab"] }],
  "google-vertex": [
    { keys: ["location"], owners: ["google-vertex"] },
    { keys: ["project"], owners: ["google-vertex", "openai"] },
  ],
  openai: [
    { keys: ["organization"], owners: ["openai"] },
    { keys: ["project"], owners: ["openai", "google-vertex"] },
  ],
  "snowflake-cortex": [{ keys: ["account", "token"], owners: [] }],
} as const satisfies Record<string, readonly Rule[]>

type SourceID = keyof typeof CONNECTION_SETTINGS
type ConnectionKey = (typeof CONNECTION_SETTINGS)[SourceID][number]["keys"][number]

function isSourceID(id: string | undefined): id is SourceID {
  return id !== undefined && Object.hasOwn(CONNECTION_SETTINGS, id)
}

// Filter before model and variant overlays so explicit model and variant settings still win.
export function inheritedSettings(provider: Provider.Info | undefined, specifier: string | undefined) {
  if (!provider?.settings) return
  const keys = omittedKeys(
    [provider.canonical ?? provider.id, packageOwner(provider.package)],
    specifier ?? provider.package,
    true,
  )
  return keys.length === 0 ? provider.settings : Struct.omit(provider.settings, keys)
}

export function foreignConnectionKeys(
  model: { readonly providerID: string; readonly canonical?: string },
  specifier: string | undefined,
) {
  return omittedKeys([model.canonical ?? model.providerID], specifier, false)
}

function omittedKeys(
  sources: readonly (string | undefined)[],
  specifier: string | undefined,
  includeInheritOnly: boolean,
) {
  const target = packageOwner(specifier)
  // Custom third-party packages own their constructor and request settings.
  if (!target) return [] as ConnectionKey[]
  return Array.from(new Set(sources)).flatMap((id) => {
    if (!isSourceID(id)) return []
    const rules: readonly Rule<ConnectionKey>[] = CONNECTION_SETTINGS[id]
    return rules.flatMap((rule) =>
      (rule.inheritOnly && !includeInheritOnly) || rule.owners.includes(target) ? [] : rule.keys,
    )
  })
}

function packageOwner(specifier: string | undefined) {
  if (!specifier) return undefined
  const name = Provider.packageName(specifier)
  const resolved = transcriptionEntrypoints.get(name) ?? AISDKNative.native(name, { providerID: "" }) ?? name
  const builtin = ProviderPackages.get(resolved)?.provider
  if (builtin) return builtin
  if (resolved === "gitlab-ai-provider") return Provider.ID.gitlab
  if (AISDKNative.SAP_AI_CORE_PACKAGES.includes(resolved)) return "sap-ai-core"
  return resolved.startsWith("@ai-sdk/") ? resolved.slice("@ai-sdk/".length).split("/")[0] : undefined
}

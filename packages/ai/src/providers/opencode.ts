import { SystemOne } from "../protocols/system-one.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"

export type Settings = ProviderPackage.Settings & { readonly apiKey?: string | false }

export const opencode = Provider.make({
  id: "opencode",
  baseURL: "https://opencode.ai/inference/systemone/v1",
  auth: Provider.apiKey("OPENCODE_API_KEY"),
  // Zen forwards TypeSafe's image opt-in header; text-only requests are unchanged with it.
  apis: { decision: SystemOne.api.with({ headers: { "TypeSafe-Danger-Zone-Images": "true" } }) },
})

export * as OpenCode from "./opencode.js"

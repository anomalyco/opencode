import { SystemOne } from "../protocols/system-one.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"

export type Settings = ProviderPackage.Settings & { readonly apiKey?: string | false }

export const typesafeAI = Provider.make({
  id: "typesafe-ai",
  baseURL: "https://api.typesafe.ai/v1",
  auth: Provider.apiKey("TYPESAFE_API_KEY"),
  metadataKey: "typesafe",
  // Required for images; text-only requests are unchanged with it.
  apis: { decision: SystemOne.api.with({ headers: { "TypeSafe-Danger-Zone-Images": "true" } }) },
})

export * as TypeSafeAI from "./typesafe-ai.js"

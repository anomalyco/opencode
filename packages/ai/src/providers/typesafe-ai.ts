import { SystemOne } from "../protocols/system-one.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/typesafe-ai.json" with { type: "json" }

export const typesafeAI = Provider.make({
  id: "typesafe-ai",
  baseURL: "https://api.typesafe.ai/v1",
  auth: Provider.apiKey("TYPESAFE_API_KEY"),
  metadataKey: "typesafe",
  // Required for images; text-only requests are unchanged with it.
  catalog,
  apis: { decision: SystemOne.api.with({ headers: { "TypeSafe-Danger-Zone-Images": "true" } }) },
})

export type Settings = Provider.SettingsOf<typeof typesafeAI>

export * as TypeSafeAI from "./typesafe-ai.js"

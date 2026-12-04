import type { GoogleInteractions } from "../../protocols/google-interactions.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { google } from "../google.js"

export type Settings = ProviderPackage.Settings &
  GoogleInteractions.ProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export const model: ProviderPackage.Model<Settings, GoogleInteractions.ProviderOptionsInput> = Provider.entrypoint(
  google,
  { api: "interactions" },
)

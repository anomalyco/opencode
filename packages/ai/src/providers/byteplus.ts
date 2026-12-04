import { BYTEPLUS_BASE_URL, SeedanceVideo } from "../protocols/seedance-video.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"

export type Settings = ProviderPackage.Settings & {
  readonly apiKey?: string | false
  readonly baseURL?: string
}

export type { SeedanceVideoOptions } from "../protocols/seedance-video.js"

export const byteplus = Provider.make({
  id: "byteplus",
  baseURL: BYTEPLUS_BASE_URL,
  auth: Provider.apiKey("BYTEPLUS_API_KEY"),
  apis: { video: SeedanceVideo.api },
})

export * as BytePlus from "./byteplus.js"

import { BYTEPLUS_BASE_URL, SeedanceVideo } from "../protocols/seedance-video.js"
import { Provider } from "../provider.js"

export type { SeedanceVideoOptions } from "../protocols/seedance-video.js"

export const byteplus = Provider.make({
  id: "byteplus",
  baseURL: BYTEPLUS_BASE_URL,
  auth: Provider.apiKey("BYTEPLUS_API_KEY"),
  apis: { video: SeedanceVideo.api },
})

export type Settings = Provider.SettingsOf<typeof byteplus>

export * as BytePlus from "./byteplus.js"

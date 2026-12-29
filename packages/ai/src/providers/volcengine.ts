import { SeedanceVideo, VOLCENGINE_BASE_URL } from "../protocols/seedance-video.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/volcengine.json" with { type: "json" }

export type { SeedanceVideoOptions } from "../protocols/seedance-video.js"

export const volcengine = Provider.make({
  id: "volcengine",
  baseURL: VOLCENGINE_BASE_URL,
  auth: Provider.apiKey("ARK_API_KEY"),
  catalog,
  apis: { video: SeedanceVideo.api },
})

export type Settings = Provider.SettingsOf<typeof volcengine>

export * as Volcengine from "./volcengine.js"

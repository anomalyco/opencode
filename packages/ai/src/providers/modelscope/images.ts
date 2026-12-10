import { ModelScopeImages, type ModelScopeImageOptions } from "../../protocols/modelscope-images.js"
import type { ProviderPackage } from "../../provider-package.js"
import { MediaRoute } from "../../route/media.js"
import { bearerRouteDefaults, toConfig } from "../settings.js"

export type Settings<Options = ModelScopeImageOptions> = ProviderPackage.Settings &
  Options & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

/** Headers the protocol requires on every call; user settings must not be able to override them (case-insensitive). */
const PROTECTED_HEADERS = new Set(["x-modelscope-async-mode", "x-modelscope-task-type"])

export const imageModel = (modelID: string, settings?: Settings) => {
  const config = toConfig<Settings<{}>>(settings)
  const headers = Object.fromEntries(
    Object.entries(config.headers ?? {}).filter(([key]) => !PROTECTED_HEADERS.has(key.toLowerCase())),
  )
  const defaults = bearerRouteDefaults({ ...config, headers }, "MODELSCOPE_API_KEY")
  const media = MediaRoute.deployment({ ...config, headers }, defaults.auth)
  return ModelScopeImages.model({ ...media, id: modelID, providerOptions: config.providerOptions })
}

export { imageModel as model }

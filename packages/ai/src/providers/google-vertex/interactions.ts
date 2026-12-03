import type { GoogleInteractions } from "../../protocols/google-interactions.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { googleVertex, type Settings as VertexSettings } from "../google-vertex.js"

export type Settings = VertexSettings<GoogleInteractions.ProviderOptionsInput>

export const model: ProviderPackage.Model<Settings, GoogleInteractions.ProviderOptionsInput> = Provider.entrypoint(
  googleVertex,
  { api: "interactions" },
)

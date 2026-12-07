import type { ProviderPackage } from "../../provider-package.js"
import { googleVertex, type Settings } from "../google-vertex.js"

export type { Settings } from "../google-vertex.js"

/** `gemini-embedding-2*` models use `embedContent`, which takes media; every other model the text-only `:predict`. */
export const model = (modelID: string, settings?: Settings & ProviderPackage.Settings) =>
  googleVertex(settings).embedding(modelID, {
    api: modelID.startsWith("gemini-embedding-2") ? "google-vertex-embed-content" : "google-vertex-predict-embeddings",
  })

import { Option } from "effect"
import { AISDKNative } from "../aisdk-native.js"
import { Model } from "../model.js"
import { Provider } from "../provider.js"
import { ProviderPackages } from "../provider-packages.js"
import {
  decodeApi,
  decodeMaxTokensField,
  decodeMediaInput,
  entries,
  knownFreeformFormat,
  type ModelType,
  type SourceModel,
} from "./schema.js"

export type RealtimeRoute = {
  readonly kind: "realtime"
  readonly protocol: string
  readonly baseURL?: string
}

export type PackagedRoute = {
  readonly kind: "packaged"
  readonly protocol: string
  readonly package: string
  readonly baseURL?: string
  readonly freeform?: Model.Capabilities["freeform"]
  readonly compatibility?: Model.Compatibility
}

export type Route = RealtimeRoute | PackagedRoute



/** Vertex needs separate handling for location and Express Mode before preferring `recommended_api`. */
export function shouldPreferRecommended(providerID: Provider.ID): boolean {
  return providerID !== Provider.ID.googleVertex
}

// How a model is asked for a service tier. The request code of each API puts the `serviceTier` setting where
// that API reads it.
export function tierRequest(protocol: string, tier: string) {
  // The Messages API calls its fast tier a speed.
  if (protocol === "messages" && tier === "fast") return { settings: { speed: "fast" } }
  // Converse only names Bedrock's own tiers. A model reads its own tier as one of its request fields.
  if (protocol === "converse" && tier !== "priority" && tier !== "flex")
    return { body: { additionalModelRequestFields: { service_tier: tier } } }
  return { settings: { serviceTier: tier } }
}

// Newer catalogs may name @opencode/ai entrypoints that older builds don't ship, so those count as no package.
function loadable(opencodeai: string | undefined, unknown: Set<string>) {
  const name = Provider.packageName(opencodeai)
  if (!name?.startsWith("@opencode/ai/") || ProviderPackages.has(name)) return opencodeai
  unknown.add(name)
  return undefined
}

export function routeModel(
  providerID: Provider.ID,
  model: SourceModel,
  type: ModelType,
  unknown: Set<string>,
  recommended: boolean,
): Route | undefined {
  // A chat model uses its first API with a package. Other types (image, decision...) only run through a
  // bundled opencode entrypoint whose derived kind matches `type`: a chat entrypoint loads a chat model,
  // which can't generate images or decisions.
  const apis = entries(model.api, decodeApi).map(
    ([protocol, entry]) => [protocol, entry, loadable(entry.sdk?.opencodeai, unknown)] as const,
  )
  // A voice session starts through the model's first API, by the API's name, with no package.
  if (type === "realtime") {
    const [protocol, api] = apis[0] ?? []
    if (!protocol || !api) return undefined
    return { kind: "realtime", protocol, ...(api.base_url ? { baseURL: api.base_url } : {}) }
  }
  // A transcription model names the transcription entrypoint of its `transcriptions` API (which may be a
  // protocol path or a provider package), kept for the model's caller to load.
  if (type === "transcription") {
    const api = apis.find(([protocol, entry]) => protocol === "transcriptions" && entry.sdk?.opencodeai)?.[1]
    if (!api?.sdk?.opencodeai) return undefined
    return {
      kind: "packaged",
      protocol: "transcriptions",
      package: api.sdk.opencodeai,
      ...(api.base_url ? { baseURL: api.base_url } : {}),
    }
  }
  const eligible = ([, entry, opencodeai]: (typeof apis)[number]) =>
    type === "chat" ? Boolean(opencodeai || entry.sdk?.aisdk) : ProviderPackages.serves(opencodeai, type)
  const preferred = recommended ? apis.find((api) => api[0] === model.recommended_api && eligible(api)) : undefined
  const [protocol, api, opencodeai] = preferred ?? apis.find(eligible) ?? []
  if (!protocol || !api) return undefined
  const aisdk = api.sdk?.aisdk
  const packageName =
    opencodeai ??
    (aisdk &&
      (AISDKNative.native(aisdk, {
        providerID,
        modelID: model.id,
        shape: protocol === "responses" ? "responses" : protocol === "chat-completions" ? "completions" : undefined,
      }) ??
        Provider.aisdk(aisdk)))
  if (!packageName) return undefined
  const maxTokensField = Option.getOrUndefined(decodeMaxTokensField(api.compatibility?.max_tokens_field))
  const mediaInput = Option.getOrUndefined(decodeMediaInput(api.compatibility?.media_input))
  const compatibility = {
    ...(api.compatibility?.reasoning_field ? { reasoningField: api.compatibility.reasoning_field } : {}),
    ...(maxTokensField ? { maxTokensField } : {}),
    ...(mediaInput ? { mediaInput } : {}),
    // Only a tested yes on this API turns one on. Unset or false keeps the protocol's own model-ID detection, and a
    // model-wide flag isn't read: it can describe another API, such as Chat Completions developer messages.
    ...(api.capabilities?.effort_updates === true ? { supportsEffortUpdates: true } : {}),
    ...(api.capabilities?.system_updates === true ? { supportsSystemUpdates: true } : {}),
  }
  return {
    kind: "packaged",
    protocol,
    package: packageName,
    freeform: api.capabilities?.tools?.freeform?.filter(knownFreeformFormat),
    // An empty base_url is how models.dev says it has no URL for the API.
    ...(ProviderPackages.buildsOwnURL(packageName) || !api.base_url ? {} : { baseURL: api.base_url }),
    ...(Object.keys(compatibility).length > 0 ? { compatibility } : {}),
  }
}
import type { Api } from "./api.js"
import type { CompactionOperations } from "./route/client.js"
import type { NativeOptions } from "./schema/index.js"

// Package-private: models carry an API as its view, with the record behind this key. Nothing outside the package can
// reach it, so the public types never show a codec, transport, auth handler or deferred base URL.
const API_INTERNAL = Symbol("opencode.ai.api")

type Shown = { readonly [API_INTERNAL]: Api.Any }

/**
 * The API as a model shows it: its name and kind, the base URL once known and the metadata key, and `with`, which
 * changes the record behind it. Plain to print and spread.
 */
export const view = <View extends Api.AnyApi>(api: Api.Any, modelID: string): View & Api.Host => {
  const record: Api.Any & { readonly with: (patch: never) => Api.Any } = api
  const baseURL = typeof api.baseURL === "function" ? api.baseURL(modelID) : api.baseURL
  const shown = {
    name: api.name,
    kind: api.kind,
    baseURL: typeof baseURL === "string" ? baseURL : undefined,
    metadataKey: api.metadataKey,
    with: (patch: never) => view(record.with(patch), modelID),
    [API_INTERNAL]: api,
  }
  // A view shows what its record's type shows, and `with` takes the patch the record's own `with` takes.
  return shown as unknown as View & Api.Host
}

/** The record behind a model's API, or the record itself for an API used as built. */
export function internal(
  api: Api.LanguageApi<string, NativeOptions, Api.CompactionCapability | undefined>,
  // The body type is internal to the codec.
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
): Api.Http<string, CompactionOperations | undefined, any, any>
export function internal<K extends Api.Kind>(api: Api.KindMap[K]["view"] & { readonly kind: K }): Api.KindMap[K]["api"]
export function internal<K extends Api.Kind>(api: Api.KindMap[K]["view"]): Api.KindMap[K]["api"]
export function internal(api: Api.AnyApi): Api.Any {
  if (isShown(api)) return api[API_INTERNAL]
  if (isRecord(api)) return api
  throw new Error(`The ${api.name} API was not built by Api.http or Api.make`)
}

const isShown = (api: object): api is Shown => API_INTERNAL in api

// Every built API has a protocol; views from `@opencode/ai/apis` and providers are the records themselves.
const isRecord = (api: object): api is Api.Any => "protocol" in api

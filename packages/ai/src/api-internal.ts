import { ConfigProvider, Effect } from "effect"
import type { Api } from "./api.js"
import type { CompactionOperations } from "./route/client.js"
import type { NativeOptions } from "./schema/index.js"

// Package-private: models carry an API as its view, with the record behind this key. Nothing outside the package can
// reach it, so the public types never show a codec, transport, auth handler or deferred base URL.
const API_INTERNAL = Symbol("opencode.ai.api")

type Shown = { readonly [API_INTERNAL]: Api.Any }

/**
 * The API as a model shows it: its name and kind, the base URL, the metadata key, a language API's typed `native` keys
 * and `with`, which changes the record behind it. Plain to print and spread. A base URL built from settings or the environment is read here, when
 * the model is made, and a setting that names no valid host throws an `AIError` with a `ProviderConfiguration` reason.
 */
export const view = <View extends Api.AnyApi>(api: Api.Any, modelID: string): View & Api.Host => {
  const built = typeof api.baseURL === "function" ? api.baseURL(modelID) : api.baseURL
  const baseURL = Effect.isEffect(built) ? readNow(built) : built
  const record: Api.Any & { readonly with: (patch: never) => Api.Any } =
    baseURL === api.baseURL ? api : { ...api, baseURL }
  const shown = {
    name: api.name,
    kind: api.kind,
    baseURL,
    metadataKey: api.metadataKey,
    ...(api.kind === "language" && api.media !== undefined ? { media: api.media } : {}),
    ...(api.kind === "language" && !isCustom(api) ? { nativeKeys: api.protocol.nativeKeys } : {}),
    with: (patch: never) => view(record.with(patch), modelID),
    [API_INTERNAL]: record,
  }
  // A view shows what its record's type shows, and `with` takes the patch the record's own `with` takes.
  return shown as unknown as View & Api.Host
}

/**
 * Runs a settings effect now against the environment as it is: the default provider keeps the environment it first
 * read, so a fresh one is used. Throws the effect's error.
 */
export const readNow = <A, E>(effect: Effect.Effect<A, E>) =>
  Effect.runSync(effect.pipe(Effect.provideService(ConfigProvider.ConfigProvider, ConfigProvider.fromEnv())))

/** A per-API default for a model with this ID. */
export const byModel = <A extends object>(value: Api.ByModel<A> | undefined, modelID: string) =>
  typeof value === "function" ? value(modelID) : value

/** The record behind a model's API, or the record itself for an API used as built. */
export function internal(
  api: Api.LanguageApi<string, NativeOptions, Api.CompactionCapability | undefined>,
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- the body type is internal to the codec
): Api.Http<string, CompactionOperations | undefined, any, never> | Api.Custom
export function internal<K extends Api.Kind>(api: Api.KindMap[K]["view"] & { readonly kind: K }): Api.KindMap[K]["api"]
export function internal<K extends Api.Kind>(api: Api.KindMap[K]["view"]): Api.KindMap[K]["api"]
export function internal(api: Api.AnyApi): Api.Any {
  if (isShown(api)) return api[API_INTERNAL]
  if (isRecord(api)) return api
  throw new Error(`The ${api.name} API was not built by Api.http or Api.make`)
}

/** Whether a language API came from `Api.make`: it has no codec, endpoint or transport. */
export const isCustom = (api: Api.Language): api is Api.Custom => "run" in api

/** The built-in API behind a model, the one with a codec; none for an API from `Api.make`. */
export const httpApi = (model: {
  readonly api: Api.LanguageApi<string, NativeOptions, Api.CompactionCapability | undefined>
}) => {
  const api = internal(model.api)
  return isCustom(api) ? undefined : api
}

const isShown = (api: object): api is Shown => API_INTERNAL in api

// Every built API has a protocol or, from `Api.make`, a `run`; views from `@opencode/ai/apis` and providers are the
// records themselves.
const isRecord = (api: object): api is Api.Any => "protocol" in api || "run" in api

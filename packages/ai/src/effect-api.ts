export * as Api from "./effect-api.js"

import type {
  AnyApi,
  BaseURL,
  CompactionCapability,
  DecisionApi,
  EmbeddingApi,
  LanguageApi,
  LanguageSettings,
  MediaApi,
  MediaKind,
  MediaSettings,
} from "./api.js"
import type { DecisionModelCompatibility, DecisionOptions } from "./decision.js"
import type { EmbeddingOptions } from "./embedding.js"
import type { NativeOptions } from "./schema/index.js"

// `Api` for the Effect API: custom language APIs and Effect-typed `with` (taking a deferred `Effect` `baseURL`).
// Built-in wire APIs come from `@opencode/ai/apis`.

export { make } from "./api.js"
export type { Context, StreamFunction } from "./api.js"

/** `Api.LanguageSettings` with `baseURL` also accepting an `Effect` read when a model is made. */
export interface EffectLanguageSettings extends Omit<LanguageSettings, "baseURL"> {
  readonly baseURL?: BaseURL
}

/** `Api.MediaSettings` with `baseURL` also accepting an `Effect` read when a model is made. */
export interface EffectMediaSettings extends Omit<MediaSettings, "baseURL"> {
  readonly baseURL?: BaseURL
}

/**
 * A copy of `api` with `settings` applied, where `baseURL` may be a string or an `Effect` read when a model is made.
 * For a plain string `baseURL`, `api.with(settings)` works directly on APIs from `@opencode/ai/apis`.
 */
function withSettings<
  Name extends string,
  Options extends NativeOptions,
  Compact extends CompactionCapability | undefined,
  Next extends NativeOptions = Options,
>(api: LanguageApi<Name, Options, Compact>, settings: EffectLanguageSettings): LanguageApi<Name, Next, Compact>
function withSettings<Name extends string, K extends MediaKind, Options extends NativeOptions>(
  api: MediaApi<Name, K, Options>,
  settings: EffectMediaSettings,
): MediaApi<Name, K, Options>
function withSettings<Name extends string, Options extends DecisionOptions, Next extends DecisionOptions = Options>(
  api: DecisionApi<Name, Options>,
  settings: EffectMediaSettings & { readonly compatibility?: DecisionModelCompatibility },
): DecisionApi<Name, Next>
function withSettings<Name extends string, Options extends EmbeddingOptions, Next extends EmbeddingOptions = Options>(
  api: EmbeddingApi<Name, Options>,
  settings: EffectMediaSettings & { readonly maxValues?: number },
): EmbeddingApi<Name, Next>
function withSettings(
  api: AnyApi,
  settings:
    | EffectLanguageSettings
    | (EffectMediaSettings & { readonly compatibility?: DecisionModelCompatibility; readonly maxValues?: number }),
): AnyApi {
  return (api as { readonly with: (patch: unknown) => AnyApi }).with(settings)
}

export { withSettings as with }

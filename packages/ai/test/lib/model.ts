import type { Api } from "../../src/api.js"
import {
  ModelID,
  Provider,
  ProviderID,
  type AuthSource,
  type LanguageModel,
  type Model,
  type ModelOptions,
  type NativeOptions,
  type RequestOptions,
} from "../../src/effect.js"
import { sourceOf } from "../../src/auth-source.js"
import { mergeRequestOptions } from "../../src/schema/index.js"

/**
 * A language model on `api` for `provider`, built the one public way: a provider serving `api` and its `model`. An
 * `auth` or `options` given goes over what the provider builds. To change a model, spread it in with the fields to
 * change; spread `auth: undefined` too when the new `api` brings its own auth, so the provider derives the credential.
 */
export const languageModel = <
  Options extends NativeOptions = NativeOptions,
  Compact extends Api.CompactionCapability | undefined = Api.CompactionCapability | undefined,
>(
  input: Omit<Provider.Definition, "api"> & {
    readonly id: string
    readonly provider: string
    readonly api: Api.LanguageApi<string, NativeOptions, Compact>
    readonly auth?: AuthSource
    readonly options?: RequestOptions
  },
): LanguageModel<Options, Compact> => {
  const model = Provider.make({ id: input.provider, apis: { language: input.api } })().model(input.id, {
    capabilities: input.capabilities,
    compatibility: input.compatibility,
    limits: input.limits,
    cost: input.cost,
    modalities: input.modalities,
  })
  return {
    ...model,
    auth: input.auth ?? model.auth,
    options: mergeRequestOptions(model.options, input.options),
  } as LanguageModel<Options, Compact>
}

/** A model on `api` for `provider`, as a provider's accessor builds one. */
export const bind = <K extends Exclude<Api.Kind, "language">>(
  api: Api.KindMap[K]["api"],
  provider: string,
  input: { readonly id: string; readonly options?: ModelOptions },
) =>
  ({
    ...input,
    kind: api.kind,
    id: ModelID.make(input.id),
    provider: ProviderID.make(provider),
    api,
    auth: sourceOf(api.auth),
  }) as unknown as Model<K>

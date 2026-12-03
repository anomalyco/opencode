import type { Config, Redacted } from "effect"
import { Api } from "./api.js"
import type { DecisionModel } from "./decision.js"
import type { EmbeddingModel } from "./embedding.js"
import { Auth } from "./route/auth.js"
import { LanguageModel, mergeRequestOptions, ProviderID, type ProviderOptions } from "./schema/index.js"

/** An API key read from `env` when none is passed, sent as `Authorization: Bearer` unless the options say otherwise. */
export const apiKey = Auth.apiKey

// Lists of APIs erase the request type once an API is built.
type OfKind<K extends Api.Kind> = K extends "language"
  ? Api.Language
  : K extends Api.MediaKind
    ? // oxlint-disable-next-line typescript-eslint/no-explicit-any
      Api.Media<string, K, any>
    : K extends "decision"
      ? // oxlint-disable-next-line typescript-eslint/no-explicit-any
        Api.Decision<string, any>
      : // oxlint-disable-next-line typescript-eslint/no-explicit-any
        Api.Embedding<string, any>

/** The APIs a provider serves, by kind. The first listed for a kind is that kind's default. */
export type Apis = { readonly [K in Api.Kind]?: OfKind<K> | ReadonlyArray<OfKind<K>> }

type Listed<L> = L extends ReadonlyArray<infer E> ? E : L

/** Every API the provider serves. */
export type ApiOf<A extends Apis> = Listed<NonNullable<A[keyof A]>>

/** Names of every API the provider serves. */
export type ApiName<A extends Apis> = ApiOf<A> extends { readonly name: infer Name extends string } ? Name : never

type First<L> = L extends readonly [infer Head, ...ReadonlyArray<unknown>] ? Head : Listed<L>

/** The API a model gets when none is named: the first language API, else any of them. */
type DefaultApi<A extends Apis> = [NonNullable<A["language"]>] extends [never]
  ? ApiOf<A>
  : First<NonNullable<A["language"]>>

type Named<A extends Apis, Name> = [Name] extends [never] ? DefaultApi<A> : Extract<ApiOf<A>, { readonly name: Name }>

/** The provider options a language API's models take. */
export type OptionsOf<T> =
  T extends Api.Http<string, infer _Compact, infer _Body, infer Options> ? Options : ProviderOptions

/** The model an API builds; a language model's provider options are typed `Options`. */
export type ModelOf<T, Options extends ProviderOptions = OptionsOf<T>> =
  T extends Api.Http<string, infer Compact, infer _Body, infer _Options>
    ? LanguageModel<Options, Compact>
    : T extends Api.Media<string, Api.MediaKind, infer Request>
      ? Request["model"]
      : T extends Api.Decision<string, infer DecisionOptions>
        ? DecisionModel<DecisionOptions>
        : T extends Api.Embedding<string, infer EmbeddingOptions>
          ? EmbeddingModel<EmbeddingOptions>
          : never

/** `false` sends no credential: a keyless host. */
export type ApiKey = string | Redacted.Redacted<string> | Config.Config<string | Redacted.Redacted<string>> | false

/**
 * What any provider takes: the connection settings, plus anything else, which every request sends as a provider
 * option. Headers, query and body go on every request; `baseURL` replaces every API's.
 */
export interface Settings {
  readonly apiKey?: ApiKey
  readonly baseURL?: string
  readonly headers?: Readonly<Record<string, string>>
  readonly query?: Readonly<Record<string, string>>
  readonly body?: Readonly<Record<string, unknown>>
  readonly [key: string]: unknown
}

export interface Input<A extends Apis> {
  readonly id: string
  /** Shared by every API that sets none with `with`. */
  readonly baseURL?: Api.BaseURL
  /** Shared by every API that sets none with `with`. Omit for a keyless host. */
  readonly auth?: Auth.Authentication
  /** `providerMetadata` namespace, when it differs from `id`. */
  readonly metadataKey?: string
  readonly apis: A
}

export interface Provider<A extends Apis = Apis> {
  readonly id: ProviderID
  readonly apis: A
  /** A model on this provider: its first language API unless `api` names another. */
  readonly model: <const Name extends ApiName<A> = never, Options extends ProviderOptions = OptionsOf<Named<A, Name>>>(
    modelID: string,
    options?: { readonly api?: Name },
  ) => ModelOf<Named<A, Name>, Options>
}

/**
 * A provider from plain data: the function from settings to the provider. Making one reads nothing; credentials and
 * the environment are read when a request is sent.
 */
export const make =
  <const A extends Apis>(input: Input<A>) =>
  (settings: Settings = {}): Provider<A> => ({
    id: ProviderID.make(input.id),
    apis: input.apis,
    model: <const Name extends ApiName<A> = never, Options extends ProviderOptions = OptionsOf<Named<A, Name>>>(
      modelID: string,
      options?: { readonly api?: Name },
    ) => bind(input, settings, select(input, options?.api), modelID) as ModelOf<Named<A, Name>, Options>,
  })

/**
 * The `model(modelID, settings)` a package path exports: the provider built from the settings, and the model on the
 * API it names.
 */
export const entrypoint =
  <S extends Settings, A extends Apis, const Name extends ApiName<A> = never>(
    provider: (settings?: S) => Provider<A>,
    options?: { readonly api?: Name },
  ) =>
  <Options extends ProviderOptions = OptionsOf<Named<A, Name>>>(
    modelID: string,
    settings?: S,
  ): ModelOf<Named<A, Name>, Options> =>
    provider(settings).model<Name, Options>(modelID, options)

const listed = (apis: Apis): ReadonlyArray<Api.Any> =>
  Object.values(apis).flatMap((value: Apis[Api.Kind]) =>
    value === undefined ? [] : Array.isArray(value) ? value : [value as Api.Any],
  )

const select = <A extends Apis>(input: Input<A>, name: string | undefined): Api.Any => {
  const apis = listed(input.apis)
  const language = listed({ language: input.apis.language })
  const selected = name === undefined ? (language[0] ?? apis[0]) : apis.find((api) => api.name === name)
  // A name outside the provider's APIs is a type error; only untyped callers reach this.
  if (selected === undefined) throw new Error(`${input.id} serves no API named ${name}`)
  return selected
}

const bind = <A extends Apis>(input: Input<A>, settings: Settings, api: Api.Any, modelID: string): unknown => {
  const { apiKey, baseURL, headers, query, body, ...providerOptions } = settings
  const connection = {
    baseURL: baseURL ?? Api.baseURL(api.baseURL, modelID) ?? input.baseURL,
    query: query === undefined ? api.query : { ...api.query, ...query },
    auth: Auth.fromAuthentication(api.auth ?? input.auth, apiKey),
    metadataKey: api.metadataKey ?? input.metadataKey ?? input.id,
  }
  // Empty overlays send nothing, so they are left off the model like absent ones.
  const http = isEmpty(headers) && isEmpty(body) ? undefined : { headers: nonEmpty(headers), body: nonEmpty(body) }
  const options = Object.keys(providerOptions).length === 0 ? undefined : providerOptions
  if (api.kind === "language")
    return LanguageModel.make({
      id: modelID,
      provider: input.id,
      api: api.with(connection),
      options: mergeRequestOptions({ http, providerOptions: options }),
      capabilities: api.capabilities,
      compatibility: Api.byModel(api.compatibility, modelID),
    })
  const transport = http === undefined ? undefined : { http }
  if (api.kind === "decision")
    return Api.bind(api.with(connection), input.id).model({ id: modelID, transport, providerOptions: options })
  if (api.kind === "embedding")
    return Api.bind(api.with(connection), input.id).model({ id: modelID, transport, providerOptions: options })
  return Api.bind(api.with(connection), input.id).model({ id: modelID, transport, providerOptions: options })
}

const isEmpty = (record: object | undefined) => record === undefined || Object.keys(record).length === 0

const nonEmpty = <A extends object>(record: A | undefined) => (isEmpty(record) ? undefined : record)

export * as Provider from "./provider.js"

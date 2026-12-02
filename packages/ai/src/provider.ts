import { Exit, Schema } from "effect"
import { Api } from "./api.js"
import type { ProviderPackage } from "./provider-package.js"
import { Auth } from "./route/auth.js"
import { AuthOptions, type ApiKey } from "./route/auth-options.js"
import type { CompactionOperations } from "./route/client.js"
import {
  type Capabilities,
  type LanguageModel,
  LanguageModelCompatibility,
  mergeCapabilities,
  mergeJsonRecords,
  mergeProviderOptions,
  mergeRequestOptions,
  ProviderConfigurationError,
  ProviderID,
  type ProviderOptions,
  type RequestOptions,
} from "./schema/index.js"

/** How a provider authenticates. The kind tells callers whether an API key applies. */
export type Authentication =
  | {
      readonly kind: "api-key"
      /** Environment variables tried in order when no key is passed, read when a model is bound. */
      readonly env: ReadonlyArray<string>
      readonly apply: (credential: Auth.Credential) => Auth.Definition
    }
  | { readonly kind: "none" }
  | { readonly kind: "custom"; readonly definition: Auth.Definition }

/** An API key read from `env` unless one is passed, sent as `Authorization: Bearer` unless `apply` says otherwise. */
export const apiKey = (
  env: string | ReadonlyArray<string>,
  apply: (credential: Auth.Credential) => Auth.Definition = (credential) => credential.bearer(),
): Authentication => ({ kind: "api-key", env: typeof env === "string" ? [env] : env, apply })

export const keyless: Authentication = { kind: "none" }

export const custom = (definition: Auth.Definition): Authentication => ({ kind: "custom", definition })

/** An API a provider serves, with the facts that differ for that API on this provider. */
export interface Entry<A extends Api.Any = Api.Any> {
  readonly api: A
  /** Replaces the provider's base URL for this API. */
  readonly baseURL?: string
  /** Route id in diagnostics, errors and cache policy. Defaults to `<provider>-<api name>`. */
  readonly diagnosticID?: string
  /** `providerMetadata` namespace for this API, over the provider's. */
  readonly metadataKey?: string
  readonly capabilities?: Capabilities
  readonly compatibility?: LanguageModelCompatibility.Input
}

type OfKind<K extends Api.Kind> = Extract<Api.Any, { readonly kind: K }>
type EntryOf<K extends Api.Kind> = OfKind<K> | Entry<OfKind<K>>

/** The APIs a provider serves, by kind. The first listed for a kind is that kind's default. */
export type Apis = { readonly [K in Api.Kind]?: EntryOf<K> | ReadonlyArray<EntryOf<K>> }

type EntryName<E> = E extends { readonly api: { readonly name: infer Name extends string } }
  ? Name
  : E extends { readonly name: infer Name extends string }
    ? Name
    : never

type Listed<L> = L extends ReadonlyArray<infer E> ? E : L

/** Kinds the provider serves at least one API for. */
export type KindOf<A extends Apis> = {
  [K in keyof A & Api.Kind]-?: [Listed<NonNullable<A[K]>>] extends [never] ? never : K
}[keyof A & Api.Kind]

/** Names of every API the provider serves, or of one kind's. */
export type ApiName<A extends Apis, K extends Api.Kind = KindOf<A>> = EntryName<Listed<NonNullable<A[K & keyof A]>>>

/** The first name listed twice in one kind, or never. */
type Duplicate<L, Seen extends string = never> = L extends readonly [infer Head, ...infer Rest]
  ? EntryName<Head> extends Seen
    ? EntryName<Head>
    : Duplicate<Rest, Seen | EntryName<Head>>
  : never

type Duplicates<A extends Apis> = { [K in keyof A]: Duplicate<A[K]> }[keyof A]

/** Connection settings any provider takes. Headers, query and body merge by key over earlier ones. */
export interface Connection {
  readonly apiKey?: ApiKey
  /** Replaces the base URL of every API the provider serves. */
  readonly baseURL?: string
  readonly headers?: Readonly<Record<string, string>>
  readonly query?: Readonly<Record<string, string>>
  readonly body?: Readonly<Record<string, unknown>>
  readonly providerOptions?: ProviderOptions
}

/** What `resolve` may set for one bound model. Each field replaces the default. */
export interface Resolved {
  readonly baseURL?: string
  readonly auth?: Auth.Definition
  /** Wire headers every request on this model sends. */
  readonly headers?: Record<string, string>
  readonly query?: Record<string, string>
}

export interface Input<A extends Apis, Fields extends Schema.Struct.Fields> {
  readonly id: string
  /** Shared by every API unless its entry sets its own. */
  readonly baseURL?: string
  readonly auth: Authentication
  readonly apis: A
  /** `providerMetadata` namespace. Unset routes read the provider id. */
  readonly metadataKey?: string
  readonly capabilities?: Capabilities
  /** Capabilities by model ID `*` glob, over the provider's and the entry's. */
  readonly models?: Readonly<Record<string, Capabilities>>
  readonly compatibility?: LanguageModelCompatibility.Input
  /** Request options every model starts from. */
  readonly options?: RequestOptions | ((modelID: string) => RequestOptions | undefined)
  /** The provider's own settings, beside the connection settings. Decoded when a model is bound. */
  readonly settings?: Schema.Struct<Fields> & Schema.ConstraintDecoder<unknown>
  /** Host facts that depend on the provider's settings, the API or the model. */
  readonly resolve?: (input: {
    readonly settings: Schema.Struct.Type<Fields>
    readonly api: string
    readonly modelID: string
    /** The base URL before `resolve`: the caller's, else the entry's, else the provider's. */
    readonly baseURL: string | undefined
  }) => Resolved
}

/** Settings `with` takes: connection settings plus the provider's own. */
export type Settings<Fields extends Schema.Struct.Fields> = Connection & Partial<Schema.Struct.Type<Fields>>

export interface Definition<A extends Apis = Apis, Fields extends Schema.Struct.Fields = {}> {
  readonly id: ProviderID
  readonly apis: A
  /** A copy with these settings applied over this provider's. */
  readonly with: (settings: Settings<Fields>) => Definition<A, Fields>
  /** A model on this provider. The verb that runs it picks the kind; `api` pins one by name. */
  readonly model: <const Name extends ApiName<A> = never>(
    modelID: string,
    options?: { readonly api?: Name },
  ) => Model<Definition<A, Fields>>
  readonly input: Input<A, Fields>
  readonly connection: Connection
  readonly values: Readonly<Record<string, unknown>>
}

// Models and entrypoints take any provider; what they return is typed by the caller.
// oxlint-disable-next-line typescript-eslint/no-explicit-any
export type AnyProvider = Definition<any, any>

/** A model on a provider: a plain record. Binding it to a kind builds the runnable model. */
export interface Model<P extends AnyProvider = AnyProvider> {
  readonly provider: P
  readonly id: string
  readonly api?: string
}

export const make = <const A extends Apis, Fields extends Schema.Struct.Fields = {}>(
  input: Input<A, Fields> &
    ([Duplicates<A>] extends [never] ? unknown : { readonly apis: `API ${Duplicates<A>} is listed twice` }),
): Definition<A, Fields> => {
  Object.entries(input.apis).forEach(([kind, listed]) => {
    const names = entries(listed).map((entry) => entry.api.name)
    const twice = names.find((name, index) => names.indexOf(name) !== index)
    if (twice !== undefined) throw new Error(`Provider ${input.id} lists ${kind} API ${twice} twice`)
  })
  return build(input, {}, {})
}

const build = <A extends Apis, Fields extends Schema.Struct.Fields>(
  input: Input<A, Fields>,
  connection: Connection,
  values: Readonly<Record<string, unknown>>,
): Definition<A, Fields> => {
  const provider: Definition<A, Fields> = {
    id: ProviderID.make(input.id),
    apis: input.apis,
    input,
    connection,
    values,
    with: (settings) => {
      const own = new Set(Object.keys(input.settings?.fields ?? {}))
      const pick = (keep: boolean) =>
        Object.fromEntries(
          Object.entries(settings).filter(([key, value]) => own.has(key) === keep && value !== undefined),
        )
      return build(input, mergeConnection(connection, pick(false)), { ...values, ...pick(true) })
    },
    model: (modelID, options) => ({
      provider,
      id: modelID,
      ...(options?.api === undefined ? {} : { api: options.api }),
    }),
  }
  return provider
}

/**
 * The runnable model for a kind: the pinned API of that kind, else the kind's default, bound to this provider's
 * host facts. Credentials and environment variables are read here, not when the provider is made.
 */
export const bind = <A extends Apis, Fields extends Schema.Struct.Fields, K extends KindOf<A>>(
  model: Model<Definition<A, Fields>>,
  kind: K,
): LanguageModel => {
  const provider = model.provider
  const input = provider.input
  const listed = entries(input.apis[kind])
  const entry = model.api === undefined ? listed[0] : listed.find((item) => item.api.name === model.api)
  if (entry === undefined)
    throw new ProviderConfigurationError({
      provider: provider.id,
      message:
        model.api === undefined
          ? `${provider.id} serves no ${kind} API`
          : `${provider.id} does not serve a ${kind} API named ${model.api}`,
    })
  const baseURL = provider.connection.baseURL ?? entry.baseURL ?? input.baseURL
  const settings = decodeSettings(provider)
  const resolved =
    input.resolve?.({
      settings,
      api: entry.api.name,
      modelID: model.id,
      baseURL,
    }) ?? {}
  const host = {
    provider: provider.id,
    diagnosticID: entry.diagnosticID ?? `${provider.id}-${entry.api.name}`,
    metadataKey: entry.metadataKey ?? input.metadataKey,
    baseURL: resolved.baseURL ?? baseURL,
    query: resolved.query ?? provider.connection.query,
    auth: resolved.auth ?? authentication(input.auth, provider.connection),
    headers: resolved.headers,
    options: mergeRequestOptions(
      typeof input.options === "function" ? input.options(model.id) : input.options,
      requestOptions(provider.connection),
    ),
    capabilities: mergeCapabilities(
      input.capabilities,
      entry.capabilities,
      Api.modelCapabilities(input.models, model.id),
    ),
  }
  if ("protocol" in entry.api && host.baseURL === undefined)
    throw new ProviderConfigurationError({
      provider: provider.id,
      message: `${provider.id} needs a baseURL for ${entry.api.name}`,
    })
  const compatibility =
    input.compatibility === undefined && entry.compatibility === undefined
      ? undefined
      : { ...input.compatibility, ...entry.compatibility }
  return Api.bind(entry.api, host).model({ id: model.id, compatibility })
}

/**
 * The `model(modelID, settings)` function a package path exports. Settings are flat: `apiKey`, `baseURL`, `headers`
 * and `body` are connection settings, the keys of the provider's `settings` schema are its own settings, and every
 * other key is a provider option.
 */
export const entrypoint =
  <
    PackageSettings extends ProviderPackage.Settings = ProviderPackage.Settings,
    Options extends ProviderOptions = ProviderOptions,
    Compact extends CompactionOperations | undefined = CompactionOperations | undefined,
    A extends Apis = Apis,
    Fields extends Schema.Struct.Fields = {},
  >(
    provider: Definition<A, Fields>,
    options: { readonly kind: KindOf<A>; readonly api?: ApiName<A> },
  ): ProviderPackage.Model<PackageSettings, Options, Compact> =>
  (modelID, ...rest) => {
    const settings: ProviderPackage.Settings = rest[0] ?? {}
    const own = new Set(Object.keys(provider.input.settings?.fields ?? {}))
    const connection = new Set(["apiKey", "baseURL", "headers", "body"])
    const pick = (keep: (key: string) => boolean) =>
      Object.fromEntries(Object.entries(settings).filter(([key]) => keep(key)))
    const configured = provider.with({
      ...pick((key) => connection.has(key) || own.has(key)),
      providerOptions: pick((key) => !connection.has(key) && !own.has(key)),
    } as Settings<Fields>)
    return bind(configured.model(modelID, { api: options.api }), options.kind) as LanguageModel<Options, Compact>
  }

const entries = (listed: Apis[Api.Kind]): ReadonlyArray<Entry> => {
  if (listed === undefined) return []
  const items: ReadonlyArray<Api.Any | Entry> = Array.isArray(listed) ? listed : [listed]
  return items.map((item) => ("api" in item ? item : { api: item }))
}

const decodeSettings = <Fields extends Schema.Struct.Fields>(provider: Definition<Apis, Fields>) => {
  if (provider.input.settings === undefined) return {} as Schema.Struct.Type<Fields>
  const decoded = Schema.decodeUnknownExit(provider.input.settings)(provider.values)
  if (Exit.isSuccess(decoded)) return decoded.value
  throw new ProviderConfigurationError({
    provider: provider.id,
    message: `Invalid ${provider.id} settings: ${String(decoded.cause)}`,
  })
}

const mergeConnection = (base: Connection, next: Connection): Connection => ({
  apiKey: next.apiKey ?? base.apiKey,
  baseURL: next.baseURL ?? base.baseURL,
  headers: merged(base.headers, next.headers),
  query: merged(base.query, next.query),
  body: mergeJsonRecords(base.body, next.body),
  providerOptions: mergeProviderOptions(base.providerOptions, next.providerOptions),
})

const merged = <A extends object>(base: A | undefined, next: A | undefined) =>
  base === undefined ? next : next === undefined ? base : { ...base, ...next }

const requestOptions = (connection: Connection): RequestOptions | undefined =>
  mergeRequestOptions({
    http: { headers: connection.headers, body: connection.body },
    providerOptions: connection.providerOptions,
  })

const authentication = (auth: Authentication, connection: Connection): Auth.Definition => {
  if (auth.kind === "none") return Auth.none
  if (auth.kind === "custom") return auth.definition
  return AuthOptions.apiKey({ apiKey: connection.apiKey }, auth.env, auth.apply)
}

export * as Provider from "./provider.js"

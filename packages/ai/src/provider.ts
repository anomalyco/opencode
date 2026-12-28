import { Effect, Struct } from "effect"
import { Api } from "./api.js"
import { configurationError } from "./provider-error.js"
import { byModel, internal, view } from "./api-internal.js"
import { custom, sourceOf, type AuthSource } from "./auth-source.js"
import type { Model } from "./model.js"
import type { ProviderPackage } from "./provider-package.js"
import { Auth } from "./route/auth.js"
import { Secret, type ApiKeyInput } from "./secret.js"
import { isRecord } from "./utils/record.js"
import {
  AIError,
  type Capabilities,
  type Cost,
  type LanguageModel,
  type LanguageModelCompatibility,
  ModelID,
  type Limits,
  mergeCapabilities,
  mergeRequestOptions,
  type Modalities,
  ProviderID,
  type NativeOptions,
} from "./schema/index.js"

/** An API key read from `env` when none is passed, sent as `Authorization: Bearer` unless the options say otherwise. */
export const apiKey = Auth.apiKey

/** The APIs a provider serves, by kind. The first listed for a kind is that kind's default. */
export type Apis = { readonly [K in Api.Kind]?: Api.KindMap[K]["view"] | ReadonlyArray<Api.KindMap[K]["view"]> }

type Listed<L> = L extends ReadonlyArray<infer E> ? E : L

/** Every API the provider serves. */
export type ApiOf<A extends Apis> = Listed<NonNullable<A[keyof A]>>

/** Names of every API the provider serves. */
export type ApiName<A extends Apis> = ApiOf<A> extends { readonly name: infer Name extends string } ? Name : never

type First<L> = L extends readonly [infer Head, ...ReadonlyArray<unknown>] ? Head : Listed<L>

/** The API a package path uses when it names none: the first language API, else any of them. */
type DefaultApi<A extends Apis> = [NonNullable<A["language"]>] extends [never]
  ? ApiOf<A>
  : First<NonNullable<A["language"]>>

type Named<A extends Apis, Name> = [Name] extends [never] ? DefaultApi<A> : Extract<ApiOf<A>, { readonly name: Name }>

/**
 * A language model in full: the language API it is reached through (the provider's first when omitted) and what is known
 * about it. Passed to `model`, it is used as given, and the provider's bundled entry for the ID is not read.
 */
export interface Definition<Name extends string = string> {
  readonly api?: Name
  readonly capabilities?: Capabilities
  readonly compatibility?: LanguageModelCompatibility
  readonly limits?: Limits
  readonly cost?: Cost
  readonly modalities?: Modalities
}

/** A provider's bundled models: each one's `Definition` without `api`, grouped by the API it defaults to. */
export type Catalog = { readonly [api: string]: { readonly [modelID: string]: object } }

/** Each bundled model's ID and the name of the API it defaults to. */
export type Bundle = { readonly [modelID: string]: string }

// Only IDs and API names reach the provider's type, so declarations don't carry the catalog.
type BundleOf<C extends Catalog> = {
  readonly [ID in { [Name in keyof C]: keyof C[Name] & string }[keyof C]]: {
    [Name in keyof C]: ID extends keyof C[Name] ? Name & string : never
  }[keyof C]
}

// Bundled model IDs whose catalog maps them to an API of kind `K`.
type BundledID<A extends Apis, B extends Bundle, K extends Api.Kind> = {
  [ID in keyof B & string]: [Extract<B[ID], KindName<A, K>>] extends [never] ? never : ID
}[keyof B & string]

// The API a bundled model defaults to for kind `K`; the provider's first API of that kind for any other ID.
type Bundled<A extends Apis, B extends Bundle, K extends Api.Kind, ID> = NamedOfKind<
  A,
  K,
  ID extends keyof B ? Extract<B[ID], KindName<A, K>> : never
>

/** The accessor each kind's models are built with: `model` for language, the kind's name for every other. */
export type AccessorName<K extends Api.Kind> = Api.KindMap[K]["accessor"]

// Every kind's accessor, in the order a provider lists them.
const ACCESSORS: { readonly [K in Api.Kind]: AccessorName<K> } = {
  image: "image",
  video: "video",
  embedding: "embedding",
  decision: "decision",
  speech: "speech",
  transcription: "transcription",
  language: "model",
}

const KINDS = Struct.keys(ACCESSORS)

type KindApi<A extends Apis, K extends Api.Kind> = Listed<NonNullable<A[K]>>

type KindName<A extends Apis, K extends Api.Kind> =
  KindApi<A, K> extends { readonly name: infer Name extends string } ? Name : never

type NamedOfKind<A extends Apis, K extends Api.Kind, Name> = [Name] extends [never]
  ? First<NonNullable<A[K]>>
  : Extract<KindApi<A, K>, { readonly name: Name }>

/**
 * One accessor per kind the provider serves, `model` for language: a model on that kind's first API unless `api` names
 * another of it. A kind `A` may leave out (as in the plain `Apis`) gets an optional accessor, so `Provider` stays a
 * supertype of every provider.
 */
export type Accessors<A extends Apis, B extends Bundle = Bundle> = {
  readonly [K in ServedKind<A> as {} extends Pick<A, K> ? never : AccessorName<K>]: KindAccessor<A, B, K>
} & {
  readonly [K in ServedKind<A> as {} extends Pick<A, K> ? AccessorName<K> : never]?: KindAccessor<A, B, K>
}

type ServedKind<A extends Apis> = {
  [K in Api.Kind]: K extends keyof A ? ([NonNullable<A[K]>] extends [never] ? never : K) : never
}[Api.Kind]

type KindAccessor<A extends Apis, B extends Bundle, K extends Api.Kind> = K extends "language"
  ? {
      /** A bundled model as models.dev defines it, on the API it recommends; any other ID on the first language API. */
      <
        const ID extends BundledID<A, B, "language"> | (string & {}),
        Options extends NativeOptions = OptionsOf<Bundled<A, B, "language", ID>>,
      >(
        modelID: ID,
      ): ModelOf<Bundled<A, B, "language", ID>, Options>
      /** A model as `definition` defines it, on its `api` or the first language API. Nothing bundled is read. */
      <
        const Name extends KindName<A, "language"> = never,
        Options extends NativeOptions = OptionsOf<NamedOfKind<A, "language", Name>>,
      >(
        modelID: string,
        definition: Definition<Name>,
      ): ModelOf<NamedOfKind<A, "language", Name>, Options>
    }
  : {
      /** A bundled model on the API its catalog recommends; any other ID on this kind's first API. */
      <const ID extends BundledID<A, B, K> | (string & {})>(modelID: ID): ModelOf<Bundled<A, B, K, ID>>
      <const Name extends KindName<A, K> = never>(
        modelID: string,
        options: { readonly api?: Name },
      ): ModelOf<NamedOfKind<A, K, Name>>
    }

/** The provider options a language API's models take. */
export type OptionsOf<T> = T extends Api.LanguageApi<string, infer Options, infer _Compact> ? Options : NativeOptions

/** The model an API builds; a language model's provider options are typed `Options`. */
export type ModelOf<T, Options extends NativeOptions = OptionsOf<T>> =
  T extends Api.LanguageApi<string, infer _Options, infer Compact>
    ? LanguageModel<Options, Compact>
    : T extends Api.MediaApi<string, infer K, infer MediaOptions>
      ? Model<K, MediaOptions>
      : T extends Api.DecisionApi<string, infer DecisionOptions>
        ? Model<"decision", DecisionOptions>
        : T extends Api.EmbeddingApi<string, infer EmbeddingOptions>
          ? Model<"embedding", EmbeddingOptions>
          : never

/** The APIs a provider shows: each one's name, kind and `with`. */
export type Shown<A extends Apis> = { readonly [K in keyof A]: ShownOf<A[K]> }

// Non-homomorphic so declaration emit expands each provider's APIs to their public views rather than keeping internal
// `Api.Http` / `Api.Media` types inside an unexpanded `Shown<...>`.
type PublicApis<A extends Apis> = { readonly [K in keyof A & Api.Kind]: ShownOf<A[K]> }

type ShownOf<T> = T extends readonly [infer Head, ...infer Tail]
  ? readonly [Api.Public<Head>, ...ShownTuple<Tail>]
  : T extends ReadonlyArray<infer E>
    ? ReadonlyArray<Api.Public<E>>
    : Api.Public<T>

type ShownTuple<T extends ReadonlyArray<unknown>> = T extends readonly [infer Head, ...infer Tail]
  ? readonly [Api.Public<Head>, ...ShownTuple<Tail>]
  : readonly []

/**
 * What any provider takes: the connection settings, plus the provider options `Options` declares, which every request
 * sends. Other provider options go in `native`. Headers and body go on every request; `baseURL` replaces
 * every API's.
 */
export type Settings<Options = {}> = Declared<Options> & {
  /** `false` sends no credential: a keyless host. */
  readonly apiKey?: ApiKeyInput | false
  readonly baseURL?: string
  readonly headers?: Readonly<Record<string, string>>
  readonly body?: Readonly<Record<string, unknown>>
  /** Sent on every request, after the provider options set by name. */
  readonly native?: NativeOptions
}

// Option types keep index signatures so a request's `native` type-checks with keys the SDK doesn't know yet (a
// language API drops the ones it doesn't declare; `http.body` sends them); settings take only the declared ones, so a
// misspelled setting is a type error rather than a provider option.
type Declared<T> = { [K in keyof T as string extends K ? never : number extends K ? never : K]: T[K] }

/** Settings for a provider whose key an `authToken` can replace: one or the other, never both. */
export type AuthTokenSettings =
  | { readonly authToken?: never }
  | { readonly apiKey?: never; readonly authToken?: ApiKeyInput }

export interface Input<A extends Apis, C extends Catalog = Catalog> {
  readonly id: string
  /** How configuration errors name the provider, such as `OpenAI-compatible`; `id` when omitted. */
  readonly name?: string
  /** Shared by every API that sets none with `with`. */
  readonly baseURL?: Api.BaseURL
  /** Every API needs the host's URL from settings: falling back to a default host would send this host's key elsewhere. */
  readonly requireBaseURL?: boolean
  /** Shared by every API that sets none with `with`. Omit for a keyless host. */
  readonly auth?: Auth.ApiKey
  /** `native` namespace, when it differs from `id`. */
  readonly metadataKey?: string
  /** A string `provider` setting replaces `id`, for a generic host that serves many providers. */
  readonly idFromSettings?: boolean
  readonly apis: A
  /** Generated from models.dev by `script/catalog.ts`. */
  readonly catalog?: C
}

/**
 * `model` (language), `image`, `video`, `embedding`, `decision`, `speech` and `transcription` exist for the kinds
 * it serves.
 */
export type Provider<A extends Apis = Apis, B extends Bundle = Bundle> = Accessors<A, B> & {
  readonly id: ProviderID
  readonly apis: Shown<A>
  /** The IDs of the models the provider bundles. */
  readonly models: ReadonlyArray<keyof B & string>
}

/**
 * What a provider function takes: its connection settings, its own settings and its default API's provider options.
 * With `Name`, the provider options of the API it names instead.
 */
export type SettingsOf<P, Name extends string = never> = P extends (settings: infer S) => {
  readonly apis: infer A extends Apis
}
  ? ApiSettings<S, A, Name>
  : never

type ApiSettings<S, A extends Apis, Name> = [Name] extends [never]
  ? Exclude<S, undefined>
  : Without<Exclude<S, undefined>, keyof Declared<OptionsOf<DefaultApi<A>>>> & Declared<OptionsOf<Named<A, Name>>>

type Without<T, K> = { [P in keyof T as P extends K ? never : P]: T[P] }

/**
 * A provider from plain data: the function from settings to the provider. Making a model reads the environment for its
 * base URL and throws on settings that name no valid host; credentials are read when a request is sent.
 */
export const make = <const A extends Apis, const C extends Catalog = {}>(declared: Input<A, C>) => {
  const seen = new Set<string>()
  for (const api of listed(declared.apis)) {
    if (seen.has(api.name))
      throw new AIError({
        reason: new AIError.ProviderConfiguration({
          provider: ProviderID.make(declared.id),
          message: `${declared.name ?? declared.id} defines duplicate API name "${api.name}"`,
        }),
      })
    seen.add(api.name)
  }
  let models: ReadonlyArray<string> | undefined
  return (options?: Settings<OptionsOf<DefaultApi<A>>>): Provider<PublicApis<A>, BundleOf<C>> => {
    const { input, settings } = identify(declared, options ?? {})
    const auth = credential(input, settings)
    const model = (kind: Api.Kind) => (modelID: string, definition?: Definition) => {
      const resolved =
        definition === undefined ? bundled(input.catalog ?? {}, list(input.apis[kind]), modelID) : definition
      const api = select(input, kind, resolved?.api)
      return bind(input, settings, kind, api, auth(api.auth ?? input.auth), modelID, resolved)
    }
    const provider: Provider = {
      ...Object.fromEntries(
        KINDS.filter((kind) => input.apis[kind] !== undefined).map((kind) => [ACCESSORS[kind], model(kind)]),
      ),
      id: ProviderID.make(input.id),
      apis: input.apis,
      get models() {
        return (models ??= [...new Set(Object.values(declared.catalog ?? {}).flatMap((group) => Object.keys(group)))])
      },
    }
    // Each accessor's types narrow `api` to its kind's names and the model to its API's; the runtime is one `bind`.
    return provider as unknown as Provider<PublicApis<A>, BundleOf<C>>
  }
}

// A string `provider` names the host only where `idFromSettings` allows it, and is never sent as a provider option.
// Any other value, such as OpenRouter's routing object, is a provider option like any other key.
const identify = <A extends Apis, C extends Catalog>(
  input: Input<A, C>,
  settings: Settings & ProviderPackage.Settings,
): { readonly input: Input<A, C>; readonly settings: Settings & ProviderPackage.Settings } => {
  const { provider, ...rest } = settings
  if (typeof provider !== "string") return { input, settings }
  return { input: input.idFromSettings ? { ...input, id: provider } : input, settings: rest }
}

/**
 * The credential each API's models get from one provider call: the `authToken` or `apiKey` setting, one value shared by
 * every model, else the API's environment variables. An API whose auth is a definition (signing, OAuth) keeps it.
 */
const credential = <A extends Apis>(input: Input<A>, settings: Settings & ProviderPackage.Settings) => {
  const token = input.auth?.authToken === true ? settings.authToken : undefined
  const bearer = isApiKeyInput(token) ? custom(Auth.bearer(token)) : undefined
  const key = keySource(settings.apiKey)
  const env = new Map<ReadonlyArray<string>, AuthSource>()
  return (auth: Auth.Authentication | undefined): AuthSource => {
    if (bearer !== undefined) return bearer
    if (auth !== undefined && !Auth.isApiKey(auth)) return sourceOf(auth)
    if (settings.apiKey === false) return NONE
    if (key !== undefined) return key
    if (auth === undefined) return NONE
    const vars = env.get(auth.env) ?? sourceOf(auth)
    env.set(auth.env, vars)
    return vars
  }
}

const NONE: AuthSource = { type: "none" }

const isApiKeyInput = (value: unknown): value is ApiKeyInput => typeof value === "string" || value instanceof Secret

// An empty key reads the environment instead, as no key does.
const keySource = (apiKey: Settings["apiKey"]): AuthSource | undefined =>
  apiKey === undefined || apiKey === false || Secret.value(apiKey) === ""
    ? undefined
    : { type: "key", key: typeof apiKey === "string" ? Secret.make(apiKey) : apiKey }

// Generated data, so it is trusted as a definition without decoding.
const bundled = (catalog: Catalog, apis: ReadonlyArray<Api.AnyApi>, modelID: string): Definition | undefined => {
  const api = apis
    .map((item) => item.name)
    .find((name) => Object.hasOwn(catalog, name) && Object.hasOwn(catalog[name], modelID))
  return api === undefined ? undefined : { ...(catalog[api][modelID] as Definition), api }
}

/**
 * The `model(modelID, settings)` a package path exports: the provider built from the settings, and the model on the
 * API it names. Its settings come from config files, so they take any key: every key the provider doesn't read is
 * sent as a provider option.
 */
export const entrypoint =
  <S, A extends Apis, B extends Bundle, const Name extends ApiName<A> = never>(
    provider: (settings: S) => Provider<A, B>,
    options?: { readonly api?: Name },
  ) =>
  <Options extends NativeOptions = OptionsOf<Named<A, Name>>>(
    modelID: string,
    ...settings: ProviderPackage.Arguments<ApiSettings<S, A, Name>>
  ): ModelOf<Named<A, Name>, Options> => {
    // Optional exactly when the provider's settings are.
    const built = provider(settings[0] as S)
    const apis = listed(built.apis)
    const api =
      options?.api === undefined
        ? (apis.find((item) => item.kind === "language") ?? apis[0])
        : apis.find((item) => item.name === options.api)
    // A name outside the provider's APIs is a type error; only untyped callers reach this.
    if (api === undefined) throw unsupported(built.id, "model", `${built.id} serves no API named ${options?.api}`)
    const accessors = built as Record<string, (modelID: string, definition: Definition) => unknown>
    // Hosts that load package paths bring their own catalog, so the definition is always explicit and the bundled one
    // is never read.
    return accessors[ACCESSORS[api.kind]](modelID, { api: api.name }) as ModelOf<Named<A, Name>, Options>
  }

const listed = (apis: Apis): ReadonlyArray<Api.AnyApi> => Object.values(apis).flatMap(list)

const list = <T>(value: T | ReadonlyArray<T> | undefined): ReadonlyArray<T> => Array<T>().concat(value ?? [])

// Every accessor picks from its own kind's APIs only, so a model is never built on an API of another kind.
const select = <K extends Api.Kind>(input: Input<Apis>, kind: K, name: string | undefined): Api.KindMap[K]["api"] => {
  const apis = list(input.apis[kind])
  const selected = name === undefined ? apis[0] : apis.find((api) => api.name === name)
  // A name outside the kind's APIs is a type error; only untyped callers reach this.
  if (selected === undefined)
    throw unsupported(
      input.id,
      kind,
      `${input.name ?? input.id} serves no ${kind} API${name === undefined ? "" : ` named ${name}`}`,
    )
  return internal<K>(selected)
}

const unsupported = (provider: string, operation: string, message: string) =>
  new AIError({
    reason: new AIError.Unsupported({ message, operation, provider: ProviderID.make(provider) }),
  })

// Package paths pass provider options flat, so every key that isn't a connection setting is one.
const bind = <A extends Apis, K extends Api.Kind>(
  input: Input<A>,
  settings: Settings & ProviderPackage.Settings,
  kind: K,
  api: Api.KindMap[K]["api"],
  auth: AuthSource,
  modelID: string,
  definition: Definition | undefined,
): Model<K> => {
  // `providerOptions` is the earlier name for `native`; config files may still set it, so it spreads the same way.
  const { apiKey, baseURL, headers, body, native: named, providerOptions: earlier, ...flat } = settings
  // Credentials are never provider options: `authToken` is read below when the provider accepts one, and
  // `accessToken` / `gatewayApiKey` are consumed by their own providers before calling `Provider.make`.
  const { authToken, accessToken: _accessToken, gatewayApiKey: _gatewayApiKey, ...rest } = flat
  const token = input.auth?.authToken === true ? authToken : undefined
  const native = { ...rest, ...(isRecord(earlier) ? earlier : undefined), ...named }
  const connection = {
    baseURL:
      token !== undefined && !isApiKeyInput(token)
        ? invalid(input, "authToken must be a string")
        : apiKey !== undefined && token !== undefined
          ? invalid(input, "apiKey cannot be combined with authToken")
          : input.requireBaseURL
            ? baseURL || invalid(input, "providers require a baseURL")
            : (baseURL ?? Api.baseURL(api.baseURL, modelID) ?? input.baseURL),
    // How the API sends a key; the key itself is the model's `auth`.
    auth: api.auth ?? input.auth,
    metadataKey: api.metadataKey ?? input.metadataKey ?? input.id,
  }
  // Empty overlays send nothing, so they are left off the model like absent ones.
  const http = isEmpty(headers) && isEmpty(body) ? undefined : { headers: nonEmpty(headers), body: nonEmpty(body) }
  const options = mergeRequestOptions({ http, native: Object.keys(native).length === 0 ? undefined : native })
  const deployment = { id: ModelID.make(modelID), provider: ProviderID.make(input.id), auth, options }
  return Api.matchKind<K, { readonly [P in Api.Kind]: Model<P> }>(kind, api, {
    language: (api) => {
      const bound = api.with(connection)
      const compatibility = byModel(bound.compatibility, modelID)
      // The API's options, capabilities and compatibility are presets; the settings' options and a definition's facts
      // go over them.
      return {
        kind: "language",
        id: deployment.id,
        provider: deployment.provider,
        api: view(bound, modelID),
        auth,
        options: mergeRequestOptions(byModel(bound.options, modelID), options),
        capabilities: mergeCapabilities(byModel(bound.capabilities, modelID), definition?.capabilities),
        compatibility:
          compatibility || definition?.compatibility ? { ...compatibility, ...definition?.compatibility } : undefined,
        limits: definition?.limits,
        cost: definition?.cost,
        modalities: definition?.modalities,
      }
    },
    image: (api) => ({ ...deployment, kind: "image", api: view(api.with(connection), modelID) }),
    speech: (api) => ({ ...deployment, kind: "speech", api: view(api.with(connection), modelID) }),
    transcription: (api) => ({ ...deployment, kind: "transcription", api: view(api.with(connection), modelID) }),
    video: (api) => ({ ...deployment, kind: "video", api: view(api.with(connection), modelID) }),
    decision: (api) => ({
      ...deployment,
      kind: "decision",
      api: view(api.with(connection), modelID),
      compatibility: api.compatibility,
    }),
    embedding: (api) => ({ ...deployment, kind: "embedding", api: view(api.with(connection), modelID) }),
  })
}

// Fails when the model is made, like every other check of a provider's settings.
const invalid = <A extends Apis>(input: Input<A>, message: string) =>
  Effect.fail(configurationError(input.id, `${input.name ?? input.id} ${message}`))

const isEmpty = (record: object | null | undefined) =>
  record === undefined || record === null || Object.keys(record).length === 0

const nonEmpty = <A extends object>(record: A | null | undefined) =>
  isEmpty(record) ? undefined : (record ?? undefined)

export * as Provider from "./provider.js"

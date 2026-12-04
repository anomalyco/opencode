import { Effect, Schema, Stream } from "effect"
import { Headers, HttpClientRequest, HttpMethod, type HttpClientResponse } from "effect/http"
import type { DecisionModel, DecisionModelCompatibility, DecisionOptions, DecisionRequest } from "./decision.js"
import type { EmbeddingModel, EmbeddingOptions, EmbeddingRequest } from "./embedding.js"
import { ImageModel } from "./image.js"
import type { MediaModel } from "./media-model.js"
import { Auth } from "./route/auth.js"
import type { CompactionOperations } from "./route/client.js"
import { DecisionRoute } from "./route/decision.js"
import { EmbeddingRoute } from "./route/embedding.js"
import { Endpoint, type BaseURL, type EndpointPart } from "./route/endpoint.js"
import { RequestExecutor } from "./route/executor.js"
import type { Framing } from "./route/framing.js"
import type { MediaProtocol } from "./route/media-protocol.js"
import type { MediaRoute } from "./route/media.js"
import { Protocol } from "./route/protocol.js"
import { HttpTransport } from "./route/transport/http.js"
import type { HttpMiddleware, Transport } from "./route/transport/index.js"
import {
  mergeCapabilities,
  mergeRequestOptions,
  mergeTransport,
  ProviderConfigurationError,
  ProviderID,
  type AIError,
  type Capabilities,
  type LanguageModel,
  type LanguageModelCompatibility,
  type LLMRequest,
  type ProviderOptions,
  type RequestOptions,
  type StreamEvent,
  type TransportOptions,
} from "./schema/index.js"
import { SpeechModel } from "./speech.js"
import { TranscriptionModel } from "./transcription.js"
import { VideoModel } from "./video.js"

export type { BaseURL } from "./route/endpoint.js"

/** What a model does with an API. Each verb binds a model to an API of its kind. */
export type Kind = "language" | "image" | "speech" | "transcription" | "video" | "embedding" | "decision"

/**
 * Where one host serves an API and how it authenticates: what `with` sets on any API. `baseURL` is a string, or an
 * effect that reads the environment when a request is sent and fails on bad settings.
 */
export interface HostSettings {
  readonly baseURL?: BaseURL
  readonly query?: Readonly<Record<string, string>>
  readonly auth?: Auth.ApiKey
  /** `providerMetadata` namespace this API's models emit and read. */
  readonly metadataKey?: string
}

/** What `with` sets on a language API. Options, capabilities and compatibility merge over the API's. */
export interface LanguageSettings extends HostSettings {
  readonly options?: RequestOptions
  readonly capabilities?: Capabilities
  readonly compatibility?: LanguageModelCompatibility.Input
}

/** What `with` sets on a media, decision or embedding API. Headers merge over the API's. */
export interface MediaSettings extends HostSettings {
  readonly headers?: Record<string, string>
}

/**
 * An API as models and providers show it: its name and kind, and `with` for what one host changes. How it encodes
 * requests and reaches its host stays internal.
 */
export interface Ref<Name extends string = string, K extends Kind = Kind> {
  readonly name: Name
  readonly kind: K
}

export interface LanguageApi<
  Name extends string = string,
  Options extends ProviderOptions = ProviderOptions,
  Compact extends CompactionOperations | undefined = CompactionOperations | undefined,
> extends Ref<Name, "language"> {
  /** A copy with `settings` applied; the type argument names the provider options its models take. */
  readonly with: <Next extends ProviderOptions = Options>(
    settings: LanguageSettings,
  ) => LanguageApi<Name, Next, Compact>
  /** Type only: the provider options this API's models take. */
  readonly "~options"?: Options
  /** Type only: the compaction this API's models support. */
  readonly "~compact"?: Compact
}

export interface MediaApi<
  Name extends string = string,
  K extends MediaKind = MediaKind,
  Request extends MediaRoute.MediaRequest = MediaRoute.MediaRequest,
> extends Ref<Name, K> {
  readonly with: (settings: MediaSettings) => MediaApi<Name, K, Request>
  /** Type only: the requests this API's models take. */
  readonly "~request"?: Request
}

export interface DecisionApi<Name extends string = string, Options extends DecisionOptions = DecisionOptions>
  extends Ref<Name, "decision"> {
  /** `compatibility`: how the host takes media, for every model on this API. */
  readonly with: <Next extends DecisionOptions = Options>(
    settings: MediaSettings & { readonly compatibility?: DecisionModelCompatibility.Input },
  ) => DecisionApi<Name, Next>
  /** Type only: the provider options this API's models take. */
  readonly "~options"?: Options
}

export interface EmbeddingApi<Name extends string = string, Options extends EmbeddingOptions = EmbeddingOptions>
  extends Ref<Name, "embedding"> {
  /** `maxValues`: the most values one request may carry. */
  readonly with: <Next extends EmbeddingOptions = Options>(
    settings: MediaSettings & { readonly maxValues?: number },
  ) => EmbeddingApi<Name, Next>
  /** Type only: the provider options this API's models take. */
  readonly "~options"?: Options
}

/** Any API, as models and providers show it. */
export type AnyApi =
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | LanguageApi<string, any, any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | MediaApi<string, MediaKind, any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | DecisionApi<string, any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | EmbeddingApi<string, any>

/** What public types show of an API. */
export type Public<A> =
  A extends LanguageApi<infer Name, infer Options, infer Compact>
    ? LanguageApi<Name, Options, Compact>
    : A extends MediaApi<infer Name, infer K, infer Request>
      ? MediaApi<Name, K, Request>
      : A extends DecisionApi<infer Name, infer Options>
        ? DecisionApi<Name, Options>
        : A extends EmbeddingApi<infer Name, infer Options>
          ? EmbeddingApi<Name, Options>
          : never

/**
 * Where and how one host serves an API. An API from a protocol module sets none of these; a provider sets them with
 * `with` when its APIs differ, and fills the rest from its own settings when it builds a model. Internally the base
 * URL may depend on the model ID and auth may be any definition (signing, OAuth, ...).
 */
export interface Connection extends Omit<HostSettings, "baseURL" | "auth"> {
  readonly baseURL?: BaseURL | ((modelID: string) => BaseURL)
  readonly auth?: Auth.Authentication
}

/**
 * How the host places automatic prompt-cache markers. `auto`: tools, system and conversation tail. `gateway`: by
 * the upstream the model ID names. `qwen`: system and tail for Qwen models, none otherwise. `none` or unset: the
 * host ignores inline markers, so none are placed unless the model's compatibility names a cache format.
 */
export type CachePolicy = "auto" | "gateway" | "qwen" | "none"

/** Request options a language API starts every model from, fixed or by model ID. */
export type Options = RequestOptions | ((modelID: string) => RequestOptions | undefined)

/** Compatibility every model on a language API starts from, fixed or by model ID. */
export type Compatibility =
  | LanguageModelCompatibility.Input
  | ((modelID: string) => LanguageModelCompatibility.Input | undefined)

/** What `with` sets on a language API. Options, capabilities and compatibility merge over the API's. */
export interface LanguagePatch extends Connection {
  readonly options?: Options
  readonly capabilities?: Capabilities
  readonly compatibility?: Compatibility
  readonly cachePolicy?: CachePolicy
}

/**
 * A built-in HTTP request format: how a request becomes a body and how the response stream decodes, plus the wire
 * rules every host of the format shares. A variant is a spread with the fields it changes,
 * `{ ...ChatCompletions, path: "/v2/chat" }`, and keeps the parent's codec; `with` sets what one host changes.
 */
export interface Http<
  Name extends string = string,
  Compact extends CompactionOperations | undefined = CompactionOperations | undefined,
  Body = unknown,
  Options extends ProviderOptions = ProviderOptions,
> extends LanguagePatch,
    LanguageApi<Name, Options, Compact> {
  readonly name: Name
  readonly kind: "language"
  /** Body encoding (`protocol.body`) and stream decoding (`protocol.stream`). */
  // Frames, events and parser state are internal to the codec and erased once the API is built.
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly protocol: Protocol<Body, any, any, any>
  readonly path: EndpointPart<Body>
  /** Wire headers every request on this API sends, such as a version pin. */
  readonly headers?: (input: { readonly request: LLMRequest }) => Record<string, string>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly transport: Transport<Body, any, any>
  readonly compact: Compact
  /** A copy with `patch` applied; the type argument names the provider options its models take. */
  readonly with: <Next extends ProviderOptions = Options>(patch: LanguagePatch) => Http<Name, Compact, Body, Next>
}

/** The model each media kind binds to; a media API's requests carry one. */
export interface MediaModels {
  // Options are erased here; `bind` returns the model type the API's protocol names.
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly image: ImageModel<any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly speech: SpeechModel<any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly transcription: TranscriptionModel<any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly video: VideoModel<any>
}

export type MediaKind = keyof MediaModels

/** What `with` sets on a media, decision or embedding API. Headers merge over the API's. */
export interface MediaPatch extends Connection {
  readonly headers?: Record<string, string>
}

/**
 * A built-in media API: one inline, streamed or queued media protocol and the path it starts at. `bind` composes it
 * with its connection into a media model, so the media clients run unchanged.
 */
export interface Media<
  Name extends string = string,
  K extends MediaKind = MediaKind,
  Request extends MediaRoute.MediaRequest = MediaRoute.MediaRequest,
> extends MediaPatch,
    MediaApi<Name, K, Request> {
  readonly name: Name
  readonly kind: K
  readonly protocol: MediaProtocolOf<Request>
  // The path's request type follows the protocol kind (streamed paths also see `mode`); it is checked by `http`.
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly path: EndpointPart<MediaProtocol.Body, any>
  readonly with: (patch: MediaPatch) => Media<Name, K, Request>
}

// Responses, events, frames, parser state and tokens are internal to the protocol and erased once the API is built.
type MediaProtocolOf<Request> =
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | MediaProtocol.Inline<Request, any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | MediaProtocol.Streamed<Request, any, any, any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | MediaProtocol.Queued<Request, any, any>

/** What `with` sets on a decision API. */
export interface DecisionPatch extends MediaPatch {
  /** How the host takes media, for every model on this API. */
  readonly compatibility?: DecisionModelCompatibility.Input
}

/** A built-in decision API: a JSON request and response on one path. */
export interface Decision<Name extends string = string, Options extends DecisionOptions = DecisionOptions>
  extends DecisionPatch,
    DecisionApi<Name, Options> {
  readonly name: Name
  readonly kind: "decision"
  readonly protocol: DecisionRoute.Protocol
  readonly path: EndpointPart<MediaProtocol.Body, DecisionRequest>
  /** A copy with `patch` applied; the type argument names the provider options its models take. */
  readonly with: <Next extends DecisionOptions = Options>(patch: DecisionPatch) => Decision<Name, Next>
}

/** What `with` sets on an embedding API. */
export interface EmbeddingPatch extends MediaPatch {
  readonly maxValues?: MaxValues
}

/** Most values one request may carry, fixed or by model ID. */
export type MaxValues = number | ((modelID: string) => number | undefined)

/** A built-in embedding API: a JSON request and response on one path. */
export interface Embedding<Name extends string = string, Options extends EmbeddingOptions = EmbeddingOptions>
  extends EmbeddingPatch,
    EmbeddingApi<Name, Options> {
  readonly name: Name
  readonly kind: "embedding"
  readonly protocol: EmbeddingRoute.Protocol
  readonly path: EndpointPart<MediaProtocol.Body, EmbeddingRequest>
  /** A copy with `patch` applied; the type argument names the provider options its models take. */
  readonly with: <Next extends EmbeddingOptions = Options>(patch: EmbeddingPatch) => Embedding<Name, Next>
}

export type StreamFunction = (
  request: LLMRequest,
  model: LanguageModel,
  options: CustomStreamOptions,
) => Stream.Stream<StreamEvent, AIError>

export interface CustomStreamOptions {
  /**
   * Sends one request through the request executor with the request's TLS, timeout and `fetch`, the caller's scoped
   * middleware and executor-wide middleware applied. Every HTTP request the API makes goes through it. A request to
   * `baseURL`'s origin also gets the request's `http.headers` (the provider's `headers` among them) under its own, and
   * the provider's auth over both; with no `baseURL`, no request gets them.
   */
  readonly execute: (
    request: HttpClientRequest.HttpClientRequest,
  ) => Effect.Effect<HttpClientResponse.HttpClientResponse, AIError>
  /** The caller's middleware composed with the request's `fetch`, which `execute` already applies. */
  readonly http?: HttpMiddleware
  /** The base URL the provider's settings or `with` set, read when the request is sent. */
  readonly baseURL?: string
}

// Lists of APIs erase the body type once an API is built.
// oxlint-disable-next-line typescript-eslint/no-explicit-any
export type Language = Http<string, any, any, any>

// oxlint-disable-next-line typescript-eslint/no-explicit-any
export type Any = Http<string, any, any, any> | Media | Decision<string, any> | Embedding<string, any>

/** The full record behind an API a model or provider shows, for internal callers that read its codec and host. */
export function record<
  Name extends string,
  Options extends ProviderOptions,
  Compact extends CompactionOperations | undefined,
>(
  api: LanguageApi<Name, Options, Compact>,
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
): Http<Name, Compact, any, Options>
export function record(api: AnyApi): Any
export function record(api: AnyApi): Any {
  // Every API is built by `http` or `make`, so the view is the record itself.
  return api as Any
}

/** A media API's models: the provider they report and the models it builds. */
export interface MediaBinding<Model> {
  readonly provider: ProviderID
  readonly model: (input: {
    readonly id: string
    /** Deployment `http` settings, below each request's own. */
    readonly transport?: TransportOptions
    /** Defaults under each request's `providerOptions`. */
    readonly providerOptions?: ProviderOptions
  }) => Model
}

/** A JSON API's models: the provider they report and the models it builds. */
export interface JsonBinding<Model> {
  readonly provider: ProviderID
  readonly model: (input: {
    readonly id: string
    readonly transport?: TransportOptions
    readonly providerOptions?: ProviderOptions
  }) => Model
}

export type HttpInput<Name extends string, Compact, Body, Frame, Event, State> = {
  readonly name: Name
  readonly kind: "language"
  readonly protocol: Protocol<Body, Frame, Event, State>
  readonly path: EndpointPart<Body>
  readonly headers?: (input: { readonly request: LLMRequest }) => Record<string, string>
  readonly capabilities?: Capabilities
  readonly cachePolicy?: CachePolicy
  readonly compact?: Compact
} & ( // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | { readonly transport: Transport<Body, any, Frame>; readonly framing?: never }
  | { readonly framing: Framing.Definition<Frame>; readonly transport?: never }
)

type MediaInput<Name, K extends MediaKind, Protocol, PathRequest> = {
  readonly name: Name
  readonly kind: K
  readonly protocol: Protocol
  readonly path: EndpointPart<MediaProtocol.Body, PathRequest>
  readonly headers?: Record<string, string>
}

type DecisionInput<Name> = Omit<Decision<Name & string>, "with" | "~options">
type EmbeddingInput<Name> = Omit<Embedding<Name & string>, "with" | "~options">

/** The request a media API of this kind must accept: one whose model is the kind's model. */
type MediaRequestOf<K extends MediaKind> = MediaRoute.MediaRequest & { readonly model: MediaModels[K] }

/** A built-in HTTP API. */
export function http<
  const Name extends string,
  Compact extends CompactionOperations | undefined = undefined,
  Body = unknown,
  Frame = unknown,
  Event = unknown,
  State = unknown,
>(input: HttpInput<Name, Compact, Body, Frame, Event, State>): Http<Name, Compact, Body>
export function http<const Name extends string, K extends MediaKind, Request extends MediaRequestOf<K>, Response>(
  input: MediaInput<Name, K, MediaProtocol.Inline<Request, Response>, Request>,
): Media<Name, K, Request>
export function http<
  const Name extends string,
  K extends MediaKind,
  Request extends MediaRequestOf<K>,
  Event,
  Frame,
  State,
>(
  input: MediaInput<Name, K, MediaProtocol.Streamed<Request, Event, Frame, State>, MediaProtocol.Addressed<Request>>,
): Media<Name, K, Request>
export function http<
  const Name extends string,
  K extends MediaKind,
  Request extends MediaRequestOf<K>,
  Response,
  Token,
>(input: MediaInput<Name, K, MediaProtocol.Queued<Request, Response, Token>, Request>): Media<Name, K, Request>
export function http<const Name extends string>(input: DecisionInput<Name>): Decision<Name>
export function http<const Name extends string>(input: EmbeddingInput<Name>): Embedding<Name>
export function http(
  input:
    | HttpInput<string, CompactionOperations | undefined, unknown, unknown, unknown, unknown>
    | MediaInput<string, MediaKind, unknown, unknown>
    | DecisionInput<string>
    | EmbeddingInput<string>,
): Any {
  if (input.kind !== "language") return { ...input, with: withMedia } as Media | Decision | Embedding
  return {
    name: input.name,
    kind: input.kind,
    protocol: input.protocol,
    path: input.path,
    headers: input.headers,
    transport: input.transport ?? HttpTransport.httpJson({ framing: input.framing }),
    capabilities: input.capabilities,
    cachePolicy: input.cachePolicy,
    compact: input.compact,
    with: withLanguage as Language["with"],
  }
}

// `with` copies `this`, so a spread variant keeps its own fields; each API's `with` is typed by its record.
function withLanguage(this: Language, patch: LanguagePatch): Language {
  return {
    ...this,
    ...patch,
    options: mergeOptions(this.options, patch.options),
    capabilities: mergeCapabilities(this.capabilities, patch.capabilities),
    compatibility: mergeCompatibility(this.compatibility, patch.compatibility),
  }
}

const mergeCompatibility = (
  base: Compatibility | undefined,
  next: Compatibility | undefined,
): Compatibility | undefined => {
  if (base === undefined) return next
  if (next === undefined) return base
  if (typeof base !== "function" && typeof next !== "function") return { ...base, ...next }
  return (modelID) => ({ ...byModel(base, modelID), ...byModel(next, modelID) })
}

function withMedia<A extends Media | Decision | Embedding>(this: A, patch: MediaPatch): A {
  return {
    ...this,
    ...patch,
    headers:
      this.headers === undefined || patch.headers === undefined
        ? (patch.headers ?? this.headers)
        : { ...this.headers, ...patch.headers },
  }
}

const mergeOptions = (base: Options | undefined, next: Options | undefined): Options | undefined => {
  if (base === undefined) return next
  if (next === undefined) return base
  if (typeof base !== "function" && typeof next !== "function") return mergeRequestOptions(base, next)
  return (modelID) => mergeRequestOptions(byModel(base, modelID), byModel(next, modelID))
}

/** A per-API default for a model with this ID. */
export const byModel = <A extends object>(
  value: A | ((modelID: string) => A | undefined) | undefined,
  modelID: string,
) => (typeof value === "function" ? value(modelID) : value)

/** The base URL a model with this ID is served at. */
export const baseURL = (value: Connection["baseURL"], modelID: string): BaseURL | undefined =>
  value === undefined || typeof value === "string" || Effect.isEffect(value) ? value : value(modelID)

/** Most values one request may carry for a model. */
export const maxValues = (value: MaxValues | undefined, modelID: string) =>
  typeof value === "function" ? value(modelID) : value

/** An API from one function that turns a request into events. */
export const make = <const Name extends string>(input: {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
}): Http<Name, undefined, unknown> => ({
  name: input.name,
  kind: input.kind,
  protocol: customProtocol(input.name),
  // The custom transport never sends to it; requests only need one set.
  path: "/",
  transport: customTransport(input.name, input.stream),
  compact: undefined,
  with: withLanguage as Http<Name, undefined, unknown>["with"],
})

// Wraps each event in a class instance so the text runtime decodes it as itself and never echoes it as a raw
// provider frame; a custom API that wants raw events emits them.
class Emitted {
  constructor(readonly event: StreamEvent) {}
}

const EmittedEvent = Schema.declare((input: unknown): input is Emitted => input instanceof Emitted)

const customProtocol = (name: string) =>
  Protocol.make({
    id: name,
    // The request passes through whole: custom APIs read tool namespaces themselves and convert their own schemas.
    namespaces: true,
    sanitizer: "none",
    body: {
      schema: Schema.Unknown,
      from: (request: LLMRequest) => Effect.succeed<unknown>(request),
    },
    stream: {
      event: EmittedEvent,
      initial: () => undefined,
      step: (state: undefined, frame: Emitted) => Effect.succeed([state, [frame.event]] as const),
    },
  })

interface CustomPrepared {
  readonly middleware?: HttpMiddleware
  readonly auth: Auth.Definition
  readonly baseURL?: string
}

const customTransport = (name: string, stream: StreamFunction): Transport<unknown, CustomPrepared, Emitted> => ({
  id: name,
  needsBaseURL: false,
  prepare: (input) =>
    Effect.succeed({ middleware: input.middleware, auth: input.auth, baseURL: input.endpoint.baseURL }),
  execute: (prepared, request, runtime) =>
    Effect.succeed({
      frames: stream(request, request.model, {
        execute: (http) =>
          authorize(prepared, request, http).pipe(
            Effect.flatMap((authorized) =>
              RequestExecutor.withTimeout(
                RequestExecutor.withTls(runtime.http.execute, request.http?.tls),
                request.http?.timeout,
              )(authorized, prepared.middleware),
            ),
          ),
        http: prepared.middleware,
        baseURL: prepared.baseURL,
      }).pipe(Stream.map((event) => new Emitted(event))),
    }),
})

// Only the provider's own host gets its headers and credential, so a custom API that also fetches other URLs, such as
// a media download, never sends them the key. Without a base URL there is no host to scope them to, so none is sent.
const authorize = (prepared: CustomPrepared, request: LLMRequest, http: HttpClientRequest.HttpClientRequest) => {
  // `HttpClientRequest` types its method as `string`; every request it builds has a known one.
  if (
    !HttpMethod.isHttpMethod(http.method) ||
    prepared.baseURL === undefined ||
    URL.parse(http.url)?.origin !== URL.parse(prepared.baseURL)?.origin
  )
    return Effect.succeed(http)
  return Auth.toEffect(prepared.auth)({
    request,
    method: http.method,
    url: http.url,
    body: http.body._tag === "Uint8Array" ? new TextDecoder().decode(http.body.body) : "",
    headers: Headers.merge(Headers.fromInput(request.http?.headers), http.headers),
  }).pipe(Effect.map((headers) => HttpClientRequest.setHeaders(http, headers)))
}

/** The model a media, decision or embedding API builds for `provider` over its connection. */
export function bind<Request extends MediaRoute.MediaRequest>(
  api: Media<string, MediaKind, Request>,
  provider: string,
): MediaBinding<Request["model"]>
export function bind(api: Decision, provider: string): JsonBinding<DecisionModel>
export function bind(api: Embedding, provider: string): JsonBinding<EmbeddingModel>
export function bind(
  api: Media | Decision | Embedding,
  provider: string,
): MediaBinding<MediaModels[MediaKind]> | JsonBinding<DecisionModel> | JsonBinding<EmbeddingModel> {
  if (api.kind === "decision") return decision(api, provider)
  if (api.kind === "embedding") return embedding(api, provider)
  return media(api, provider)
}

// Each model's `fromRoute` composes by the protocol's kind at runtime, so the protocol is erased here.
// oxlint-disable-next-line typescript-eslint/no-explicit-any
type ErasedRoute = MediaModel.RouteInput<any, any>

const MODELS: {
  readonly [K in MediaKind]: (route: ErasedRoute, input: MediaRoute.ModelInput) => MediaModels[K]
} = {
  image: (route, input) => ImageModel.fromRoute(route, input),
  speech: (route, input) => SpeechModel.fromRoute(route, input),
  transcription: (route, input) => TranscriptionModel.fromRoute(route, input),
  video: (route, input) => VideoModel.fromRoute(route, input),
}

// The API's name and the provider replace the protocol's, so errors and models name this host.
const media = (api: Media, provider: string): MediaBinding<MediaModels[MediaKind]> => {
  const id = ProviderID.make(provider)
  const route = { protocol: { ...api.protocol, id: api.name, provider: id }, path: api.path, headers: api.headers }
  return {
    provider: id,
    model: (input) =>
      MODELS[api.kind](route, {
        id: input.id,
        auth: Auth.fromAuthentication(api.auth),
        baseURL: baseURL(api.baseURL, input.id),
        // Media endpoints take no query of their own; the API's goes under every request's `http.query`.
        transport:
          api.query === undefined ? input.transport : mergeTransport({ http: { query: api.query } }, input.transport),
        providerOptions: input.providerOptions,
      }),
  }
}

const json = <Request>(
  api: Connection & { readonly name: string; readonly path: EndpointPart<MediaProtocol.Body, Request> },
  provider: string,
  modelID: string,
) => ({
  id: api.name,
  provider,
  providerMetadataKey: api.metadataKey,
  auth: Auth.fromAuthentication(api.auth),
  endpoint: Endpoint.path(api.path, { baseURL: baseURL(api.baseURL, modelID), query: api.query }),
})

const decision = (api: Decision, provider: string): JsonBinding<DecisionModel> => ({
  provider: ProviderID.make(provider),
  model: (input) =>
    DecisionRoute.make({
      ...json(api, provider, input.id),
      protocol: api.protocol,
      ...mergeTransport({ http: { headers: api.headers } }, input.transport),
    }).model({ id: input.id, compatibility: api.compatibility, providerOptions: input.providerOptions }),
})

const embedding = (api: Embedding, provider: string): JsonBinding<EmbeddingModel> => ({
  provider: ProviderID.make(provider),
  model: (input) =>
    EmbeddingRoute.make({
      ...json(api, provider, input.id),
      protocol: api.protocol,
      maxValues: maxValues(api.maxValues, input.id),
      ...mergeTransport({ http: { headers: api.headers } }, input.transport),
    }).model({ id: input.id, providerOptions: input.providerOptions }),
})

/**
 * The model's API with its base URL read: settings are checked and the environment read now, so a caller that builds a
 * model ahead of its requests can fail a misconfigured one before any request.
 */
export const resolveBaseURL = (model: LanguageModel) => {
  const api = record(model.api)
  return Endpoint.baseURL(baseURL(api.baseURL, model.id)).pipe(
    Effect.flatMap((url) =>
      url === undefined && api.transport.needsBaseURL !== false
        ? Effect.fail(
            new ProviderConfigurationError({
              provider: model.provider,
              message: `${model.provider}/${api.name} needs a baseURL`,
            }),
          )
        : Effect.succeed(url === api.baseURL ? api : api.with({ baseURL: url })),
    ),
  )
}

export * as Api from "./api.js"

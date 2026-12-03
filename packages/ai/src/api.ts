import { Effect, Schema, Stream } from "effect"
import type { HttpClientRequest, HttpClientResponse } from "effect/http"
import type { DecisionRequest } from "./decision.js"
import type { EmbeddingRequest } from "./embedding.js"
import { ImageModel } from "./image.js"
import type { MediaModel } from "./media-model.js"
import { Auth } from "./route/auth.js"
import { Route, type AnyRoute, type CompactionOperations } from "./route/client.js"
import { DecisionRoute } from "./route/decision.js"
import { EmbeddingRoute } from "./route/embedding.js"
import { Endpoint, type EndpointPart } from "./route/endpoint.js"
import { RequestExecutor } from "./route/executor.js"
import type { Framing } from "./route/framing.js"
import type { MediaProtocol } from "./route/media-protocol.js"
import type { MediaRoute } from "./route/media.js"
import { Protocol } from "./route/protocol.js"
import { HttpTransport, type HttpMiddleware, type Transport } from "./route/transport/index.js"
import {
  mergeCapabilities,
  mergeTransport,
  ProviderID,
  type AIError,
  type Capabilities,
  type LanguageModel,
  type LLMRequest,
  type ProviderOptions,
  type RequestOptions,
  type StreamEvent,
  type TransportOptions,
} from "./schema/index.js"
import { SpeechModel } from "./speech.js"
import { TranscriptionModel } from "./transcription.js"
import { VideoModel } from "./video.js"

/** What a model does with an API. Each verb binds a model to an API of its kind. */
export type Kind = "language" | "image" | "speech" | "transcription" | "video" | "embedding" | "decision"

/**
 * A built-in HTTP request format: how a request becomes a body and how the response stream decodes, plus the wire
 * rules every host of the format shares. It never sees credentials or a base URL; `bind` adds a host's. A variant is
 * a spread with the fields it changes, `{ ...ChatCompletions, path: "/v2/chat" }`, and keeps the parent's codec.
 */
export interface Http<
  Name extends string = string,
  Compact extends CompactionOperations | undefined = CompactionOperations | undefined,
  Body = unknown,
> {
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
  /** What every model on this API supports unless the host or caller says otherwise. */
  readonly capabilities?: Capabilities
  readonly compact: Compact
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

/**
 * A built-in media API: one inline, streamed or queued media protocol and the path it starts at. `bind` composes it
 * with a host into today's media model, so the media clients run unchanged.
 */
export interface Media<
  Name extends string = string,
  K extends MediaKind = MediaKind,
  Request extends MediaRoute.MediaRequest = MediaRoute.MediaRequest,
> {
  readonly name: Name
  readonly kind: K
  readonly protocol: MediaProtocolOf<Request>
  // The path's request type follows the protocol kind (streamed paths also see `mode`); it is checked by `http`.
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  readonly path: EndpointPart<MediaProtocol.Body, any>
  /** Headers every request on this API sends, such as a version pin; the host's and the model's win. */
  readonly headers?: Record<string, string>
}

// Responses, events, frames, parser state and tokens are internal to the protocol and erased once the API is built.
type MediaProtocolOf<Request> =
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | MediaProtocol.Inline<Request, any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | MediaProtocol.Streamed<Request, any, any, any>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  | MediaProtocol.Queued<Request, any, any>

/** A built-in decision API: a JSON request and response on one path. */
export interface Decision<Name extends string = string> {
  readonly name: Name
  readonly kind: "decision"
  readonly protocol: DecisionRoute.Protocol
  readonly path: EndpointPart<MediaProtocol.Body, DecisionRequest>
  readonly headers?: Record<string, string>
}

/** A built-in embedding API: a JSON request and response on one path. */
export interface Embedding<Name extends string = string> {
  readonly name: Name
  readonly kind: "embedding"
  readonly protocol: EmbeddingRoute.Protocol
  readonly path: EndpointPart<MediaProtocol.Body, EmbeddingRequest>
  readonly headers?: Record<string, string>
  /** Most values one request may carry; longer requests are split and joined in order. */
  readonly maxValues?: number
}

/** An API defined by one function from a request to events, for models that do their own I/O. */
export interface Custom<Name extends string = string> {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
}

export type StreamFunction = (
  request: LLMRequest,
  model: LanguageModel,
  options: CustomStreamOptions,
) => Stream.Stream<StreamEvent, AIError>

export interface CustomStreamOptions {
  /**
   * Sends one request through the request executor with the request's TLS, timeout and `fetch`, the caller's scoped
   * middleware and executor-wide middleware applied. Every HTTP request the API makes goes through it.
   */
  readonly execute: (
    request: HttpClientRequest.HttpClientRequest,
  ) => Effect.Effect<HttpClientResponse.HttpClientResponse, AIError>
  /** The caller's middleware composed with the request's `fetch`, which `execute` already applies. */
  readonly http?: HttpMiddleware
}

// Lists of APIs erase the body type once an API is built.
// oxlint-disable-next-line typescript-eslint/no-explicit-any
export type Any = Http<string, any, any> | Custom | Media | Decision | Embedding

/** What one provider's host adds to an API: identity, location, credentials and defaults. */
export interface Host {
  readonly provider: string | ProviderID
  /** Route id in diagnostics, errors and cache policy, such as `deepseek-chat`. */
  readonly diagnosticID: string
  /** `providerMetadata` namespace. Defaults to the provider. */
  readonly metadataKey?: string
  readonly baseURL?: string
  readonly query?: Record<string, string>
  readonly auth?: Auth.Definition
  /** Wire headers every request on this host sends, over the API's. */
  readonly headers?: Record<string, string>
  /** Request options every model on this host starts from. */
  readonly options?: RequestOptions
  /** What every model on this host supports, over the API's defaults. */
  readonly capabilities?: Capabilities
}

/**
 * What a host adds to a non-language API. Request `options` and `capabilities` are language-only, and only decision
 * and embedding responses read `metadataKey`.
 */
export type MediaHost = Omit<Host, "options" | "capabilities">

/** A media API bound to a host: the route id and provider its models report, and the models it builds. */
export interface MediaBinding<Model> {
  readonly id: string
  readonly provider: ProviderID
  readonly model: (input: {
    readonly id: string
    /** Deployment `http` settings, below each request's own. */
    readonly transport?: TransportOptions
    /** Defaults under each request's `providerOptions`. */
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

/** The request a media API of this kind must accept: one whose model is the kind's model. */
type MediaRequestOf<K extends MediaKind> = MediaRoute.MediaRequest & { readonly model: MediaModels[K] }

/** A built-in HTTP API. Internal: library users define APIs with `make`. */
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
export function http<const Name extends string>(input: Decision<Name>): Decision<Name>
export function http<const Name extends string>(input: Embedding<Name>): Embedding<Name>
export function http(
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  input: HttpInput<string, CompactionOperations | undefined, any, any, any, any> | Media | Decision | Embedding,
): Any {
  if (input.kind !== "language") return { ...input }
  return {
    name: input.name,
    kind: input.kind,
    protocol: input.protocol,
    path: input.path,
    headers: input.headers,
    transport: input.transport ?? HttpTransport.httpJson({ framing: input.framing }),
    capabilities: input.capabilities,
    compact: input.compact,
  }
}

/** An API from one function that turns a request into events. */
export const make = <const Name extends string>(input: {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
}): Custom<Name> => ({ name: input.name, kind: input.kind, stream: input.stream })

/**
 * The route a host serves this API on, with an explicit diagnostic id, so the route client, cache policy and compaction
 * run unchanged. The route carries the API's capabilities merged under the host's, and every model built from it, or
 * from the route after `with`, starts from them.
 */
export function bind<Compact extends CompactionOperations | undefined>(
  // oxlint-disable-next-line typescript-eslint/no-explicit-any
  api: Http<string, Compact, any>,
  host: Host,
): AnyRoute<Compact>
export function bind(api: Custom, host: Host): AnyRoute<undefined>
export function bind<Request extends MediaRoute.MediaRequest>(
  api: Media<string, MediaKind, Request>,
  host: MediaHost,
): MediaBinding<Request["model"]>
export function bind(api: Decision, host: MediaHost): DecisionRoute.Route
export function bind(api: Embedding, host: MediaHost): EmbeddingRoute.Route
export function bind(
  api: Any,
  host: Host,
): AnyRoute | MediaBinding<MediaModels[MediaKind]> | DecisionRoute.Route | EmbeddingRoute.Route {
  if (api.kind === "decision")
    return DecisionRoute.make({ ...jsonHost(api.headers, host), protocol: api.protocol, endpoint: endpoint(api, host) })
  if (api.kind === "embedding")
    return EmbeddingRoute.make({
      ...jsonHost(api.headers, host),
      protocol: api.protocol,
      endpoint: endpoint(api, host),
      maxValues: api.maxValues,
    })
  if (api.kind !== "language") return media(api, host)
  return "stream" in api ? custom(api, host) : httpRoute(api, host)
}

// oxlint-disable-next-line typescript-eslint/no-explicit-any
const httpRoute = (api: Http<string, CompactionOperations | undefined, any>, host: Host): AnyRoute =>
  Route.make({
    id: host.diagnosticID,
    provider: host.provider,
    providerMetadataKey: host.metadataKey,
    protocol: api.protocol,
    endpoint: Endpoint.path(api.path, { baseURL: host.baseURL, query: host.query }),
    auth: host.auth,
    headers: headers(api.headers, host.headers),
    transport: api.transport,
    options: host.options,
    capabilities: mergeCapabilities(api.capabilities, host.capabilities),
    compact: api.compact,
  })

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

// The host's diagnostic id and provider replace the protocol's, as a provider override on the media model did.
const media = (api: Media, host: MediaHost): MediaBinding<MediaModels[MediaKind]> => {
  const provider = ProviderID.make(host.provider)
  const route = {
    protocol: { ...api.protocol, id: host.diagnosticID, provider },
    path: api.path,
    headers: mergeHeaders(api.headers, host.headers),
  }
  return {
    id: host.diagnosticID,
    provider,
    model: (input) =>
      MODELS[api.kind](route, {
        id: input.id,
        auth: host.auth ?? Auth.none,
        baseURL: host.baseURL,
        // Media endpoints take no query of their own; the host's goes under every request's `http.query`.
        transport:
          host.query === undefined ? input.transport : mergeTransport({ http: { query: host.query } }, input.transport),
        providerOptions: input.providerOptions,
      }),
  }
}

const endpoint = <Request>(api: { readonly path: EndpointPart<MediaProtocol.Body, Request> }, host: MediaHost) =>
  Endpoint.path(api.path, { baseURL: host.baseURL, query: host.query })

const jsonHost = (headers: Record<string, string> | undefined, host: MediaHost) => {
  const merged = mergeHeaders(headers, host.headers)
  return {
    id: host.diagnosticID,
    provider: host.provider,
    providerMetadataKey: host.metadataKey,
    auth: host.auth,
    http: merged === undefined ? undefined : { headers: merged },
  }
}

const mergeHeaders = (api: Record<string, string> | undefined, host: Record<string, string> | undefined) =>
  api === undefined && host === undefined ? undefined : { ...api, ...host }

const headers = (
  api: Http["headers"],
  host: Host["headers"],
): ((input: { readonly request: LLMRequest }) => Record<string, string>) | undefined => {
  if (host === undefined) return api
  if (api === undefined) return () => host
  return (input) => ({ ...api(input), ...host })
}

// Wraps each event in a class instance so the route client decodes it as itself and never echoes it as a raw
// provider frame; a custom API that wants raw events emits them.
class Emitted {
  constructor(readonly event: StreamEvent) {}
}

const EmittedEvent = Schema.declare((input: unknown): input is Emitted => input instanceof Emitted)

const custom = (api: Custom, host: Host): AnyRoute =>
  Route.make({
    id: host.diagnosticID,
    provider: host.provider,
    providerMetadataKey: host.metadataKey,
    protocol: Protocol.make({
      id: api.name,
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
    }),
    // The custom transport never sends to it; models only need one set.
    endpoint: Endpoint.path("/", { baseURL: host.baseURL ?? `https://${encodeURIComponent(api.name)}.local` }),
    transport: {
      id: api.name,
      prepare: (input) => Effect.succeed({ middleware: input.middleware }),
      execute: (prepared: { readonly middleware?: HttpMiddleware }, request: LLMRequest, runtime) =>
        Effect.succeed({
          frames: api
            .stream(request, request.model, {
              execute: (http) =>
                RequestExecutor.withTimeout(
                  RequestExecutor.withTls(runtime.http.execute, request.http?.tls),
                  request.http?.timeout,
                )(http, prepared.middleware),
              http: prepared.middleware,
            })
            .pipe(Stream.map((event) => new Emitted(event))),
        }),
    },
    options: host.options,
    capabilities: host.capabilities,
  })

/** Capabilities by model ID: `*` globs matched case-insensitively, every match merged in order. */
export const modelCapabilities = (
  models: Readonly<Record<string, Capabilities>> | undefined,
  modelID: string,
): Capabilities | undefined => {
  if (models === undefined) return undefined
  const id = modelID.toLowerCase()
  return mergeCapabilities(
    ...Object.entries(models).flatMap(([pattern, caps]) => (glob(pattern).test(id) ? [caps] : [])),
  )
}

const glob = (pattern: string) =>
  new RegExp(
    `^${pattern
      .toLowerCase()
      .split("*")
      .map((part) => part.replace(/[.+?^${}()|[\]\\]/g, "\\$&"))
      .join(".*")}$`,
  )

export * as Api from "./api.js"

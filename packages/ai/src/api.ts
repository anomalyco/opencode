import { Effect, Schema, Stream } from "effect"
import type { HttpClientRequest, HttpClientResponse } from "effect/http"
import type { Auth } from "./route/auth.js"
import { Route, type AnyRoute, type CompactionOperations } from "./route/client.js"
import { Endpoint, type EndpointPart } from "./route/endpoint.js"
import { RequestExecutor } from "./route/executor.js"
import type { Framing } from "./route/framing.js"
import { Protocol } from "./route/protocol.js"
import { HttpTransport, type HttpMiddleware, type Transport } from "./route/transport/index.js"
import {
  type AIError,
  type Capabilities,
  type LanguageModel,
  type LLMRequest,
  mergeCapabilities,
  type ProviderID,
  type RequestOptions,
  type StreamEvent,
} from "./schema/index.js"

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
export type Any = Http<string, any, any> | Custom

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

/** A built-in HTTP API. Internal: library users define APIs with `make`. */
export const http = <
  const Name extends string,
  Compact extends CompactionOperations | undefined = undefined,
  Body = unknown,
  Frame = unknown,
  Event = unknown,
  State = unknown,
>(
  input: HttpInput<Name, Compact, Body, Frame, Event, State>,
): Http<Name, Compact, Body> => ({
  name: input.name,
  kind: input.kind,
  protocol: input.protocol,
  path: input.path,
  headers: input.headers,
  transport: input.transport ?? HttpTransport.httpJson({ framing: input.framing }),
  capabilities: input.capabilities,
  compact: input.compact as Compact,
})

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
export function bind(api: Any, host: Host): AnyRoute
export function bind(api: Any, host: Host): AnyRoute {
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

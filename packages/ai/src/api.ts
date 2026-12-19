import { Effect, Stream } from "effect"
import type { HttpClientError } from "effect/http"
import type { DecisionModelCompatibility, DecisionOptions, DecisionRequest, DecisionResponse } from "./decision.js"
import type { EmbeddingOptions, EmbeddingRequest, EmbeddingResponse } from "./embedding.js"
import type { Model } from "./model.js"
import type { Auth } from "./route/auth.js"
import { resolveApiKey } from "./route/credential.js"
import type { CompactionOperations, ExecuteOptions } from "./route/client.js"
import type { BaseURL, EndpointPart } from "./route/endpoint.js"
import { byModel } from "./api-internal.js"
import { flattenRequest, wrapSystemUpdate } from "./protocols/shared.js"
import { RequestExecutor } from "./route/executor.js"
import { makeTimeoutBudget, requireTerminalEvent, semanticChunkTimeout } from "./route/semantic-timeout.js"
import { Send } from "./route/send.js"
import { httpError, responseHttp } from "./route/executor-service.js"
import type { Framing } from "./route/framing.js"
import type { MediaProtocol } from "./route/media-protocol.js"
import type { MediaRoute } from "./route/media.js"
import type { Protocol } from "./route/protocol.js"
import { HttpTransport } from "./route/transport/http.js"
import type { Transport, TransportRuntime } from "./route/transport/index.js"
import {
  AIError,
  mergeCapabilities,
  mergeRequestOptions,
  UserMessage,
  type Capabilities,
  type LanguageModelCompatibility,
  type HttpContext,
  type LLMRequest,
  type NativeOptions,
  type NativeOptionsOf,
  type RequestOptions,
  type StreamEvent,
  type TextPart,
} from "./schema/index.js"

export type { BaseURL } from "./route/endpoint.js"

/**
 * By what a model does with an API: the accessor providers build its models with, the API's record and the view
 * providers show of it. Kind-indexed types and dispatch, `Model<K>` among them, all derive from it.
 */
export interface KindMap {
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- options and body vary per API
  readonly language: Entry<"model", Language, LanguageApi<string, any, any>>
  readonly image: MediaEntry<"image">
  readonly speech: MediaEntry<"speech">
  readonly transcription: MediaEntry<"transcription">
  readonly video: MediaEntry<"video">
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- options vary per API
  readonly decision: Entry<"decision", Decision<string, never>, DecisionApi<string, any>>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- options vary per API
  readonly embedding: Entry<"embedding", Embedding<string, never>, EmbeddingApi<string, any>>
}

interface Entry<Accessor, Record, View> {
  readonly accessor: Accessor
  readonly api: Record
  readonly view: View
}

// oxlint-disable-next-line typescript-eslint/no-explicit-any -- requests vary per API
type MediaEntry<K extends MediaKind> = Entry<K, Media<string, K, any>, MediaApi<string, K, any>>

/** What a model does with an API. Each verb binds a model to an API of its kind. */
export type Kind = keyof KindMap

/** Runs the handler for `kind` on its API. Handlers cover every kind, so none can be left out. */
export const matchKind = <K extends Kind, R extends { readonly [P in Kind]: unknown }>(
  kind: K,
  api: KindMap[K]["api"],
  handlers: { readonly [P in Kind]: (api: KindMap[P]["api"]) => R[P] },
): R[K] => handlers[kind](api)

/**
 * Where one host serves an API and how it authenticates: what `with` sets on any API. Shared by both runtimes, so
 * `baseURL` is a plain string; Effect callers that need a deferred `Effect` base URL use `Api.with(api, { baseURL })`
 * from `@opencode/ai/effect`.
 */
export interface HostSettings {
  readonly baseURL?: string
  readonly query?: Readonly<Record<string, string>>
  readonly auth?: Auth.ApiKey
  /** `native` namespace this API's models emit and read. */
  readonly metadataKey?: string
}

/** What `with` sets on a language API. Options, capabilities and compatibility merge over the API's. */
export interface LanguageSettings extends HostSettings {
  readonly options?: RequestOptions
  readonly capabilities?: Capabilities
  readonly compatibility?: LanguageModelCompatibility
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

/** The host facts a model's API shows: read-only, and set once known. */
export interface Host {
  /** Where requests go; unset only when the API names no host. */
  readonly baseURL?: string
  /** `native` namespace this API's models emit and read. */
  readonly metadataKey?: string
  /**
   * Language APIs: the `native` keys the API types. It maps each to its own field, or leaves out one it has no field
   * for, and sends any other key as written. Unset for media APIs, which send every key, and for an API from
   * `Api.make`, which reads `native` itself.
   */
  readonly nativeKeys?: ReadonlyArray<string>
}

/** The compaction a language API's models support, as plain data. */
export interface CompactionCapability {
  readonly endpoint?: true
  readonly trigger?: true
}

/** The capability a set of compaction operations gives. */
export type CapabilityOf<Compact extends CompactionOperations | undefined> = Compact extends CompactionOperations
  ? (Compact extends { readonly endpoint: object } ? { readonly endpoint: true } : {}) &
      (Compact extends { readonly trigger: object } ? { readonly trigger: true } : {})
  : undefined

export interface LanguageApi<
  Name extends string = string,
  Options extends NativeOptions = NativeOptions,
  Compact extends CompactionCapability | undefined = CompactionCapability | undefined,
> extends Ref<Name, "language"> {
  /**
   * A copy with `settings` applied; the type argument names the provider options its models take. A method, so an API
   * from the Promise entry, whose `with` takes only a string `baseURL`, is one too.
   */
  with<Next extends NativeOptions = Options>(settings: LanguageSettings): LanguageApi<Name, Next, Compact>
  /** Type only: the provider options this API's models take. */
  readonly "~options"?: Options
  /** Type only: the compaction this API's models support. */
  readonly "~compact"?: Compact
}

export interface MediaApi<
  Name extends string = string,
  K extends MediaKind = MediaKind,
  Options extends NativeOptions = NativeOptions,
> extends Ref<Name, K> {
  readonly with: (settings: MediaSettings) => MediaApi<Name, K, Options>
  /** Type only: the provider options this API's models take. */
  readonly "~options"?: Options
}

export interface DecisionApi<Name extends string = string, Options extends DecisionOptions = DecisionOptions>
  extends Ref<Name, "decision"> {
  /** `compatibility`: how the host takes media, for every model on this API. */
  readonly with: <Next extends DecisionOptions = Options>(
    settings: MediaSettings & { readonly compatibility?: DecisionModelCompatibility },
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
export type AnyApi = KindMap[Kind]["view"]

/** What public types show of an API. */
export type Public<A> =
  A extends LanguageApi<infer Name, infer Options, infer Compact>
    ? LanguageApi<Name, Options, Compact>
    : A extends MediaApi<infer Name, infer K, infer Options>
      ? MediaApi<Name, K, Options>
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

/** A default every model on an API starts from, fixed or by model ID. */
export type ByModel<A> = A | ((modelID: string) => A | undefined)

/** What `with` sets on a language API. Options, capabilities and compatibility merge over the API's. */
export interface LanguagePatch extends Connection {
  readonly options?: ByModel<RequestOptions>
  readonly capabilities?: ByModel<Capabilities>
  readonly compatibility?: ByModel<LanguageModelCompatibility>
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
  Options extends NativeOptions = NativeOptions,
> extends LanguagePatch,
    LanguageApi<Name, Options, CapabilityOf<Compact>> {
  readonly name: Name
  readonly kind: "language"
  /** Body encoding (`protocol.body`) and stream decoding (`protocol.stream`). */
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- events and state are internal to the codec
  readonly protocol: Protocol<Body, unknown, any, any>
  readonly path: EndpointPart<Body>
  /** Wire headers every request on this API sends, such as a version pin. */
  readonly headers?: (input: { readonly request: LLMRequest }) => Record<string, string>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- the prepared request is internal to the transport
  readonly transport: Transport<Body, any, unknown>
  readonly compact: Compact
  /** A copy with `patch` applied; the type argument names the provider options its models take. */
  readonly with: <Next extends NativeOptions = Options>(patch: LanguagePatch) => Http<Name, Compact, Body, Next>
}

export type MediaKind = "image" | "speech" | "transcription" | "video"

/** What `with` sets on a media, decision or embedding API. Headers merge over the API's. */
export interface MediaPatch extends Connection {
  readonly headers?: Record<string, string>
}

/** A built-in media API: one inline, streamed or queued media protocol and the path it starts at. */
export interface Media<
  Name extends string = string,
  K extends MediaKind = MediaKind,
  Request extends MediaRoute.MediaRequest = MediaRoute.MediaRequest,
> extends MediaPatch,
    MediaApi<Name, K, NativeOptionsOf<Request["model"]>> {
  readonly name: Name
  readonly kind: K
  readonly protocol: MediaProtocolOf<Request>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- the request type follows the protocol kind (streamed paths see `mode`); `http` checks it
  readonly path: EndpointPart<MediaProtocol.Body, any>
  readonly with: (patch: MediaPatch) => Media<Name, K, Request>
}

type MediaProtocolOf<Request> =
  | MediaProtocol.Inline<Request, never>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- events, frames and state are internal to the protocol
  | MediaProtocol.Streamed<Request, any, any, any>
  | MediaProtocol.Queued<Request, never, unknown>

/** What `with` sets on a decision API. */
export interface DecisionPatch extends MediaPatch {
  /** How the host takes media, for every model on this API. */
  readonly compatibility?: DecisionModelCompatibility
}

/** A built-in decision API: a JSON request and response on one path. */
export interface Decision<Name extends string = string, Options extends DecisionOptions = DecisionOptions>
  extends DecisionPatch,
    DecisionApi<Name, Options> {
  readonly name: Name
  readonly kind: "decision"
  readonly protocol: MediaProtocol.Inline<DecisionRequest, DecisionResponse> & {
    /** The host only takes inline data, so URL media is downloaded before `body.from`. */
    readonly inlineMedia?: boolean
  }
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
  readonly protocol: MediaProtocol.Inline<EmbeddingRequest, EmbeddingResponse>
  readonly path: EndpointPart<MediaProtocol.Body, EmbeddingRequest>
  /** A copy with `patch` applied; the type argument names the provider options its models take. */
  readonly with: <Next extends EmbeddingOptions = Options>(patch: EmbeddingPatch) => Embedding<Name, Next>
}

/** A language API from one function (`Api.make`): no codec, endpoint or transport. */
export interface Custom<Name extends string = string, Options extends NativeOptions = NativeOptions>
  extends LanguagePatch,
    LanguageApi<Name, Options, undefined> {
  readonly name: Name
  readonly kind: "language"
  readonly compact: undefined
  /** Normalizes the request and streams the function's events, sending its HTTP through `runtime`. */
  readonly run: (
    request: LLMRequest,
    runtime: TransportRuntime,
    options?: ExecuteOptions,
  ) => Stream.Stream<StreamEvent, AIError>
  /** A copy with `patch` applied; the type argument names the provider options its models take. */
  readonly with: <Next extends NativeOptions = Options>(patch: LanguagePatch) => Custom<Name, Next>
}

// oxlint-disable-next-line typescript-eslint/no-explicit-any -- lists of APIs erase the compaction and options types
export type Language = Http<string, any, unknown, any> | Custom

// oxlint-disable-next-line typescript-eslint/no-explicit-any -- compaction and options vary per API
export type Any = Language | Media | Decision<string, any> | Embedding<string, any>

export type HttpInput<Name extends string, Compact, Body, Frame, Event, State> = {
  readonly name: Name
  readonly kind: "language"
  readonly protocol: Protocol<Body, Frame, Event, State>
  readonly path: EndpointPart<Body>
  readonly headers?: (input: { readonly request: LLMRequest }) => Record<string, string>
  readonly capabilities?: ByModel<Capabilities>
  readonly compact?: Compact
} & ( // oxlint-disable-next-line typescript-eslint/no-explicit-any -- the prepared request is internal to the transport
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
// oxlint-disable-next-line typescript-eslint/no-explicit-any -- a request's model types its own options
type MediaRequestOf<K extends MediaKind> = MediaRoute.MediaRequest & { readonly model: Model<K, any> }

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
  // This signature can't tie each input's protocol to its kind's requests; the overloads do.
  if (input.kind !== "language") return { ...input, with: withMedia } as Media | Decision | Embedding
  return {
    name: input.name,
    kind: input.kind,
    protocol: input.protocol,
    path: input.path,
    headers: input.headers,
    transport: input.transport ?? HttpTransport.httpJson({ framing: input.framing }),
    capabilities: input.capabilities,
    compact: input.compact,
    with: withLanguage as Http["with"],
  }
}

const defined = <A extends object>(value: A): Partial<A> =>
  Object.fromEntries(Object.entries(value).filter(([, item]) => item !== undefined)) as Partial<A>

const mergeRecord = <A extends Readonly<Record<string, string>>>(
  base: A | undefined,
  next: A | undefined,
): A | undefined => {
  if (next === undefined) return base
  const clean = defined(next) as A
  return base === undefined ? clean : ({ ...base, ...clean } as A)
}

// `with` copies `this`, so a spread variant keeps its own fields; each API's `with` is typed by its record.
function withLanguage(this: Language, patch: LanguagePatch): Language {
  return {
    ...this,
    ...defined(patch),
    query: mergeRecord(this.query, patch.query),
    options: mergeByModel(this.options, patch.options, mergeRequestOptions),
    capabilities: mergeByModel(this.capabilities, patch.capabilities, mergeCapabilities),
    compatibility: mergeByModel(this.compatibility, patch.compatibility, (base, next) =>
      base === undefined || next === undefined ? (next ?? base) : { ...base, ...defined(next) },
    ),
  }
}

// Fixed defaults merge once; when either is by model ID, they merge for each model.
const mergeByModel = <A extends object>(
  base: ByModel<A> | undefined,
  next: ByModel<A> | undefined,
  merge: (base: A | undefined, next: A | undefined) => A | undefined,
): ByModel<A> | undefined => {
  if (base === undefined) return next
  if (next === undefined) return base
  if (typeof base !== "function" && typeof next !== "function") return merge(base, next)
  return (modelID) => merge(byModel(base, modelID), byModel(next, modelID))
}

function withMedia<A extends Media | Decision | Embedding>(this: A, patch: MediaPatch): A {
  return {
    ...this,
    ...defined(patch),
    query: mergeRecord(this.query, patch.query),
    headers: mergeRecord(this.headers, patch.headers),
  }
}

/** The base URL a model with this ID is served at. */
export const baseURL = (value: Connection["baseURL"], modelID: string): BaseURL | undefined =>
  value === undefined || typeof value === "string" || Effect.isEffect(value) ? value : value(modelID)

/** Most values one request may carry for a model. */
export const maxValues = (value: MaxValues | undefined, modelID: string) =>
  typeof value === "function" ? value(modelID) : value

/** What `stream` is given besides the request. */
export interface Context {
  /**
   * The resolved API key for this call: the request's `apiKey`, else the provider's key or environment variable.
   * `undefined` when no key is configured or when the provider uses non-key auth (AWS SigV4, OAuth or token flows,
   * `authToken`).
   */
  readonly apiKey?: string
}

/**
 * Turns a normalized request into events; the last one must be a `finish` event. The `HttpClient` it is given sends
 * through the client: the request's TLS, timeouts and `fetch`, and the caller's and the client's middleware. A failed
 * status fails with the classified `AIError` as the `HttpClientError`'s cause.
 */
export type StreamFunction = (
  request: LLMRequest,
  context: Context,
) => Stream.Stream<StreamEvent, AIError | HttpClientError.HttpClientError, RequestExecutor.Http>

/**
 * A language API from one function, served by a provider like a built-in one (`with` included). The request it gets
 * is normalized: tool namespaces flattened (definitions, past calls and results, a forced choice), chronological
 * system messages sent as `<system-update>` user text in place, tool updates folded into `request.tools`, and tool
 * schemas passed through unsanitized.
 */
export const make = <const Name extends string>(input: {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
}): Custom<Name> => ({
  name: input.name,
  kind: input.kind,
  compact: undefined,
  run: (request, runtime, options) => {
    const budget = makeTimeoutBudget()
    let http: HttpContext | undefined
    const base = Send.execute(runtime.http.execute, request.http)
    const execute: RequestExecutor.Interface["execute"] = (input, middleware) =>
      Effect.acquireUseRelease(
        budget.suspend.pipe(Effect.as(true)),
        () =>
          base(input, middleware).pipe(
            Effect.tap((response) =>
              Effect.sync(() => {
                http = responseHttp(response)
              }),
            ),
          ),
        () => budget.release(true),
      )
    const middleware = RequestExecutor.withFetch(request.http?.fetch, options?.http)
    const route = `${request.model.provider}/${request.model.api.name}`
    return Stream.unwrap(
      resolveApiKey(request.model.auth, request.apiKey).pipe(
        Effect.map((apiKey) =>
          input.stream(normalize(request), { apiKey }).pipe(
            Stream.provideContext(RequestExecutor.clientContext(execute, middleware)),
            Stream.mapError((error) => (error instanceof AIError ? error : fromClientError(error))),
            requireTerminalEvent(route),
            semanticChunkTimeout(route, request, {
              getHttp: () => http,
              getBudget: () => budget,
            }),
          ),
        ),
      ),
    )
  },
  with: withLanguage as Custom<Name>["with"],
})

/** The `AIError` an `HttpClientError` stands for: the one it carries, or its classification as a transport failure. */
export const fromClientError = (error: HttpClientError.HttpClientError) => {
  if (error.reason.cause instanceof AIError) return error.reason.cause
  const response = error.response
  return httpError({
    error,
    request: error.request,
    operation: response === undefined ? "request" : "read",
    http: response === undefined ? undefined : responseHttp(response),
  })
}

const normalize = (request: LLMRequest): LLMRequest => {
  const flat = flattenRequest(request)
  return {
    ...flat,
    messages: flat.messages.map((message) => {
      if (message.role !== "system") return message
      const text = message.content.filter((part): part is TextPart => part.type === "text")
      return new UserMessage({
        id: message.id,
        role: "user",
        content: [{ type: "text", text: wrapSystemUpdate(text), cache: text.at(-1)?.cache }],
      })
    }),
  }
}

export * as Api from "./api.js"

import { Effect, Schema } from "effect"
import type { DecisionModel, DecisionModelRoute, DecisionOptions } from "./decision.js"
import type { EmbeddingModel, EmbeddingModelRoute, EmbeddingOptions } from "./embedding.js"
import { Endpoint } from "./route/endpoint.js"
import { MediaRoute } from "./route/media.js"
import type { MediaProtocol } from "./route/media-protocol.js"
import {
  AIError,
  InvalidRequestError,
  ModelID,
  ProviderID,
  type NativeOptions,
  type RequestHttpOptions,
  type TransportOptions,
} from "./schema/index.js"

/**
 * What every media model carries: ids, the configured route, and deployment transport overlays. Modality classes
 * (`ImageModel`, `VideoModel`, `SpeechModel`, `TranscriptionModel`) extend it with their route type and a nominal
 * marker so one cannot stand in for the other in requests.
 */
export class MediaModel<Route extends MediaModel.Route, Options> {
  // As with `LanguageModel`, the route type is erased over `Options`; `fromRoute` and the constructor trust that the
  // route accepts every request this model's `Options` admit.
  declare protected readonly _Options: Options
  /** Type only: the full route `routeOf` reads. */
  declare protected readonly _Route: Route
  readonly id: ModelID
  readonly provider: ProviderID
  /** Its name and how it runs; how it encodes requests and reaches its host stays internal. */
  readonly route: MediaModel.Route
  /** Deployment `http` settings, below each request's own. */
  readonly transport?: TransportOptions
  /** Defaults under each request's `native`, such as options a provider package reads from its settings. */
  readonly native?: NativeOptions

  constructor(input: MediaModel.Input<Route>) {
    this.id = ModelID.make(input.id)
    this.provider = ProviderID.make(input.provider)
    this.route = input.route
    this.transport = input.transport
    this.native = input.native
  }
}

export namespace MediaModel {
  export type Options = NativeOptions

  /** A media model's route as public types show it. */
  export interface Route {
    readonly id: string
    readonly kind: "inline" | "stream" | "queued"
  }

  export interface Input<Route> {
    readonly id: string | ModelID
    readonly provider: string | ProviderID
    readonly route: Route
    readonly transport?: TransportOptions
    readonly native?: NativeOptions
  }

  /** A protocol plus its canonical start path; `ModelInput.baseURL` overrides `baseURL` per deployment. */
  export interface RouteInput<Request extends MediaRoute.MediaRequest, Protocol> {
    readonly protocol: Protocol
    readonly path: Endpoint.EndpointPart<MediaProtocol.Body, Request>
    readonly baseURL?: string
    /** Headers the protocol requires on every call, such as a pinned API version; deployment headers win. */
    readonly headers?: Record<string, string>
  }

  export type InlineRouteInput<Request extends MediaRoute.MediaRequest, Response> = RouteInput<
    Request,
    MediaProtocol.Inline<Request, Response>
  >

  export type StreamRouteInput<Request extends MediaRoute.MediaRequest, Event, Frame, State> = RouteInput<
    MediaProtocol.Addressed<Request>,
    MediaProtocol.Streamed<Request, Event, Frame, State>
  >

  export type QueuedRouteInput<Request extends MediaRoute.MediaRequest, Response, Token> = RouteInput<
    Request,
    MediaProtocol.Queued<Request, Response, Token>
  >

  export type AnyRouteInput<Request extends MediaRoute.MediaRequest, Event, Response, Frame, State, Token> =
    | InlineRouteInput<Request, Response>
    | StreamRouteInput<Request, Event, Frame, State>
    | QueuedRouteInput<Request, Response, Token>
}

/**
 * Type only: marks a model's public route view so only a route read off a built model can stand in for a full one;
 * `{ id: "x" }` written by hand cannot.
 */
export declare const builtRoute: unique symbol

/** The full route behind a model's `route`, for internal callers that run it. */
export function routeOf<Options extends DecisionOptions>(model: DecisionModel<Options>): DecisionModelRoute<Options>
export function routeOf<Options extends EmbeddingOptions>(model: EmbeddingModel<Options>): EmbeddingModelRoute<Options>
export function routeOf<Route extends MediaModel.Route>(model: MediaModel<Route, unknown>): Route
export function routeOf(model: { readonly route: unknown }) {
  // Every model is built with its full route, so the view is the route itself.
  return model.route
}

/** Compose a protocol route input with one deployment through `MediaRoute.inline`, `queued`, or `stream`. */
export const composeRoute = <Request extends MediaRoute.MediaRequest, Event, Response, Frame, State, Token>(
  route: MediaModel.AnyRouteInput<Request, Event, Response, Frame, State, Token>,
  input: MediaRoute.ModelInput,
  collect: (events: ReadonlyArray<Event>) => Effect.Effect<Response, AIError>,
): MediaRoute.AnyRoute<Request, Event, Response> => {
  if (isStreamInput(route)) return MediaRoute.stream({ ...composition(route, input), collect })
  if (isQueuedInput(route)) return composeQueuedRoute(route, input)
  return MediaRoute.inline(composition(route, input))
}

/** Compose a queued protocol route input with one deployment through `MediaRoute.queued`. */
export const composeQueuedRoute = <Request extends MediaRoute.MediaRequest, Response, Token>(
  route: MediaModel.QueuedRouteInput<Request, Response, Token>,
  input: MediaRoute.ModelInput,
) => MediaRoute.queued(composition(route, input))

const composition = <Request extends MediaRoute.MediaRequest, Protocol>(
  route: MediaModel.RouteInput<Request, Protocol>,
  input: MediaRoute.ModelInput,
): MediaRoute.Composition<Request> & { readonly protocol: Protocol } => ({
  protocol: route.protocol,
  endpoint: Endpoint.path(route.path, { baseURL: input.baseURL ?? route.baseURL }),
  auth: input.auth,
  headers: route.headers,
})

const isStreamInput = <Request extends MediaRoute.MediaRequest, Event, Response, Frame, State, Token>(
  route: MediaModel.AnyRouteInput<Request, Event, Response, Frame, State, Token>,
): route is MediaModel.StreamRouteInput<Request, Event, Frame, State> => route.protocol.kind === "stream"

const isQueuedInput = <Request extends MediaRoute.MediaRequest, Event, Response, Frame, State, Token>(
  route: MediaModel.AnyRouteInput<Request, Event, Response, Frame, State, Token>,
): route is MediaModel.QueuedRouteInput<Request, Response, Token> => route.protocol.kind === "queued"

/** Lift a synchronous Schema-class constructor into a typed `InvalidRequest` failure. */
export const tryRequest = <A>(make: () => A): Effect.Effect<A, AIError> =>
  Effect.try({
    try: make,
    catch: (error) =>
      error instanceof AIError
        ? error
        : new AIError({
            reason: new InvalidRequestError({
              message: error instanceof Error ? error.message : String(error),
              cause: error,
            }),
          }),
  })

// `http` can carry `fetch`, so it passes through unchecked.
const RequestHttp = Schema.declare((_: unknown): _ is RequestHttpOptions => true)

/** Parse a normalized request on its schema's type side; models and assets are checked as instances and kept as is. */
export const requestParser = <Fields extends Schema.Struct.Fields>(schema: Schema.Struct<Fields>) => {
  const parse = Schema.decodeUnknownSync(
    Schema.toType(Schema.Struct({ ...schema.fields, http: Schema.optional(RequestHttp) })),
  )
  return (normalize: () => unknown) => tryRequest(() => parse(normalize()))
}

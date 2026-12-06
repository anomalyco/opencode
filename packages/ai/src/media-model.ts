import { internal } from "./api-internal.js"
import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Api } from "./api.js"
import type { Model } from "./model.js"
import { Auth } from "./route/auth.js"
import { Endpoint } from "./route/endpoint.js"
import { MediaProtocol } from "./route/media-protocol.js"
import { MediaRoute } from "./route/media.js"
import { AIError, InvalidRequestError, type RequestHttpOptions } from "./schema/index.js"

/**
 * The route a media model runs on: its API's protocol at the API's path and host, with its auth. The API's name and the
 * model's provider replace the protocol's, so errors name this host. Built for each call, never stored on the model.
 */
export const routeOf = <Request extends MediaRoute.MediaRequest, Event, Response>(
  model: Model<Api.MediaKind>,
  collect: (events: ReadonlyArray<Event>) => Effect.Effect<Response, AIError>,
): MediaRoute.AnyRoute<Request, Event, Response> => {
  const api = internal(model.api)
  const composition = {
    endpoint: Endpoint.path(api.path, { baseURL: Api.baseURL(api.baseURL, model.id) }),
    auth: Auth.fromAuthentication(api.auth),
    headers: api.headers,
    query: api.query,
  }
  const identity = { id: api.name, provider: model.provider }
  // The protocol was checked against its requests when the API was built; the model's kind decides which they are.
  const protocol = api.protocol
  if (protocol.kind === "stream")
    return MediaRoute.stream({ ...composition, protocol: { ...protocol, ...identity }, collect })
  if (protocol.kind === "queued") return MediaRoute.queued({ ...composition, protocol: { ...protocol, ...identity } })
  return MediaRoute.inline({ ...composition, protocol: { ...protocol, ...identity } })
}

/**
 * The inline route a decision or embedding model runs on: its API's JSON protocol at the API's path, host and query,
 * with its auth. The HTTP plumbing (URL, query, auth, headers, `http` overlays, surrogate sanitizing) is the media one.
 */
export const jsonRouteOf = <Request extends MediaRoute.MediaRequest, Response>(
  model: MediaRoute.MediaRequest["model"],
  api: Api.Connection & {
    readonly name: string
    readonly path: Endpoint.EndpointPart<MediaProtocol.Body, Request>
    readonly headers?: Record<string, string>
    readonly protocol: {
      readonly name: string
      readonly body: { readonly from: (request: Request) => Effect.Effect<Record<string, unknown>, AIError> }
      readonly response: {
        readonly decode: (
          response: HttpClientResponse.HttpClientResponse,
          context: { readonly request: Request; readonly metadataKey: string },
        ) => Effect.Effect<Response, AIError>
      }
    }
  },
) =>
  MediaRoute.inline({
    protocol: MediaProtocol.inline<Request, Response>(
      MediaProtocol.identity({ id: api.name, name: api.protocol.name, provider: model.provider }),
      {
        body: {
          from: (request) => api.protocol.body.from(request).pipe(Effect.map((body) => MediaProtocol.json(body))),
        },
        response: {
          decode: (response, context) =>
            api.protocol.response.decode(response, {
              request: context.request,
              metadataKey: api.metadataKey ?? model.provider,
            }),
        },
      },
    ),
    endpoint: Endpoint.path(api.path, { baseURL: Api.baseURL(api.baseURL, model.id), query: api.query }),
    auth: Auth.fromAuthentication(api.auth),
    headers: api.headers,
  })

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

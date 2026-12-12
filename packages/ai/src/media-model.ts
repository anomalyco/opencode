import { internal } from "./api-internal.js"
import { Effect, Option, Schema } from "effect"
import { Api } from "./api.js"
import type { Model } from "./model.js"
import { resolve } from "./route/credential.js"
import { Endpoint, type EndpointPart } from "./route/endpoint.js"
import { MediaProtocol } from "./route/media-protocol.js"
import { MediaRoute } from "./route/media.js"
import { AIError, parseTimeouts, RequestEncoding, type RequestHttpOptions, type RequestTimeout } from "./schema/index.js"
import { Secret } from "./secret.js"

/**
 * The route a media model runs on: its API's protocol at the API's path and host, with its auth. The API's name and the
 * model's provider replace the protocol's, so errors name this host. Built for each call, never stored on the model.
 */
export const routeOf = <Request extends MediaRoute.MediaRequest, Event, Response>(
  model: Model<Api.MediaKind>,
  collect: (events: ReadonlyArray<Event>) => Effect.Effect<Response, AIError>,
  apiKey?: MediaRoute.MediaRequest["apiKey"],
): MediaRoute.AnyRoute<Request, Event, Response> => {
  const api = internal(model.api)
  const composition = compose(api, model, apiKey)
  // The protocol was checked against its requests when the API was built; the model's kind decides which they are.
  const protocol = { ...api.protocol, id: api.name, provider: model.provider }
  if (protocol.kind === "stream") return MediaRoute.stream({ ...composition, protocol, collect })
  if (protocol.kind === "queued") return MediaRoute.queued({ ...composition, protocol })
  return MediaRoute.inline({ ...composition, protocol })
}

/** The inline route a decision or embedding model runs on, composed the way `routeOf` composes a media one. */
export const inlineRouteOf = <Request extends MediaRoute.MediaRequest, Response>(
  model: Model<"decision" | "embedding">,
  api: Host<Request> & { readonly name: string; readonly protocol: MediaProtocol.Inline<Request, Response> },
  apiKey?: MediaRoute.MediaRequest["apiKey"],
) =>
  MediaRoute.inline({
    ...compose(api, model, apiKey),
    protocol: { ...api.protocol, id: api.name, provider: model.provider },
  })

type Host<Request> = Api.Connection & {
  readonly path: EndpointPart<MediaProtocol.Body, Request>
  readonly headers?: Record<string, string>
}

const compose = <Request extends MediaRoute.MediaRequest>(
  api: Host<Request>,
  model: Model<Exclude<Api.Kind, "language">>,
  apiKey: MediaRoute.MediaRequest["apiKey"],
): MediaRoute.Composition<Request> => ({
  endpoint: Endpoint.path(api.path, { baseURL: Api.baseURL(api.baseURL, model.id) }),
  auth: resolve(api.auth, model.auth, apiKey),
  headers: api.headers,
  query: api.query,
})

/** Lift a synchronous Schema-class constructor into a typed `InvalidRequest` failure. */
export const tryRequest = <A>(make: () => A): Effect.Effect<A, AIError> =>
  Effect.try({
    try: make,
    catch: (error) =>
      error instanceof AIError
        ? error
        : new AIError({
            reason: new AIError.InvalidRequest({
              message: error instanceof Error ? error.message : String(error),
              cause: error,
            }),
          }),
  })

const Strings = Schema.optional(Schema.Record(Schema.String, Schema.String))
const Timeout = Schema.declare<RequestTimeout>(
  (value): value is RequestTimeout => value !== undefined && Option.isSome(parseTimeouts(value)),
  { expected: "RequestTimeout" },
)
const Tls = Schema.Struct({ cert: Schema.String, key: Schema.String, passphrase: Schema.optional(Schema.String) })

const RequestHttp: Schema.Codec<RequestHttpOptions> = Schema.Struct({
  headers: Strings,
  timeout: Schema.optional(Timeout),
  query: Strings,
  body: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  encoding: Schema.optional(RequestEncoding),
  tls: Schema.optional(Tls),
  fetch: Schema.optional(Schema.declare((value): value is typeof globalThis.fetch => typeof value === "function")),
})

// A secret is kept as the instance it is, so its value stays hidden.
const RequestApiKey = Schema.declare(
  (value: unknown): value is string | Secret => typeof value === "string" || value instanceof Secret,
)

/** Parse a normalized request on its schema's type side; models and assets are checked as instances and kept as is. */
export const requestParser = <Fields extends Schema.Struct.Fields>(schema: Schema.Struct<Fields>) => {
  const parse = Schema.decodeUnknownSync(
    Schema.toType(
      Schema.Struct({ ...schema.fields, http: Schema.optional(RequestHttp), apiKey: Schema.optional(RequestApiKey) }),
    ),
  )
  return (normalize: () => unknown) => tryRequest(() => parse(normalize()))
}

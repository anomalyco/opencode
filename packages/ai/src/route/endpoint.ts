import { Effect } from "effect"
import { AIError, type TextRequest } from "../schema/index.js"

/**
 * A base URL, or an effect that builds one when a model is made: it reads the environment then, and fails on settings
 * that name no valid host.
 */
export type BaseURL = string | Effect.Effect<string, AIError>

export interface EndpointInput<Body, Request = TextRequest> {
  readonly request: Request
  readonly body: Body
}

export type EndpointPart<Body, Request = TextRequest> = string | ((input: EndpointInput<Body, Request>) => string)

/**
 * Declarative URL construction for one route.
 *
 * `Endpoint` carries URL construction for one route. Routes with a canonical
 * host put `baseURL` here; provider helpers can override it by configuring the
 * route before selecting a model.
 *
 * `path` may be a string or a function of `EndpointInput`, for routes whose
 * URL embeds the model id, region, or another body field (e.g. Bedrock,
 * Gemini). Media routes reuse the same shape with their own request type.
 */
export interface Definition<Body, Request = TextRequest> {
  readonly baseURL?: BaseURL
  readonly path: EndpointPart<Body, Request>
  readonly query?: Record<string, string>
}

export type EndpointPatch<Body, Request = TextRequest> = Partial<Definition<Body, Request>>

/** Construct an `Endpoint` from a path string or path function. */
export function path<Body, Request = TextRequest>(
  value: EndpointPart<Body, Request>,
  options?: Omit<Resolved<Body, Request>, "path">,
): Resolved<Body, Request>
export function path<Body, Request = TextRequest>(
  value: EndpointPart<Body, Request>,
  options: Omit<Definition<Body, Request>, "path">,
): Definition<Body, Request>
export function path<Body, Request = TextRequest>(
  value: EndpointPart<Body, Request>,
  options: Omit<Definition<Body, Request>, "path"> = {},
): Definition<Body, Request> {
  return { ...options, path: value }
}

/** A definition whose base URL is known; only these render. */
export type Resolved<Body, Request = TextRequest> = Definition<Body, Request> & { readonly baseURL?: string }

/** `endpoint` with its base URL read; bad settings fail as an invalid request. */
export const resolve = <Body, Request>(
  endpoint: Definition<Body, Request>,
): Effect.Effect<Resolved<Body, Request>, AIError> =>
  endpoint.baseURL === undefined || typeof endpoint.baseURL === "string"
    ? Effect.succeed({ ...endpoint, baseURL: endpoint.baseURL })
    : endpoint.baseURL.pipe(
        Effect.map((baseURL) => ({ ...endpoint, baseURL })),
        Effect.mapError((error) => new AIError({ reason: new AIError.InvalidRequest({ message: error.message }) })),
      )

export type QueryValues = Readonly<Record<string, string | ReadonlyArray<string>>>

export const trimBaseUrl = (value: string) => value.replace(/\/+$/, "")

/** Join `baseURL` and `path` and parse the result; an invalid URL fails as `InvalidRequest`. */
export const join = (baseURL: string | undefined, path: string): Effect.Effect<URL, AIError> => {
  const base = trimBaseUrl(baseURL ?? "")
  if (base.length === 0) return parse(path)
  const trimmed = path.replace(/^\/+/, "")
  return parse(trimmed.length === 0 ? base : `${base}/${trimmed}`)
}

/** Overlay `query` parameters onto `url` in place; array values become repeated parameters. */
export const applyQuery = (url: URL, query: QueryValues | undefined): URL => {
  for (const [key, value] of Object.entries(query ?? {})) {
    if (typeof value === "string") {
      url.searchParams.set(key, value)
    } else {
      url.searchParams.delete(key)
      for (const item of value) url.searchParams.append(key, item)
    }
  }
  return url
}

const renderPart = <Body, Request>(part: EndpointPart<Body, Request>, input: EndpointInput<Body, Request>) =>
  typeof part === "function" ? part(input) : part

/** `endpoint`'s URL for `input`; a base URL and path that make no valid URL fail as an invalid request. */
export const render = <Body, Request = TextRequest>(
  endpoint: Resolved<Body, Request>,
  input: EndpointInput<Body, Request>,
): Effect.Effect<URL, AIError> =>
  join(endpoint.baseURL, renderPart(endpoint.path, input)).pipe(Effect.map((url) => applyQuery(url, endpoint.query)))

/** `value` as a URL; one that does not parse fails as an invalid request. */
export const parse = (value: string): Effect.Effect<URL, AIError> => {
  const url = URL.parse(value)
  return url === null
    ? Effect.fail(new AIError({ reason: new AIError.InvalidRequest({ message: `Invalid request URL: ${value}` }) }))
    : Effect.succeed(url)
}

export * as Endpoint from "./endpoint.js"

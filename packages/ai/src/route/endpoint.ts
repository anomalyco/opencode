import { Effect } from "effect"
import { AIError, InvalidRequestError, type LLMRequest, type ProviderConfigurationError } from "../schema/index.js"

/**
 * A base URL, or an effect that builds one when a request is sent: it reads the environment then, and fails on
 * settings that name no valid host.
 */
export type BaseURL = string | Effect.Effect<string, ProviderConfigurationError>

export interface EndpointInput<Body, Request = LLMRequest> {
  readonly request: Request
  readonly body: Body
}

export type EndpointPart<Body, Request = LLMRequest> = string | ((input: EndpointInput<Body, Request>) => string)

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
export interface Definition<Body, Request = LLMRequest> {
  readonly baseURL?: BaseURL
  readonly path: EndpointPart<Body, Request>
  readonly query?: Record<string, string>
}

export type EndpointPatch<Body, Request = LLMRequest> = Partial<Definition<Body, Request>>

/** Construct an `Endpoint` from a path string or path function. */
export function path<Body, Request = LLMRequest>(
  value: EndpointPart<Body, Request>,
  options?: Omit<Resolved<Body, Request>, "path">,
): Resolved<Body, Request>
export function path<Body, Request = LLMRequest>(
  value: EndpointPart<Body, Request>,
  options: Omit<Definition<Body, Request>, "path">,
): Definition<Body, Request>
export function path<Body, Request = LLMRequest>(
  value: EndpointPart<Body, Request>,
  options: Omit<Definition<Body, Request>, "path"> = {},
): Definition<Body, Request> {
  return { ...options, path: value }
}

export const merge = <Body, Request = LLMRequest>(
  base: Definition<Body, Request>,
  patch: EndpointPatch<Body, Request>,
): Definition<Body, Request> => ({
  ...base,
  ...patch,
  baseURL: patch.baseURL ?? base.baseURL,
  path: patch.path ?? base.path,
  query: patch.query === undefined ? base.query : { ...base.query, ...patch.query },
})

/** A definition whose base URL is known; only these render. */
export type Resolved<Body, Request = LLMRequest> = Definition<Body, Request> & { readonly baseURL?: string }

/** The base URL, read now. */
export const baseURL = (value: BaseURL | undefined): Effect.Effect<string | undefined, ProviderConfigurationError> =>
  value === undefined || typeof value === "string" ? Effect.succeed(value) : value

/** `endpoint` with its base URL read; bad settings fail as an invalid request. */
export const resolve = <Body, Request>(
  endpoint: Definition<Body, Request>,
): Effect.Effect<Resolved<Body, Request>, AIError> =>
  endpoint.baseURL === undefined || typeof endpoint.baseURL === "string"
    ? Effect.succeed({ ...endpoint, baseURL: endpoint.baseURL })
    : endpoint.baseURL.pipe(
        Effect.map((baseURL) => ({ ...endpoint, baseURL })),
        Effect.mapError((error) => new AIError({ reason: new InvalidRequestError({ message: error.message }) })),
      )

export const trimBaseUrl = (value: string) => value.replace(/\/+$/, "")

const renderPart = <Body, Request>(part: EndpointPart<Body, Request>, input: EndpointInput<Body, Request>) =>
  typeof part === "function" ? part(input) : part

export const render = <Body, Request = LLMRequest>(
  endpoint: Resolved<Body, Request>,
  input: EndpointInput<Body, Request>,
) => {
  const url = new URL(`${trimBaseUrl(endpoint.baseURL ?? "")}${renderPart(endpoint.path, input)}`)
  for (const [key, value] of Object.entries(endpoint.query ?? {})) url.searchParams.set(key, value)
  return url
}

export * as Endpoint from "./endpoint.js"

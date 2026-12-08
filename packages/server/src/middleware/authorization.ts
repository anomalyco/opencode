import { ServerAuth } from "../auth"
import { UnauthorizedError } from "@opencode/protocol/errors"
import { Authorization } from "@opencode/protocol/middleware/authorization"
export { Authorization } from "@opencode/protocol/middleware/authorization"
import { PTY_CONNECT_PATH, PTY_CONNECT_TICKET_QUERY } from "@opencode/protocol/groups/pty"
import { PERSISTENT_PTY_CONNECT_PATH } from "@opencode/protocol/groups/persistent-pty"
import { MCP_CLIENT_PATH } from "@opencode/protocol/groups/mcp"
import { BROWSER_TUNNEL_PATH, hasBrowserTunnelUpgrade } from "@opencode/protocol/groups/experimental/browser-tunnel"
import {
  isWebSocketUpgrade,
  MACHINE_FILE_READ_PATH,
  MACHINE_FILE_TICKET_QUERY,
  MACHINE_LINK_PATH,
} from "@opencode/protocol/groups/machine"
import { PAIRING_CONNECT_PATH } from "@opencode/protocol/groups/server"
import { Context, Effect, Layer, Redacted, Result } from "effect"
import { Base64 } from "effect/encoding"
import { HttpEffect, HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"

export const AUTH_TOKEN_QUERY = "auth_token"
const WWW_AUTHENTICATE = 'Basic realm="Secure Area"'
const BASIC_AUTH = /^Basic\s+(.+)$/i
const EMPTY_CREDENTIAL: ServerAuth.DecodedCredentials = { username: "", password: Redacted.make("") }

// Request sources already verified by ServerProcess.dispatch so HttpApi middleware skips duplicate hashing.
// Bound to the verified credential fingerprint so rotated or different configs cannot reuse a cached mark.
// Unverified requests (ServerFetch, Code Mode internal fetches, direct tests) are never in this map.
const verifiedRequests = new WeakMap<object, string>()

export function markAuthorizedRequest(request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) {
  const source = request.source
  if (typeof source !== "object" || source === null) return
  const key = ServerAuth.fingerprint(config)
  if (key !== undefined) verifiedRequests.set(source, key)
}

function isVerifiedRequest(request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) {
  const source = request.source
  if (typeof source !== "object" || source === null) return false
  const key = ServerAuth.fingerprint(config)
  return key !== undefined && verifiedRequests.get(source) === key
}

function decodeCredential(input: string) {
  const decoded = Base64.decodeString(input)
  if (Result.isFailure(decoded)) return EMPTY_CREDENTIAL
  const separator = decoded.success.indexOf(":")
  if (separator === -1) return EMPTY_CREDENTIAL
  return { username: decoded.success.slice(0, separator), password: Redacted.make(decoded.success.slice(separator + 1)) }
}

function queryParam(url: string, name: string) {
  const start = url.indexOf("?")
  if (start === -1) return undefined
  const end = url.indexOf("#", start + 1)
  const value = new URLSearchParams(end === -1 ? url.slice(start + 1) : url.slice(start + 1, end)).get(name)
  return value || undefined
}

export function singleSearchParam(
  params: Readonly<Record<string, string | ReadonlyArray<string> | undefined>>,
  key: string,
) {
  const value = params[key]
  return typeof value === "string" && value !== "" ? value : undefined
}

function mayHaveAuthTokenQuery(url: string) {
  return url.includes("auth_token=") || (url.includes("?") && url.includes("%"))
}

function credentialFromRequest(request: HttpServerRequest.HttpServerRequest) {
  const token = mayHaveAuthTokenQuery(request.url) ? queryParam(request.url, AUTH_TOKEN_QUERY) : undefined
  if (token) return decodeCredential(token)
  const authorization = request.headers.authorization
  if (authorization !== undefined) {
    const match = BASIC_AUTH.exec(authorization)
    if (match) return decodeCredential(match[1])
  }
  return EMPTY_CREDENTIAL
}

const UNAUTHORIZED_MESSAGE = "Authentication required"

// Browsers show a native credentials prompt for a Basic challenge even on fetch, which would stall the web app
// before it can show its own sign-in screen. Only non-browser clients and page navigations get the challenge.
function challengeRequest(request: HttpServerRequest.HttpServerRequest) {
  const mode = request.headers["sec-fetch-mode"]
  return mode === undefined || mode === "navigate"
}

// Matches what the Authorization middleware encodes, for requests rejected before the HttpApi runs.
export function unauthorizedResponse(request: HttpServerRequest.HttpServerRequest) {
  return HttpServerResponse.jsonUnsafe(
    { _tag: "UnauthorizedError", message: UNAUTHORIZED_MESSAGE },
    { status: 401, headers: challengeRequest(request) ? { "www-authenticate": WWW_AUTHENTICATE } : undefined },
  )
}

export function isAuthorizedRequest(request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) {
  const authorization = request.headers.authorization
  if (
    authorization !== undefined &&
    !mayHaveAuthTokenQuery(request.url) &&
    ServerAuth.authorizedBasicHeader(authorization, config)
  )
    return true
  return ServerAuth.authorized(credentialFromRequest(request), config) || authorizedSessionCookie(request, config)
}

export function authorizedRequest(request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) {
  return Effect.succeed(isAuthorizedRequest(request, config))
}

/** Whether the request signs in with a session a pairing link issued rather than the server password, which wins. */
export function pairedRequest(request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) {
  return credentialFromRequest(request).pipe(
    Effect.map((credential) => {
      const session = ServerAuth.verifySession(Redacted.value(credential.password), config)
      if (!session && ServerAuth.authorized(credential, config)) return false
      return session || authorizedSessionCookie(request, config)
    }),
  )
}

function authorizedSessionCookie(request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) {
  if (request.headers.cookie === undefined) return false
  const token = request.cookies[ServerAuth.sessionCookieName(request.headers.host)]
  if (!token) return false
  // Same-site pages on other ports still send this cookie, so only same-origin requests may use it.
  const origin = request.headers.origin
  if (origin !== undefined && URL.parse(origin)?.host !== request.headers.host) return false
  return ServerAuth.verifySession(token, config)
}

export const authorizationLayer = Layer.effect(
  Authorization,
  Effect.gen(function* () {
    const config = yield* ServerAuth.Config
    if (!ServerAuth.required(config)) return Authorization.of((effect) => effect)
    return Authorization.of((effect) =>
      Effect.withFiber((fiber) => {
        const request = Context.getUnsafe(fiber.context, HttpServerRequest.HttpServerRequest)
        if (isVerifiedRequest(request, config)) return effect
        return authorize(request, config, effect)
      }),
    )
  }),
)

function authorize<E, R>(
  request: HttpServerRequest.HttpServerRequest,
  config: ServerAuth.Info,
  effect: Effect.Effect<HttpServerResponse.HttpServerResponse, E, R>,
) {
  return Effect.gen(function* () {
    const route = yield* HttpRouter.RouteContext
    const params = yield* HttpServerRequest.ParsedSearchParams
    // Ticketed PTY and client MCP connects (browsers cannot set headers on WebSocket upgrades) and pairing links
    // skip credential checks here; their handlers consume and validate the ticket or code. Use the route and
    // ParsedSearchParams selected by Effect so authorization and handlers cannot disagree about the path or query.
    if (
      (request.method === "GET" &&
        (route.route.path === PTY_CONNECT_PATH ||
          route.route.path === PERSISTENT_PTY_CONNECT_PATH ||
          route.route.path === MCP_CLIENT_PATH) &&
        singleSearchParam(params, PTY_CONNECT_TICKET_QUERY) !== undefined) ||
      route.route.path === PAIRING_CONNECT_PATH
    )
      return yield* effect
    // A machine's link takes no server password: a worker holding it could call the whole API. Only a WebSocket
    // upgrade to the route Effect selected passes here, and that is safe because the socket carries nothing until
    // the link's own handshake has proved a paired key or a valid join secret, as an SSH port does. Any other
    // request to the route is checked like the rest, and with machines off the handler answers the upgrade as an
    // unknown route.
    if (route.route.path === MACHINE_LINK_PATH && isWebSocketUpgrade(request)) return yield* effect
    // Media elements cannot send credentials, so a machine file read may carry a signed ticket instead. Verify the
    // ticket against the router's parsed path here so authorization and handler see the exact same parameters.
    if (
      route.route.path === MACHINE_FILE_READ_PATH &&
      (request.method === "GET" || request.method === "HEAD")
    ) {
      const ticket = singleSearchParam(params, MACHINE_FILE_TICKET_QUERY)
      const path = singleSearchParam(params, "path")
      if (ticket !== undefined && path !== undefined && ServerAuth.verifyFileTicket(ticket, path, config))
        return yield* effect
    }
    // Browser stream tunnel upgrades authenticate with a short-lived, single-use attachment-bound ticket
    // in the x-opencode-browser-ticket header, consumed atomically by the handler.
    if (route.route.path === BROWSER_TUNNEL_PATH && hasBrowserTunnelUpgrade(request)) return yield* effect
    if (isAuthorizedRequest(request, config)) return yield* effect
    if (challengeRequest(request))
      yield* HttpEffect.appendPreResponseHandler((_request, response) =>
        Effect.succeed(HttpServerResponse.setHeader(response, "www-authenticate", WWW_AUTHENTICATE)),
      )
    return yield* new UnauthorizedError({ message: UNAUTHORIZED_MESSAGE })
  })
}

import { ServerAuth } from "../auth"
import { UnauthorizedError } from "@opencode/protocol/errors"
import { Authorization } from "@opencode/protocol/middleware/authorization"
export { Authorization } from "@opencode/protocol/middleware/authorization"
import { ServerIdentity } from "@opencode/core/server-identity"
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
import { AUTH_LOGIN_PATH, AUTH_REGISTER_PATH } from "@opencode/protocol/groups/auth"
import { Effect, Layer, Option, Redacted } from "effect"
import { Base64 } from "effect/encoding"
import { HttpEffect, HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"

export const AUTH_TOKEN_QUERY = "auth_token"
const WWW_AUTHENTICATE = 'Basic realm="Secure Area"'

function emptyCredential() {
  return { username: "", password: Redacted.make("") }
}

function decodeCredential(input: string) {
  return Effect.fromResult(Base64.decodeString(input)).pipe(
    Effect.match({
      onFailure: emptyCredential,
      onSuccess: (header) => {
        const separator = header.indexOf(":")
        if (separator === -1) return emptyCredential()
        return { username: header.slice(0, separator), password: Redacted.make(header.slice(separator + 1)) }
      },
    }),
  )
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

function credentialFromRequest(request: HttpServerRequest.HttpServerRequest) {
  const token = queryParam(request.url, AUTH_TOKEN_QUERY)
  if (token) return decodeCredential(token)
  const match = /^Basic\s+(.+)$/i.exec(request.headers.authorization ?? "")
  if (match) return decodeCredential(match[1])
  return Effect.succeed(emptyCredential())
}

const UNAUTHORIZED_MESSAGE = "Authentication required"

// Browsers show a native credentials prompt for a Basic challenge even on fetch, which would stall the web app
// before it can show its own sign-in screen. Only non-browser clients and page navigations get the challenge.
function challengeRequest(request: HttpServerRequest.HttpServerRequest) {
  const mode = request.headers["sec-fetch-mode"]
  return mode === undefined || mode === "navigate"
}

// Matches what the Authorization middleware encodes, for requests rejected before the HttpApi runs.
export function unauthorizedResponse(
  request: HttpServerRequest.HttpServerRequest,
  methods: ReadonlyArray<"password" | "local"> = [],
) {
  return HttpServerResponse.jsonUnsafe(
    { _tag: "UnauthorizedError", message: UNAUTHORIZED_MESSAGE, methods: [...methods] },
    { status: 401, headers: challengeRequest(request) ? { "www-authenticate": WWW_AUTHENTICATE } : undefined },
  )
}

/** The service that verifies local account sessions, or none when local accounts are off. */
export function localIdentity(config: ServerAuth.Info) {
  if (!config.local) return Effect.succeed(undefined)
  return Effect.map(Effect.serviceOption(ServerIdentity.Service), Option.getOrUndefined)
}

export function authorizedRequest(
  request: HttpServerRequest.HttpServerRequest,
  config: ServerAuth.Info,
  identity: ServerIdentity.Interface | undefined,
) {
  return credentialFromRequest(request).pipe(
    Effect.flatMap((credential) => {
      if (identity === undefined) return Effect.succeed(ServerAuth.authorized(credential, config))
      // Local accounts authorize only with database sessions; the shared password grants nothing. The token
      // rides the Basic password field (query tokens decode into it too) or the session cookie.
      return authorizedIdentityRequest(credential, request, identity)
    }),
  )
}

/** Whether the request signs in with a session token issued by a pairing link rather than the server password. */
export function pairedRequest(request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) {
  return credentialFromRequest(request).pipe(
    Effect.map(
      (credential) =>
        credential.username === config.username &&
        ServerAuth.verifySession(Redacted.value(credential.password), config),
    ),
  )
}

// Same-site pages on other ports still send this cookie, so only same-origin requests may use it.
function sessionCookieToken(request: HttpServerRequest.HttpServerRequest) {
  const token = request.cookies[ServerAuth.sessionCookieName(request.headers.host)]
  if (!token) return
  const origin = request.headers.origin
  if (origin !== undefined && URL.parse(origin)?.host !== request.headers.host) return
  return token
}

function authorizedIdentityRequest(
  credential: ServerAuth.DecodedCredentials,
  request: HttpServerRequest.HttpServerRequest,
  identity: ServerIdentity.Interface,
) {
  const token = Redacted.value(credential.password)
  const cookieToken = sessionCookieToken(request)
  if (token === "" && cookieToken === undefined) return Effect.succeed(false)
  return Effect.gen(function* () {
    const verified = token === "" ? undefined : yield* identity.verify(token)
    if (verified !== undefined) return true
    return cookieToken !== undefined && (yield* identity.verify(cookieToken)) !== undefined
  })
}

export const authorizationLayer = Layer.effect(
  Authorization,
  Effect.gen(function* () {
    const config = yield* ServerAuth.Config
    if (!ServerAuth.required(config)) return Authorization.of((effect) => effect)
    return Authorization.of((effect) =>
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest
        const route = yield* HttpRouter.RouteContext
        const identity = yield* localIdentity(config)
        const params = yield* HttpServerRequest.ParsedSearchParams
        // Ticketed PTY and client MCP connects (browsers cannot set headers on WebSocket upgrades), pairing
        // links, and local sign-in skip credential checks here; their handlers consume and validate the
        // ticket, code, or credentials. Use the route and ParsedSearchParams selected by Effect so
        // authorization and handlers cannot disagree about the path or query.
        if (
          (request.method === "GET" &&
            (route.route.path === PTY_CONNECT_PATH ||
              route.route.path === PERSISTENT_PTY_CONNECT_PATH ||
              route.route.path === MCP_CLIENT_PATH) &&
            singleSearchParam(params, PTY_CONNECT_TICKET_QUERY) !== undefined) ||
          route.route.path === PAIRING_CONNECT_PATH ||
          route.route.path === AUTH_REGISTER_PATH ||
          route.route.path === AUTH_LOGIN_PATH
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
        if (yield* authorizedRequest(request, config, identity)) return yield* effect
        if (challengeRequest(request))
          yield* HttpEffect.appendPreResponseHandler((_request, response) =>
            Effect.succeed(HttpServerResponse.setHeader(response, "www-authenticate", WWW_AUTHENTICATE)),
          )
        return yield* new UnauthorizedError({
          message: UNAUTHORIZED_MESSAGE,
          methods: config.local ? ["local"] : ["password"],
        })
      }),
    )
  }),
)

import { NodeHttpServerRequest } from "@effect/platform-node"
import { Devices } from "@opencode/core/device"
import { P2p } from "@opencode/core/machine/p2p"
import { UnauthorizedError } from "@opencode/protocol/errors"
import {
  DEVICE_FILE_READ_PATH,
  DEVICE_FILE_TICKET_QUERY,
  DEVICE_LINK_PATH,
  isWebSocketUpgrade,
} from "@opencode/protocol/groups/device"
import { BROWSER_TUNNEL_PATH, hasBrowserTunnelUpgrade } from "@opencode/protocol/groups/experimental/browser-tunnel"
import { MCP_CLIENT_PATH } from "@opencode/protocol/groups/mcp"
import { PERSISTENT_PTY_CONNECT_PATH } from "@opencode/protocol/groups/persistent-pty"
import { PTY_CONNECT_PATH, PTY_CONNECT_TICKET_QUERY } from "@opencode/protocol/groups/pty"
import { PAIRING_CONNECT_PATH } from "@opencode/protocol/groups/server"
import { Authorization } from "@opencode/protocol/middleware/authorization"
import { Context, Effect, Layer, Option, Redacted } from "effect"
import { Base64 } from "effect/encoding"
import { HttpEffect, HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"
import { ServerAuth } from "../auth"

export { Authorization } from "@opencode/protocol/middleware/authorization"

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
  const end = url.indexOf("#")
  if (start === -1 || (end !== -1 && start > end)) return undefined
  // Keep the leading `?` so URLSearchParams strips only that one, matching URL.searchParams.
  const value = new URLSearchParams(url.slice(start, end === -1 ? undefined : end)).get(name)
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

/**
 * Extracts the authenticated `blood-p2p` `opencode-http/1` principal bound to this request's underlying
 * `Duplex` socket via `P2p.httpPrincipals`. Never inspects HTTP headers.
 */
export function p2pPrincipalFromRequest(
  request: HttpServerRequest.HttpServerRequest,
): P2p.DeviceHttpPrincipal | undefined {
  const incoming = NodeHttpServerRequest.toIncomingMessage(request)
  if (!incoming || typeof incoming !== "object" || !("socket" in incoming) || !incoming.socket) return undefined
  return P2p.httpPrincipals.get(incoming.socket)
}

/** Maps an authenticated principal to the key used by `DeviceStreamTracker` and `PushList`. */
export function principalKey(principal: ServerAuth.Principal): string {
  if (principal.kind === "password") return ServerAuth.PASSWORD_PRINCIPAL_ID
  if (principal.kind === "legacy_session") return principal.tokenHash
  if (principal.kind === "worker") return principal.machineId
  return principal.deviceId
}

/** Whether a principal ID encoded into a file ticket has been revoked or removed from the device registry. */
export function isPrincipalRevoked(principalId: string, devices?: Devices.Interface): boolean {
  if (principalId === ServerAuth.PASSWORD_PRINCIPAL_ID) return false
  if (!devices) return false
  if (principalId.startsWith("dev_")) return devices.getClient(principalId) === undefined
  return devices.isLegacyTokenRevoked(principalId)
}

/**
 * Classifies a request's Basic / `auth_token` credential without consulting `Devices`:
 * - `"password"` — exact server password match
 * - `"other"` — a Basic credential with the configured username that is not the server password
 * - `"none"` — no credential or wrong username
 */
export function classifyBasicCredential(
  request: HttpServerRequest.HttpServerRequest,
  config: ServerAuth.Info,
): Effect.Effect<"none" | "password" | "other"> {
  return credentialFromRequest(request).pipe(
    Effect.map((credential) => {
      if (credential.username !== config.username) return "none"
      return ServerAuth.verifyPassword(Redacted.value(credential.password), config) ? "password" : "other"
    }),
  )
}

const UNAUTHORIZED_MESSAGE = "Authentication required"

// Browsers show a native credentials prompt for a Basic challenge even on fetch, which would stall the web app
// before it can show its own sign-in screen. Only non-browser clients and page navigations get the challenge.
function challengeRequest(request: HttpServerRequest.HttpServerRequest) {
  if (p2pPrincipalFromRequest(request) !== undefined) return false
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

/**
 * Resolves the calling principal across P2P (`opencode-http/1`), server password, per-device `ocdev_*` tokens,
 * and legacy password-derived session tokens (rejecting revoked legacy tokens and recording seen ones).
 */
export function resolvePrincipal(
  request: HttpServerRequest.HttpServerRequest,
  config: ServerAuth.Info,
  devicesOverride?: Devices.Interface,
  devicesAllowed?: Effect.Effect<boolean>,
): Effect.Effect<ServerAuth.Principal | undefined> {
  return Effect.gen(function* () {
    const devices = devicesOverride ?? Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))

    // P2P client stream: authenticate strictly by the pinned Ed25519 key in `P2p.httpPrincipals`, ignoring any
    // `Authorization` header on the stream so a P2P client cannot escalate to the server password.
    const p2p = p2pPrincipalFromRequest(request)
    if (p2p !== undefined) {
      if (devicesAllowed && !(yield* devicesAllowed)) return undefined
      if (!devices || !devices.ready()) return undefined
      const live = yield* devices.lookupByKey(p2p.key)
      if (!live || live.id !== p2p.id) return undefined
      return { kind: "p2p_client", deviceId: live.id, key: p2p.key } satisfies ServerAuth.Principal
    }

    const credential = yield* credentialFromRequest(request)
    if (credential.username !== config.username) return undefined
    const secret = Redacted.value(credential.password)

    if (ServerAuth.verifyPassword(secret, config)) {
      return { kind: "password" } satisfies ServerAuth.Principal
    }

    if (secret.startsWith("ocdev_")) {
      if (devicesAllowed && !(yield* devicesAllowed)) return undefined
      if (!devices || !devices.ready()) return undefined
      const client = yield* devices.verifyClientToken(secret)
      if (!client) return undefined
      return {
        kind: "client_token",
        deviceId: client.id,
        tokenHash: client.tokenHash ?? ServerAuth.hashToken(secret),
      } satisfies ServerAuth.Principal
    }

    if (ServerAuth.verifySession(secret, config)) {
      const tokenHash = ServerAuth.hashToken(secret)
      if (devices) {
        if (!devices.ready() || devices.isLegacyTokenRevoked(tokenHash)) return undefined
        yield* devices.recordLegacyToken(tokenHash, request.headers["user-agent"])
      }
      return { kind: "legacy_session", tokenHash } satisfies ServerAuth.Principal
    }

    return undefined
  })
}

export function authorizedRequest(
  request: HttpServerRequest.HttpServerRequest,
  config: ServerAuth.Info,
  devicesOverride?: Devices.Interface,
  devicesAllowed?: Effect.Effect<boolean>,
) {
  return resolvePrincipal(request, config, devicesOverride, devicesAllowed).pipe(
    Effect.map((principal) => principal !== undefined),
  )
}

/**
 * Whether the request authenticates as a paired device (P2P client, `ocdev_*` client token, or active legacy
 * password-derived session token) rather than the local server password.
 */
export function pairedRequest(
  request: HttpServerRequest.HttpServerRequest,
  config: ServerAuth.Info,
  devicesOverride?: Devices.Interface,
): Effect.Effect<boolean> {
  return Effect.gen(function* () {
    if (p2pPrincipalFromRequest(request) !== undefined) return true
    const devices = devicesOverride ?? Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const credential = yield* credentialFromRequest(request)
    if (credential.username !== config.username) return false
    const secret = Redacted.value(credential.password)
    if (ServerAuth.verifyPassword(secret, config)) return false
    if (secret.startsWith("ocdev_")) {
      if (!devices || !devices.ready()) return false
      return (yield* devices.verifyClientToken(secret)) !== undefined
    }
    if (ServerAuth.verifySession(secret, config)) {
      if (devices && devices.isLegacyTokenRevoked(ServerAuth.hashToken(secret))) return false
      return true
    }
    return false
  })
}

export const authorizationLayer = Layer.effect(
  Authorization,
  Effect.gen(function* () {
    const config = yield* ServerAuth.Config
    if (!ServerAuth.required(config)) return Authorization.of((effect) => effect)
    const devices = Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const devicesFlag = Option.getOrUndefined(
      yield* Effect.serviceOption(
        Context.Service<unknown, { readonly enabled: Effect.Effect<boolean> }>("@opencode/DevicesFlag"),
      ),
    )
    return Authorization.of((effect) =>
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest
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
        if (route.route.path === DEVICE_LINK_PATH && isWebSocketUpgrade(request)) return yield* effect
        // Media elements cannot send credentials, so a device file read may carry a signed ticket instead.
        // Verify the ticket against the router's parsed path here so authorization and handler see the exact same parameters.
        if (
          route.route.path === DEVICE_FILE_READ_PATH &&
          (request.method === "GET" || request.method === "HEAD")
        ) {
          const ticket = singleSearchParam(params, DEVICE_FILE_TICKET_QUERY)
          const path = singleSearchParam(params, "path")
          if (
            ticket !== undefined &&
            path !== undefined &&
            (ServerAuth.verifyPrincipalFileTicket(ticket, path, config, (id) => isPrincipalRevoked(id, devices)) ||
              ServerAuth.verifyFileTicket(ticket, path, config))
          )
            return yield* effect
        }
        // Browser stream tunnel upgrades authenticate with a short-lived, single-use connection-bound ticket
        // in the x-opencode-browser-ticket header, consumed atomically by the handler.
        if (route.route.path === BROWSER_TUNNEL_PATH && hasBrowserTunnelUpgrade(request)) return yield* effect
        if (yield* authorizedRequest(request, config, devices, devicesFlag?.enabled)) return yield* effect
        if (challengeRequest(request))
          yield* HttpEffect.appendPreResponseHandler((_request, response) =>
            Effect.succeed(HttpServerResponse.setHeader(response, "www-authenticate", WWW_AUTHENTICATE)),
          )
        return yield* new UnauthorizedError({ message: UNAUTHORIZED_MESSAGE })
      }),
    )
  }),
)
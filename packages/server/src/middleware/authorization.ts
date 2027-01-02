import { NodeHttpServerRequest } from "@effect/platform-node"
import { Devices } from "@opencode/core/device"
import { P2p } from "@opencode/core/machine/p2p"
import { UnauthorizedError } from "@opencode/protocol/errors"
import {
  DEVICE_DIRECT_PATH,
  DEVICE_FILE_READ_PATH,
  DEVICE_FILE_TICKET_QUERY,
  hasDeviceDirectUpgrade,
  PAIR_JOIN_PATH,
} from "@opencode/protocol/groups/device"
import { BROWSER_TUNNEL_PATH, hasBrowserTunnelUpgrade } from "@opencode/protocol/groups/experimental/browser-tunnel"
import { MCP_CLIENT_PATH } from "@opencode/protocol/groups/mcp"
import { PERSISTENT_PTY_CONNECT_PATH } from "@opencode/protocol/groups/persistent-pty"
import { PTY_CONNECT_PATH, PTY_CONNECT_TICKET_QUERY } from "@opencode/protocol/groups/pty"
import { PAIRING_CONNECT_PATH } from "@opencode/protocol/groups/server"
import { Authorization } from "@opencode/protocol/middleware/authorization"
import { Effect, Layer, Option, Redacted } from "effect"
import { Base64 } from "effect/encoding"
import { HttpEffect, HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"
import { ServerAuth } from "../auth"
import { DevicesFlag } from "../handlers/device"
import { DeviceStreamTracker } from "../stream-tracker"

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

/** Whether a principal ID encoded into a ticket has been revoked or removed from the device registry. */
export function isPrincipalRevoked(principalId: string, devices?: Devices.Interface): Effect.Effect<boolean> {
  if (principalId === ServerAuth.PASSWORD_PRINCIPAL_ID || !devices) return Effect.succeed(false)
  // Upgraded legacy devices keep their `old_*` row ID when authenticating as `p2p_client`;
  // legacy HTTP sessions use their 64-char hex `tokenHash` instead.
  if (principalId.startsWith("dev_") || principalId.startsWith("old_")) {
    return Effect.map(devices.getClient(principalId), (client) => client === undefined)
  }
  return devices.isLegacyTokenRevoked(principalId)
}

/**
 * Validates the principal bound to a consumed upgrade ticket against revocation, `RemoteAccess` policy, and the
 * `devices` flag. Returns an HTTP rejection status (`401` or `403`), or `undefined` when allowed.
 */
export const validateTicketPrincipal = Effect.fnUntraced(function* (
  principalId: string | undefined,
  options: {
    readonly auth: ServerAuth.Info
    readonly devices: Devices.Interface | undefined
    readonly policyDenied: Effect.Effect<string | undefined>
    readonly devicesEnabled: Effect.Effect<boolean>
  },
) {
  if (ServerAuth.required(options.auth) && principalId === undefined) return 401 as const
  if (principalId === undefined || principalId === ServerAuth.PASSWORD_PRINCIPAL_ID) return undefined
  if (yield* isPrincipalRevoked(principalId, options.devices)) return 401 as const
  if ((yield* options.policyDenied) !== undefined) return 403 as const
  if (DeviceStreamTracker.isDevicePrincipal(principalId) && !(yield* options.devicesEnabled)) return 403 as const
  return undefined
})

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

type RequestAuthCache = {
  principal?: {
    readonly username: string
    readonly password: string | undefined
    readonly devices: Devices.Interface | undefined
    readonly value: ServerAuth.Principal | undefined
  }
  fileTicket?: {
    readonly ticket: string
    readonly path: string
    readonly password: string | undefined
    readonly value: ServerAuth.DecodedFileTicket | undefined
  }
}

// Keyed by `request.source` so the cached auth result survives `request.modify(...)` across pre-router dispatch,
// `RemoteAccess`, `authorizationLayer`, and route handlers without leaking past the request lifetime.
const requestAuth = new WeakMap<object, RequestAuthCache>()

function authCacheFor(request: HttpServerRequest.HttpServerRequest): RequestAuthCache {
  const key: object = request.source ?? request
  const existing = requestAuth.get(key)
  if (existing) return existing
  const created: RequestAuthCache = {}
  requestAuth.set(key, created)
  return created
}

function configPassword(config: ServerAuth.Info): string | undefined {
  return Option.isSome(config.password) && config.password.value !== "" ? config.password.value : undefined
}

/** Decodes and HMAC-verifies a principal-bound file ticket at most once per request for a given `(ticket, path)`. */
export function resolveFileTicket(
  request: HttpServerRequest.HttpServerRequest,
  ticket: string,
  path: string,
  config: ServerAuth.Info,
): ServerAuth.DecodedFileTicket | undefined {
  const password = configPassword(config)
  const cache = authCacheFor(request)
  const cached = cache.fileTicket
  if (cached && cached.ticket === ticket && cached.path === path && cached.password === password) {
    return cached.value
  }
  const value = ServerAuth.decodePrincipalFileTicket(ticket, path, config)
  cache.fileTicket = { ticket, path, password, value }
  return value
}

/**
 * Resolves the calling principal once per request across P2P (`opencode-http/1`), server password, per-device
 * `ocdev_*` tokens, and legacy password-derived session tokens (rejecting revoked legacy tokens and recording seen
 * ones). When `devicesAllowed` is supplied, it is still enforced on cached `p2p_client` and `client_token` results.
 */
export function resolvePrincipal(
  request: HttpServerRequest.HttpServerRequest,
  config: ServerAuth.Info,
  devicesOverride?: Devices.Interface,
  devicesAllowed?: Effect.Effect<boolean>,
): Effect.Effect<ServerAuth.Principal | undefined> {
  return Effect.gen(function* () {
    const devices = devicesOverride ?? Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const password = configPassword(config)
    const cache = authCacheFor(request)
    const cached = cache.principal
    if (
      cached &&
      cached.username === config.username &&
      cached.password === password &&
      cached.devices === devices
    ) {
      if (
        devicesAllowed &&
        (cached.value?.kind === "p2p_client" || cached.value?.kind === "client_token") &&
        !(yield* devicesAllowed)
      ) {
        return undefined
      }
      return cached.value
    }

    const store = (value: ServerAuth.Principal | undefined) => {
      cache.principal = { username: config.username, password, devices, value }
      return value
    }

    // P2P client stream: authenticate strictly by the pinned Ed25519 key in `P2p.httpPrincipals`, ignoring any
    // `Authorization` header on the stream so a P2P client cannot escalate to the server password.
    const p2p = p2pPrincipalFromRequest(request)
    if (p2p !== undefined) {
      if (devicesAllowed && !(yield* devicesAllowed)) return undefined
      if (!devices) return store(undefined)
      const live = yield* devices.lookupByKey(p2p.key)
      if (!live || live.id !== p2p.id) return store(undefined)
      return store({ kind: "p2p_client", deviceId: live.id, key: p2p.key })
    }

    const credential = yield* credentialFromRequest(request)
    if (credential.username !== config.username) return store(undefined)
    const secret = Redacted.value(credential.password)

    if (ServerAuth.verifyPassword(secret, config)) {
      return store({ kind: "password" })
    }

    if (secret.startsWith("ocdev_")) {
      if (devicesAllowed && !(yield* devicesAllowed)) return undefined
      if (!devices) return store(undefined)
      const client = yield* devices.verifyClientToken(secret)
      if (!client) return store(undefined)
      return store({
        kind: "client_token",
        deviceId: client.id,
        tokenHash: client.tokenHash ?? ServerAuth.hashToken(secret),
      })
    }

    if (ServerAuth.verifySession(secret, config)) {
      const tokenHash = ServerAuth.hashToken(secret)
      if (devices) {
        if (yield* devices.isLegacyTokenRevoked(tokenHash)) return store(undefined)
        yield* devices.recordLegacyToken(tokenHash, request.headers["user-agent"])
      }
      return store({ kind: "legacy_session", tokenHash })
    }

    return store(undefined)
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

export const authorizationLayer = Layer.effect(
  Authorization,
  Effect.gen(function* () {
    const config = yield* ServerAuth.Config
    if (!ServerAuth.required(config)) return Authorization.of((effect) => effect)
    const devices = Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const devicesFlag = Option.getOrUndefined(yield* Effect.serviceOption(DevicesFlag.Service))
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
        // Media elements cannot send credentials, so a device file read may carry a signed ticket instead.
        // Verify the ticket against the router's parsed path here so authorization and handler see the exact same parameters.
        if (
          route.route.path === DEVICE_FILE_READ_PATH &&
          (request.method === "GET" || request.method === "HEAD")
        ) {
          const ticket = singleSearchParam(params, DEVICE_FILE_TICKET_QUERY)
          const path = singleSearchParam(params, "path")
          if (ticket !== undefined && path !== undefined) {
            const decoded = resolveFileTicket(request, ticket, path, config)
            if (decoded !== undefined && !(yield* isPrincipalRevoked(decoded.principalId, devices))) return yield* effect
          }
        }
        // Browser stream tunnel upgrades authenticate with a short-lived, single-use connection-bound ticket
        // in the x-opencode-browser-ticket header, consumed atomically by the handler.
        if (route.route.path === BROWSER_TUNNEL_PATH && hasBrowserTunnelUpgrade(request)) return yield* effect
        // Direct worker pairing validates the single-use pairing code and Ed25519 signature; direct worker
        // WebSocket upgrades authenticate with a mutual Ed25519 challenge-response or a one-time bulk token.
        if (request.method === "POST" && route.route.path === PAIR_JOIN_PATH) return yield* effect
        if (route.route.path === DEVICE_DIRECT_PATH && hasDeviceDirectUpgrade(request)) return yield* effect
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
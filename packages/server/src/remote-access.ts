export * as RemoteAccess from "./remote-access"

import { Config } from "@opencode/core/config"
import { Devices } from "@opencode/core/device"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { ManagedPolicy } from "@opencode/core/managed-policy"
import { AbsolutePath } from "@opencode/core/schema"
import { DEVICE_FILE_READ_PATH, DEVICE_FILE_TICKET_QUERY } from "@opencode/protocol/groups/device"
import { Global } from "@opencode/util/global"
import { Effect, Option } from "effect"
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"
import { ServerAuth } from "./auth"
import { p2pPrincipalFromRequest, resolveFileTicket, resolvePrincipal } from "./middleware/authorization"

/**
 * Reads the `experimental.server.pair` statement denying remote access, if any. Managed policy is server-wide, so it is
 * read from the server's base config Location as loaded now: a Console workspace's policy counts once its plugin has
 * loaded it.
 */
export const make = Effect.gen(function* () {
  const global = yield* Global.Service
  const locations = yield* LocationServiceMap.Service
  return Config.Service.use((config) => config.entries()).pipe(
    Effect.map((entries) => ManagedPolicy.match(ManagedPolicy.statements(entries), "experimental.server.pair", "*")),
    Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
    Effect.orDie,
    Effect.map((policy) => (policy?.effect === "deny" ? `${policy.message}: remote access is turned off` : undefined)),
  )
})

function isPairedFileTicketRequest(request: HttpServerRequest.HttpServerRequest, auth: ServerAuth.Info): boolean {
  const url = URL.parse(request.url, "http://localhost")
  if (!url || url.pathname !== DEVICE_FILE_READ_PATH) return false
  const ticket = url.searchParams.get(DEVICE_FILE_TICKET_QUERY)
  const path = url.searchParams.get("path")
  if (!ticket || !path) return false
  const decoded = resolveFileTicket(request, ticket, path, auth)
  return decoded !== undefined && decoded.principalId !== ServerAuth.PASSWORD_PRINCIPAL_ID
}

// Requests from other machines and from paired devices (P2P clients, client device tokens, legacy sessions, and
// paired principal file tickets) are refused while the policy denies remote access. Tunnel traffic arrives over
// loopback, so a device on the tunnel is stopped by its paired session, and the tunnel itself does not start.
export const layer = HttpRouter.middleware(
  Effect.gen(function* () {
    const auth = yield* ServerAuth.Config
    const devices = Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const denied = yield* make
    return (effect) =>
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest
        if (!remotePeer(request) && p2pPrincipalFromRequest(request) === undefined) {
          const principal = yield* resolvePrincipal(request, auth, devices)
          const paired = principal !== undefined && ServerAuth.isPairedPrincipal(principal)
          if (!paired && !isPairedFileTicketRequest(request, auth)) return yield* effect
        }
        const message = yield* denied
        if (message === undefined) return yield* effect
        return HttpServerResponse.jsonUnsafe({ _tag: "ForbiddenError", message }, { status: 403 })
      })
  }),
  { global: true },
)

// Requests without a socket (embedded routes, workerd) and Unix socket requests have no peer address.
function remotePeer(request: HttpServerRequest.HttpServerRequest) {
  const address = Option.getOrUndefined(request.remoteAddress)
  return address !== undefined && !/^(127\.|::1$|::ffff:127\.)/.test(address)
}
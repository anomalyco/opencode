export * as RemoteAccess from "./remote-access"

import { Config } from "@opencode/core/config"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { ManagedPolicy } from "@opencode/core/managed-policy"
import { Plugin } from "@opencode/core/plugin"
import { AbsolutePath } from "@opencode/core/schema"
import { Global } from "@opencode/util/global"
import { Effect, Option } from "effect"
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"
import { ServerAuth } from "./auth"
import { pairedRequest } from "./middleware/authorization"

/**
 * Reads the `experimental.server.pair` statement denying remote access, if any. Managed policy is server-wide, so it is
 * read from the server's base config Location, once its plugins have loaded so a Console workspace's policy counts.
 */
export const make = Effect.gen(function* () {
  const global = yield* Global.Service
  const locations = yield* LocationServiceMap.Service
  return Plugin.awaitActivation.pipe(
    Effect.andThen(Config.Service.use((config) => config.entries())),
    Effect.map((entries) => ManagedPolicy.match(ManagedPolicy.statements(entries), "experimental.server.pair", "*")),
    Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
    Effect.orDie,
    Effect.map((policy) => (policy?.effect === "deny" ? `${policy.message}: remote access is turned off` : undefined)),
  )
})

// Requests from other machines and from paired devices are refused while the policy denies remote access. Tunnel
// traffic arrives over loopback, so a device on the tunnel is stopped by its paired session, and the tunnel itself
// does not start.
export const layer = HttpRouter.middleware(
  Effect.gen(function* () {
    const auth = yield* ServerAuth.Config
    const denied = yield* make
    return (effect) =>
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest
        if (!remotePeer(request) && !(yield* pairedRequest(request, auth))) return yield* effect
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

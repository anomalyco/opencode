import { hostname } from "node:os"
import { Duration, Effect } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Config } from "@opencode/core/config"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-services"
import { ManagedPolicy } from "@opencode/core/managed-policy"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { AbsolutePath } from "@opencode/core/schema"
import { ForbiddenError, UnauthorizedError } from "@opencode/protocol/errors"
import { Global } from "@opencode/util/global"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { ServerInfo } from "../server-info"
import { ServerPairing } from "../pairing"

export const ServerHandler = HttpApiBuilder.group(Api, "server.server", (handlers) =>
  Effect.gen(function* () {
    const pairing = yield* ServerPairing.Service
    const auth = yield* ServerAuth.Config
    const global = yield* Global.Service
    const locations = yield* LocationServiceMap.Service
    // Pairing belongs to the server, not a directory, so its policy comes from the server's base configuration.
    const denied = Effect.gen(function* () {
      const config = yield* Config.Service
      return ManagedPolicy.match(ManagedPolicy.statements(yield* config.entries()), "experimental.server.pair", "*")
    }).pipe(
      Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
      Effect.orDie,
      Effect.map((policy) =>
        policy?.effect === "deny" ? `${policy.message}: device pairing is turned off` : undefined,
      ),
    )

    return handlers
      .handle("server.info", () =>
        Effect.gen(function* () {
          const info = yield* ServerInfo.Service
          return {
            version: info.app.version ?? "unknown",
            pid: process.pid ?? 0,
            hostname: hostname() || undefined,
            urls: info.urls(),
            paths: info.paths,
            capabilities: { persistentPty: PersistentPty.available },
          }
        }),
      )
      .handle(
        "server.pair",
        Effect.fnUntraced(function* () {
          const message = yield* denied
          if (message) return yield* new ForbiddenError({ message })
          return yield* pairing.issue()
        }),
      )
      .handle(
        "server.connect",
        Effect.fnUntraced(function* (ctx) {
          const request = yield* HttpServerRequest.HttpServerRequest
          // Browser navigations ask for HTML; everything else is an API client that wants the token.
          const browser = request.headers.accept?.includes("text/html") === true
          const message = yield* denied
          if (message) {
            if (!browser) return yield* new ForbiddenError({ message })
            return HttpServerResponse.text(message, { status: 403 })
          }
          const token = (yield* pairing.consume(ctx.params.code)) ? ServerAuth.issueSession(auth) : undefined
          if (token === undefined) {
            if (!browser) return yield* new UnauthorizedError({ message: "Pairing link expired or already used" })
            return HttpServerResponse.text(
              "This pairing link expired or was already used. Run `opencode pair` to get a new one.",
              { status: 401 },
            )
          }
          if (!browser) return { token }
          return HttpServerResponse.redirect("/").pipe(
            HttpServerResponse.setCookieUnsafe(ServerAuth.sessionCookieName(request.headers.host), token, {
              path: "/",
              httpOnly: true,
              sameSite: "lax",
              maxAge: Duration.seconds(ServerAuth.SESSION_TTL_SECONDS),
            }),
          )
        }),
      )
  }),
)

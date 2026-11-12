import { hostname } from "node:os"
import { Effect } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { ServerIdentity } from "@opencode/core/server-identity"
import { ForbiddenError, UnauthorizedError } from "@opencode/protocol/errors"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { ServerInfo } from "../server-info"
import { ServerPairing } from "../pairing"
import { RemoteAccess } from "../remote-access"

export const ServerHandler = HttpApiBuilder.group(Api, "server.server", (handlers) =>
  Effect.gen(function* () {
    const pairing = yield* ServerPairing.Service
    const auth = yield* ServerAuth.Config
    const identity = yield* ServerIdentity.Service
    const denied = yield* RemoteAccess.make
    const allowed = Effect.gen(function* () {
      const message = yield* denied
      if (message !== undefined) return yield* new ForbiddenError({ message })
    })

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
            capabilities: {
              persistentPty: PersistentPty.available,
              auth: {
                // What the sign-in screen may offer: local accounts, the shared password, or nothing.
                methods: auth.local ? ["local"] : ServerAuth.required(auth) ? ["password"] : [],
              },
            },
          }
        }),
      )
      .handle("server.pair", () => allowed.pipe(Effect.andThen(pairing.issue())))
      .handle(
        "server.connect",
        Effect.fnUntraced(function* (ctx) {
          yield* allowed
          const request = yield* HttpServerRequest.HttpServerRequest
          // Browser navigations ask for HTML: redirect to the web app with the pairing code in the URL fragment
          // without consuming the code or setting any cookie. Rune Web redeems it via GET /auth/connect/:code with
          // Accept: application/json and stores the token explicitly.
          const browser = request.headers.accept?.includes("text/html") === true
          if (browser) {
            return HttpServerResponse.redirect(`/#pair=${encodeURIComponent(ctx.params.code)}`).pipe(
              HttpServerResponse.setHeader("cache-control", "no-store"),
            )
          }
          const token = !(yield* pairing.consume(ctx.params.code))
            ? undefined
            : auth.local
              ? // Pairing proves access to the machine, not who is behind it: no user binds to the session.
                (yield* identity.issue({
                  method: "pairing",
                  expiresAt: new Date(Date.now() + ServerAuth.SESSION_TTL_SECONDS * 1000),
                })).token
              : ServerAuth.issueSession(auth)
          if (token === undefined) {
            return yield* new UnauthorizedError({ message: "Pairing link expired or already used" })
          }
          return { token }
        }),
      )
  }),
)

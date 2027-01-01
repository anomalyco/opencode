import { hostname } from "node:os"
import { Devices } from "@opencode/core/device"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { ForbiddenError, UnauthorizedError } from "@opencode/protocol/errors"
import { Effect } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { ServerPairing } from "../pairing"
import { RemoteAccess } from "../remote-access"
import { ServerInfo } from "../server-info"
import { DeviceP2p, devicesEnabled } from "./device"

export const ServerHandler = HttpApiBuilder.group(Api, "server.server", (handlers) =>
  Effect.gen(function* () {
    const pairing = yield* ServerPairing.Service
    const devices = yield* Devices.Service
    const deviceP2p = yield* DeviceP2p.Service
    const devicesFlag = yield* devicesEnabled
    const auth = yield* ServerAuth.Config
    const denied = yield* RemoteAccess.make
    const allowed = Effect.gen(function* () {
      const message = yield* denied
      if (message !== undefined) return yield* new ForbiddenError({ message })
    })

    return handlers
      .handle("server.info", () =>
        Effect.gen(function* () {
          const info = yield* ServerInfo.Service
          const isDevicesOn = yield* devicesFlag
          if (!isDevicesOn) {
            return {
              version: info.app.version ?? "unknown",
              pid: process.pid ?? 0,
              hostname: hostname() || undefined,
              urls: info.urls(),
              paths: info.paths,
              capabilities: { persistentPty: PersistentPty.available },
            }
          }
          const relays = [...deviceP2p.relays()]
          return {
            version: info.app.version ?? "unknown",
            pid: process.pid ?? 0,
            hostname: hostname() || undefined,
            urls: info.urls(),
            paths: info.paths,
            capabilities: {
              persistentPty: PersistentPty.available,
              devices: {
                management: true,
                p2pPairing: deviceP2p.isAvailable() && (yield* denied) === undefined,
                relays,
              },
            },
            relays,
          }
        }),
      )
      .handle("server.pair", () =>
        Effect.gen(function* () {
          yield* allowed
          if (!(yield* devicesFlag)) {
            return yield* pairing.issue()
          }
          let hook: ServerPairing.PublishHook = {}
          const issued = yield* pairing.issueWords({
            publishHook: {
              onUsed: (dev, ctx) => hook.onUsed?.(dev, ctx),
              onClose: (reason, ctx) => hook.onClose?.(reason, ctx),
            },
          })
          if (deviceP2p.isAvailable()) {
            hook = yield* deviceP2p.registerPairing({
              id: issued.id,
              code: issued.code,
              workerOnly: false,
              waitForPublish: false,
            })
          }
          return {
            id: issued.id,
            code: issued.code,
            expires_in: issued.expires_in,
            words: true,
          }
        }),
      )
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
            const normalized = pairing.normalizeCodeForRedirect(ctx.params.code)
            return HttpServerResponse.redirect(`/#pair=${encodeURIComponent(normalized)}`).pipe(
              HttpServerResponse.setHeader("cache-control", "no-store"),
            )
          }
          if (yield* devicesFlag) {
            const consumed = yield* pairing.consumeHttp(ctx.params.code)
            if (!consumed.ok) {
              return yield* new UnauthorizedError({ message: "Pairing link expired or already used" })
            }
            const created = yield* devices.createTokenClient({
              name: ctx.query.name,
              userAgent: request.headers["user-agent"],
            })
            yield* pairing.setPairedDevice(consumed.id, {
              id: created.device.id,
              ...(created.device.name !== null ? { name: created.device.name } : {}),
              role: created.device.role,
            })
            return { token: created.token }
          }
          const token = (yield* pairing.consume(ctx.params.code)) ? ServerAuth.issueSession(auth) : undefined
          if (token === undefined) {
            return yield* new UnauthorizedError({ message: "Pairing link expired or already used" })
          }
          return { token }
        }),
      )
  }),
)
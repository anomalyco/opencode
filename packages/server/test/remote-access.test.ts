import { expect } from "bun:test"
import { Context, Effect, Layer, Option } from "effect"
import { HttpEffect, HttpRouter, HttpServer, HttpServerRequest } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerAuth } from "../src/auth"
import { ServerProcess } from "../src/process"
import { createRoutes } from "../src/routes"

const deny = JSON.stringify({ policies: [{ action: "experimental.server.pair", resource: "*", effect: "deny" }] })
const message = "Blocked by configuration policy: remote access is turned off"
const password = `Basic ${btoa("opencode:secret")}`
const token = ServerAuth.issueSession({ password: Option.some("secret"), username: "opencode" })
const session = `Basic ${btoa(`opencode:${token}`)}`
const cookie = `${ServerAuth.sessionCookieName("127.0.0.1:4096")}=${token}`

const routes = Effect.fnUntraced(function* (content: string) {
  const tmp = yield* tmpdirScoped("opencode-remote-access-")
  const context = yield* Layer.build(
    createRoutes({
      password: "secret",
      database: { path: ":memory:" },
      models: { fetch: false },
      fs: { filewatcher: false },
      config: { directory: tmp.path, project: false, content },
    }).pipe(Layer.provide(HttpServer.layerServices)),
  )
  // Served from a socket, as the process serves it, so the request has a peer address.
  const handler = (peer: string) =>
    Context.get(context, HttpRouter.HttpRouter)
      .asHttpEffect()
      .pipe(
        Effect.updateService(HttpServerRequest.HttpServerRequest, (request) =>
          request.modify({ remoteAddress: Option.some(peer) }),
        ),
        HttpEffect.toWebHandlerWith(context),
      )
  return (path: string, init: { method?: string; authorization?: string; cookie?: string; peer?: string } = {}) =>
    Effect.promise(async () => {
      const response = await handler(init.peer ?? "127.0.0.1")(
        new Request(new URL(path, "http://127.0.0.1:4096"), {
          method: init.method,
          headers: {
            host: "127.0.0.1:4096",
            ...(init.authorization ? { authorization: init.authorization } : {}),
            ...(init.cookie ? { cookie: init.cookie } : {}),
          },
        }),
      )
      return { status: response.status, body: await response.json() }
    })
})

it.live("experimental.server.pair deny refuses pairing, paired devices and other machines", () =>
  Effect.gen(function* () {
    const request = yield* routes(deny)
    const forbidden = { status: 403, body: { _tag: "ForbiddenError", message } }

    expect(yield* request("/api/pair", { method: "POST", authorization: password })).toMatchObject(forbidden)
    expect(yield* request("/auth/connect/code")).toMatchObject(forbidden)
    expect(yield* request("/auth/connect/code", { method: "POST" })).toMatchObject(forbidden)
    expect(yield* request("/api/info", { authorization: session })).toMatchObject(forbidden)
    expect(yield* request("/api/info", { cookie })).toMatchObject(forbidden)
    expect(yield* request("/api/info", { authorization: password, peer: "192.168.1.20" })).toMatchObject(forbidden)
    // Clients on the same machine sign in with the password.
    expect((yield* request("/api/info", { authorization: password })).status).toBe(200)
    expect((yield* request("/api/info", { authorization: password, peer: "::ffff:127.0.0.1" })).status).toBe(200)
    // The password wins over a pairing cookie left in the same browser.
    expect((yield* request("/api/info", { authorization: password, cookie })).status).toBe(200)
  }),
)

it.live("remote access works without the policy", () =>
  Effect.gen(function* () {
    const request = yield* routes("{}")

    expect((yield* request("/api/pair", { method: "POST", authorization: password })).status).toBe(200)
    expect((yield* request("/api/info", { authorization: session })).status).toBe(200)
    expect((yield* request("/api/info", { authorization: password, peer: "192.168.1.20" })).status).toBe(200)
  }),
)

it.live("the server process reports the policy so the CLI skips the remote access tunnel", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped("opencode-remote-access-")
    const server = yield* ServerProcess.start<never, never>({
      hostname: "127.0.0.1",
      port: 0,
      password: "secret",
      database: { path: ":memory:" },
      models: { fetch: false },
      fs: { filewatcher: false },
      config: { directory: tmp.path, project: false, content: deny },
    })
    expect(yield* server.remoteAccessDenied).toBe(message)
  }),
)

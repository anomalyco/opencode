import { expect, test } from "bun:test"
import { NodeHttpServer } from "@effect/platform-node"
import { ServerAuth } from "@opencode/server/auth"
import {
  Authorization,
  authorizationLayer,
  isAuthorizedRequest,
  markAuthorizedRequest,
} from "@opencode/server/middleware/authorization"
import { Effect, Layer, Option, Redacted } from "effect"
import { HttpRouter, HttpServerRequest } from "effect/http"
import { HttpApi, HttpApiBuilder, HttpApiEndpoint, HttpApiGroup } from "effect/http-api"

test("accepts only the fixed opencode username", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make("secret") }, config)).toBe(true)
  expect(ServerAuth.authorized({ username: "custom", password: Redacted.make("secret") }, config)).toBe(false)
  expect(ServerAuth.authorizedBasicHeader(`Basic ${btoa("opencode:secret")}`, config)).toBe(true)
  expect(ServerAuth.authorizedBasicHeader(`Basic ${btoa("opencode:wrong")}`, config)).toBe(false)
  expect(ServerAuth.authorizedBasicHeader(`Basic ${btoa("custom:secret")}`, config)).toBe(false)
  expect(ServerAuth.authorizedBasicHeader(`basic ${btoa("opencode:secret")}`, config)).toBe(false)
  expect(ServerAuth.authorizedBasicHeader(`Basic ${btoa("opencode:secret")}`, { ...config, password: Option.none() })).toBe(false)
})

test("session tokens expire, resist tampering, and are revoked by changing the password", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const token = ServerAuth.issueSession(config, now)
  if (!token) throw new Error("Expected a session token")
  expect(ServerAuth.verifySession(token, config, now)).toBe(true)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(token) }, config)).toBe(true)
  expect(ServerAuth.verifySession(token, config, now + ServerAuth.SESSION_TTL_SECONDS * 1000)).toBe(false)
  expect(ServerAuth.verifySession(`${token}x`, config, now)).toBe(false)
  const parts = token.split(".")
  expect(ServerAuth.verifySession(`${Number(parts[0]) + 1}.${parts[1]}`, config, now)).toBe(false)
  expect(ServerAuth.verifySession(token, { ...config, password: Option.some("rotated") }, now)).toBe(false)
  expect(ServerAuth.issueSession({ ...config, password: Option.none() })).toBeUndefined()
})

test("file tickets are scoped to one path, expire, resist tampering, and never pass as sessions", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const path = "gpu:~/clip.mp4"
  const issued = ServerAuth.issueFileTicket(config, path, now)
  if (!issued) throw new Error("Expected a file ticket")
  const { ticket } = issued
  expect(issued.expires).toBe((Math.floor(now / 1000) + ServerAuth.FILE_TICKET_TTL_SECONDS) * 1000)
  expect(ServerAuth.verifyFileTicket(ticket, path, config, now)).toBe(true)
  expect(ServerAuth.verifyFileTicket(ticket, "gpu:~/other.mp4", config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(ticket, path, config, issued.expires)).toBe(false)
  expect(ServerAuth.verifyFileTicket(`${ticket}x`, path, config, now)).toBe(false)
  const parts = ticket.split(".")
  expect(ServerAuth.verifyFileTicket(`${Number(parts[0]) + 1}.${parts[1]}`, path, config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(ticket, path, { ...config, password: Option.some("rotated") }, now)).toBe(false)
  expect(ServerAuth.verifySession(ticket, config, now)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(ticket) }, config)).toBe(false)
  const session = ServerAuth.issueSession(config, now)
  if (!session) throw new Error("Expected a session token")
  expect(ServerAuth.verifyFileTicket(session, path, config, now)).toBe(false)
  expect(ServerAuth.issueFileTicket({ ...config, password: Option.none() }, path)).toBeUndefined()
})

test("empty passwords disable auth consistently and non-canonical expiry strings are rejected", () => {
  const empty = { password: Option.some(""), username: "opencode" }
  expect(ServerAuth.required(empty)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make("") }, empty)).toBe(false)
  expect(ServerAuth.issueSession(empty)).toBeUndefined()
  expect(ServerAuth.verifySession("1.abc", empty)).toBe(false)
  expect(ServerAuth.issueFileTicket(empty, "gpu:~/a.png")).toBeUndefined()
  expect(ServerAuth.verifyFileTicket("1.abc", "gpu:~/a.png", empty)).toBe(false)

  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const session = ServerAuth.issueSession(config, now)
  const file = ServerAuth.issueFileTicket(config, "gpu:~/a.png", now)
  if (!session || !file) throw new Error("Expected tokens")
  const [sessionExp, sessionMac] = session.split(".")
  const [fileExp, fileMac] = file.ticket.split(".")
  expect(ServerAuth.verifySession(` ${sessionExp}.${sessionMac}`, config, now)).toBe(false)
  expect(ServerAuth.verifySession(`+${sessionExp}.${sessionMac}`, config, now)).toBe(false)
  expect(ServerAuth.verifySession(`0x${Number(sessionExp).toString(16)}.${sessionMac}`, config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(` ${fileExp}.${fileMac}`, "gpu:~/a.png", config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(`+${fileExp}.${fileMac}`, "gpu:~/a.png", config, now)).toBe(false)
})

test("verified request mark is bound to the verified username and password", async () => {
  const api = HttpApi.make("test").add(
    HttpApiGroup.make("test").add(HttpApiEndpoint.get("info", "/api/info")).middleware(Authorization),
  )
  const handlers = HttpApiBuilder.group(api, "test", (group) => group.handle("info", () => Effect.void))
  const run = (request: HttpServerRequest.HttpServerRequest, config: ServerAuth.Info) =>
    Effect.gen(function* () {
      const router = yield* HttpRouter.HttpRouter
      return yield* router.asHttpEffect()
    }).pipe(
      Effect.provide(
        HttpApiBuilder.layer(api).pipe(
          Layer.provide(handlers),
          Layer.provide(authorizationLayer),
          Layer.provide(Layer.succeed(ServerAuth.Config, config)),
          Layer.provide(NodeHttpServer.layerHttpServices),
          Layer.provideMerge(HttpRouter.layer),
        ),
      ),
      Effect.provideService(HttpServerRequest.HttpServerRequest, request),
      Effect.scoped,
      Effect.runPromise,
    )

  const configA = { password: Option.some("secret"), username: "opencode" }
  const sameCredentials = { password: Option.some("secret"), username: "opencode" }
  const differentPassword = { password: Option.some("rotated"), username: "opencode" }
  const differentUsername = { password: Option.some("secret"), username: "other" }

  const marked = HttpServerRequest.fromWeb(new Request("http://localhost/api/info"))
  markAuthorizedRequest(marked, configA)

  expect((await run(marked, sameCredentials)).status).toBe(204)
  expect((await run(marked, differentPassword)).status).toBe(401)
  expect((await run(marked, differentUsername)).status).toBe(401)

  const mutable: { password: Option.Option<string>; username: string } = {
    password: Option.some("initial"),
    username: "opencode",
  }
  const rotated = HttpServerRequest.fromWeb(new Request("http://localhost/api/info"))
  markAuthorizedRequest(rotated, mutable)
  expect((await run(rotated, mutable)).status).toBe(204)
  mutable.password = Option.some("next")
  expect((await run(rotated, mutable)).status).toBe(401)

  const unmarked = HttpServerRequest.fromWeb(new Request("http://localhost/api/info"))
  markAuthorizedRequest(unmarked, { password: Option.none(), username: "opencode" })
  expect((await run(unmarked, configA)).status).toBe(401)

  expect(ServerAuth.fingerprint({ password: Option.some("c"), username: "a:b" })).not.toBe(
    ServerAuth.fingerprint({ password: Option.some("b:c"), username: "a" }),
  )
  expect(ServerAuth.fingerprint({ password: Option.none(), username: "opencode" })).toBeUndefined()
  expect(ServerAuth.fingerprint({ password: Option.some(""), username: "opencode" })).toBeUndefined()
})

test("isAuthorizedRequest preserves percent-encoded auth_token query parameter names", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const valid = btoa("opencode:secret")
  const wrong = btoa("opencode:wrong")
  const basic = { authorization: `Basic ${valid}` }

  expect(isAuthorizedRequest(HttpServerRequest.fromWeb(new Request(`http://localhost/api/info?%61uth_token=${valid}`)), config)).toBe(true)
  expect(isAuthorizedRequest(HttpServerRequest.fromWeb(new Request(`http://localhost/api/info?auth%5ftoken=${valid}`)), config)).toBe(true)
  expect(
    isAuthorizedRequest(
      HttpServerRequest.fromWeb(new Request(`http://localhost/api/info?%61uth_token=${wrong}`, { headers: basic })),
      config,
    ),
  ).toBe(false)
  expect(
    isAuthorizedRequest(
      HttpServerRequest.fromWeb(new Request("http://localhost/api/info?other=%20", { headers: basic })),
      config,
    ),
  ).toBe(true)
  expect(
    isAuthorizedRequest(
      HttpServerRequest.fromWeb(new Request("http://localhost/api/info?%61uth_token=", { headers: basic })),
      config,
    ),
  ).toBe(true)
})

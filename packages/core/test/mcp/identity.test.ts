import { describe, expect } from "bun:test"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Effect, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { DIRECTORIES, remote, until, world } from "./harness"

const it = testEffect(Layer.empty)
const flags = "mcp_skills,identities"
const token = (value: string) => [process.execPath, "-e", `process.stdout.write(${JSON.stringify(value)})`]

// Nobody is signed in, and every registration is recorded.
const integration = (registered: string[]) =>
  Layer.mock(Integration.Service, {
    revision: () => 0,
    transform: (callback) =>
      Effect.sync(() => {
        callback({
          list: () => [],
          get: () => undefined,
          update: (id) => void registered.push(id),
          remove: () => {},
          method: { list: () => [], update: () => {}, remove: () => {} },
        })
        return { dispose: Effect.void }
      }),
    connection: {
      active: () => Effect.undefined,
      resolve: () => Effect.die("unused"),
      key: () => Effect.die("unused"),
      external: () => Effect.die("unused"),
      activate: () => Effect.die("unused"),
      remove: () => Effect.die("unused"),
      status: () => Effect.die("unused"),
    },
    oauth: {
      connect: () => Effect.die("unused"),
      status: () => Effect.die("unused"),
      complete: () => Effect.die("unused"),
      cancel: () => Effect.die("unused"),
    },
    command: {
      connect: () => Effect.die("unused"),
      status: () => Effect.die("unused"),
      cancel: () => Effect.die("unused"),
    },
  })

describe("MCP identities", () => {
  it.live("sends a remote server its identity's token instead of signing in to the server itself", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const seen: Array<string | null> = []
      server.intercept((request) => {
        seen.push(request.headers.get("authorization"))
        return request.headers.get("authorization") === "Bearer t1" ? undefined : new Response(null, { status: 401 })
      })
      const registered: string[] = []
      const place = yield* (yield* world).open({
        flags,
        integration: integration(registered),
        identities: { vault: { type: "command", name: "Vault", command: token("t1") } },
        servers: { jira: remote(server.url, { oauth: undefined, identity: "vault" }) },
      })

      expect(yield* place.settled("jira")).toEqual({ status: "connected" })
      expect(seen.length).toBeGreaterThan(0)
      expect(seen.every((value) => value === "Bearer t1")).toBe(true)
      // The server registers no OAuth integration of its own and points clients at the identity's.
      expect(registered).toEqual([])
      expect((yield* place.mcp.servers()).find((item) => item.name === "jira")?.integrationID).toBe(
        Identity.integrationID("vault"),
      )
    }),
  )

  it.live("asks to sign in to the identity when it has no token", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const seen: Array<string | null> = []
      server.intercept((request) => {
        seen.push(request.headers.get("authorization"))
        return undefined
      })
      const place = yield* (yield* world).open({
        flags,
        integration: integration([]),
        identities: {
          acme: { type: "oidc", name: "Acme SSO", issuer: "https://sso.acme.test", client_id: "opencode" },
        },
        servers: { jira: remote(server.url, { oauth: undefined, identity: "acme" }) },
      })

      expect(yield* place.settled("jira")).toEqual({
        status: "needs_auth",
        error: expect.stringContaining("Sign in to Acme SSO in /connect."),
      })
      expect(seen).toEqual([])
    }),
  )

  it.live("signs in to the server itself while the identities flag is off", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const registered: string[] = []
      const place = yield* (yield* world).open({
        integration: integration(registered),
        identities: { vault: { type: "command", name: "Vault", command: token("t1") } },
        servers: { jira: remote(server.url, { oauth: undefined, identity: "vault" }) },
      })

      expect(yield* place.settled("jira")).toEqual({ status: "connected" })
      expect(registered).toHaveLength(1)
      expect(registered[0]).toStartWith("mcp_")
    }),
  )

  it.live("connects each Location with its own identity, never through a shared connection", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const seen = new Set<string | null>()
      server.intercept((request) => {
        const authorization = request.headers.get("authorization")
        seen.add(authorization)
        return authorization === "Bearer t1" || authorization === "Bearer t2"
          ? undefined
          : new Response(null, { status: 401 })
      })
      const places = yield* world
      const open = (directory: string, value: string) =>
        places.open({
          directory,
          flags,
          integration: integration([]),
          // The same identity name stands for a different account in each Location.
          identities: { vault: { type: "command", name: "Vault", command: token(value) } },
          servers: { jira: remote(server.url, { oauth: undefined, identity: "vault", pool: true }) },
        })
      const a = yield* open(DIRECTORIES[0], "t1")
      const b = yield* open(DIRECTORIES[1], "t2")
      expect(yield* a.settled("jira")).toEqual({ status: "connected" })
      expect(yield* b.settled("jira")).toEqual({ status: "connected" })
      expect(seen).toEqual(new Set(["Bearer t1", "Bearer t2"]))
      expect(server.seen.initializations + server.seen.discovers).toBeGreaterThanOrEqual(2)
    }),
  )

  it.live("keeps no tool listing for a server that uses an identity", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      server.intercept((request) =>
        request.headers.get("authorization") === "Bearer t1" ? undefined : new Response(null, { status: 401 }),
      )
      const places = yield* world
      const configuration = (command: ReadonlyArray<string>) => ({
        flags,
        integration: integration([]),
        identities: { vault: { type: "command", name: "Vault", command } },
        servers: { jira: remote(server.url, { oauth: undefined, identity: "vault" }) },
      })
      const first = yield* places.open(configuration(token("t1")))
      expect(yield* first.settled("jira")).toEqual({ status: "connected" })
      expect((yield* first.mcp.tools()).length).toBeGreaterThan(0)
      yield* first.close

      // The next Location's identity has no token: it must not see the first account's tools meanwhile.
      const next = yield* places.open(configuration([process.execPath, "-e", "process.exit(1)"]))
      expect((yield* next.mcp.tools()).length).toBe(0)
      expect(yield* next.settled("jira")).toMatchObject({ status: "failed" })
      expect((yield* next.mcp.tools()).length).toBe(0)
    }),
  )

  it.live("switches a server's sign-in when the identities flag turns off and on again", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      server.intercept((request) =>
        request.headers.get("authorization") === "Bearer t1" ? undefined : new Response(null, { status: 401 }),
      )
      const registered: string[] = []
      const configuration = (identities: boolean) => ({
        experimental: { identities },
        identities: { vault: { type: "command", name: "Vault", command: token("t1") } },
        servers: { jira: remote(server.url, { oauth: undefined, identity: "vault" }) },
      })
      const place = yield* (yield* world).open({ ...configuration(true), integration: integration(registered) })
      const server_ = () => place.mcp.servers().pipe(Effect.map((list) => list.find((item) => item.name === "jira")))
      expect(yield* place.settled("jira")).toEqual({ status: "connected" })
      expect((yield* server_())?.integrationID).toBe(Identity.integrationID("vault"))
      expect(registered).toEqual([])

      // Off: the server signs in with its own OAuth, which nobody has done.
      yield* place.configure(configuration(false))
      const own = yield* until("the server's own sign-in", server_(), (item) => item?.status.status === "needs_auth")
      expect(own?.integrationID).toStartWith("mcp_")
      expect(registered).toHaveLength(1)

      // On again: back to the identity's token.
      yield* place.configure(configuration(true))
      const back = yield* until("the identity's sign-in", server_(), (item) => item?.status.status === "connected")
      expect(back?.integrationID).toBe(Identity.integrationID("vault"))
    }),
  )
})

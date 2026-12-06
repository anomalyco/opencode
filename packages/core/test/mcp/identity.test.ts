import { describe, expect } from "bun:test"
import { Integration } from "@opencode/core/integration"
import { Effect, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { remote, world } from "./harness"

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
        Integration.ID.make("vault"),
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
})

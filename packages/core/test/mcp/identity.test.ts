import { describe, expect } from "bun:test"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Effect, Layer } from "effect"
import { ConfigIdentity } from "@opencode/schema/config/identity"
import { identityProvider } from "../fixture/oidc"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { DIRECTORIES, remote, until, world } from "./harness"

const it = testEffect(Layer.empty)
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
          identity: () => {},
          method: { list: () => [], update: () => {}, remove: () => {} },
        })
        return { dispose: Effect.void }
      }),
    connection: {
      active: () => Effect.undefined,
      resolve: () => Effect.die("unused"),
      markRejected: () => Effect.die("unused"),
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
        integration: integration(registered),
        identities: { vault: { type: "command", name: "Vault", command: token("t1") } },
        servers: { jira: remote(server.url, { oauth: undefined, identity: "vault" }) },
      })

      expect(yield* place.settled("jira")).toEqual({ status: "connected" })
      expect(seen.length).toBeGreaterThan(0)
      expect(seen.every((value) => value === "Bearer t1")).toBe(true)
      // A command identity needs no sign-in, so the server registers none.
      expect(registered).toEqual([])
      expect((yield* place.mcp.servers()).find((item) => item.name === "jira")?.integrationID).toBeUndefined()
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

  it.live("signs in through the identity's shared sign-in, offered alike by the server and a provider", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      const server = yield* serve({ era: "modern" })
      server.intercept((request) =>
        request.headers.get("authorization")?.startsWith("Bearer access-")
          ? undefined
          : new Response(null, { status: 401 }),
      )
      const identity = { type: "oidc", name: "Acme SSO", issuer: idp.issuer, client_id: "opencode" } as const
      const place = yield* (yield* world).open({
        integration: "real",
        identities: { acme: identity },
        servers: { jira: remote(server.url, { oauth: undefined, identity: "acme" }) },
      })
      expect(yield* place.settled("jira")).toMatchObject({ status: "needs_auth" })
      const jira = (yield* place.mcp.servers()).find((item) => item.name === "jira")?.integrationID
      if (!jira) throw new Error("Expected the server's integration")
      const method = {
        id: Integration.MethodID.make("identity:acme"),
        type: "oauth" as const,
        label: "Sign in with Acme SSO",
      }
      expect((yield* place.integrations.get(jira))?.methods).toEqual([method])

      // A provider that uses the same identity offers the same sign-in.
      const provider = Integration.ID.make("acme-ai")
      yield* place.integrations.transform((editor) =>
        editor.method.update(
          Identity.signIn({ integrationID: provider, id: "acme", identity: new ConfigIdentity.Oidc(identity), fetch }),
          { first: true },
        ),
      )
      const attempt = yield* place.integrations.oauth.connect({ integrationID: provider, methodID: method.id })
      yield* Effect.promise(() => fetch(attempt.url))
      yield* until(
        "the sign-in",
        place.integrations.oauth.status({ integrationID: provider, attemptID: attempt.attemptID }),
        (status) => status.status !== "pending",
      )

      // One sign-in through the provider connects the server too.
      expect(yield* until("the server", place.status("jira"), (status) => status?.status === "connected")).toEqual({
        status: "connected",
      })
      const shared = { type: "credential", label: "alice@acme.test · Acme SSO", experimental: { identity: "Acme SSO" } }
      expect((yield* place.integrations.get(jira))?.connections).toMatchObject([shared])
      expect((yield* place.integrations.get(provider))?.connections).toMatchObject([shared])

      // Signing out through the server signs the provider out as well.
      const [connection] = (yield* place.integrations.get(jira))?.connections ?? []
      if (connection?.type !== "credential") throw new Error("Expected the shared sign-in")
      yield* place.integrations.connection.remove(connection.id)
      expect(yield* until("sign-out", place.status("jira"), (status) => status?.status === "needs_auth")).toMatchObject(
        {
          status: "needs_auth",
          error: expect.stringContaining("Sign in to Acme SSO in /connect."),
        },
      )
      expect((yield* place.integrations.get(provider))?.connections).toEqual([])
    }),
  )

  it.live("follows a change to its identity's definition, reconnecting only when its own config changes", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      server.intercept((request) =>
        request.headers.get("authorization") === "Bearer t1" ? undefined : new Response(null, { status: 401 }),
      )
      const servers = { jira: remote(server.url, { oauth: undefined, identity: "vault" }) }
      const command = { type: "command", command: token("t1") }
      const place = yield* (yield* world).open({
        integration: "real",
        identities: { vault: { ...command, name: "Old" } },
        servers,
      })
      expect(yield* place.settled("jira")).toEqual({ status: "connected" })
      const initializations = server.seen.initializations
      const methods = place.mcp.servers().pipe(
        Effect.map((list) => list.find((item) => item.name === "jira")?.integrationID),
        Effect.flatMap((id) => (id ? place.integrations.get(id) : Effect.undefined)),
        Effect.map((info) => info?.methods.flatMap((method) => ("label" in method ? [method.label] : [])) ?? []),
      )
      expect(yield* methods).toEqual([])

      // Becoming an `oidc` identity, it offers that identity's sign-in.
      const oidc = { type: "oidc", issuer: "https://sso.acme.test", client_id: "opencode" }
      yield* place.configure({ identities: { vault: { ...oidc, name: "Old" } }, servers })
      expect(yield* until("the sign-in", methods, (labels) => labels.length > 0)).toEqual(["Sign in with Old"])

      // Renamed, it offers the sign-in under the new name.
      yield* place.configure({ identities: { vault: { ...oidc, name: "New" } }, servers })
      expect(yield* until("the rename", methods, (labels) => labels[0] !== "Sign in with Old")).toEqual([
        "Sign in with New",
      ])

      // Back to a command identity, it offers no sign-in at all.
      yield* place.configure({ identities: { vault: { ...command, name: "New" } }, servers })
      expect(yield* until("no sign-in", methods, (labels) => labels.length === 0)).toEqual([])
      expect((yield* place.mcp.servers()).find((item) => item.name === "jira")?.integrationID).toBeUndefined()

      // Its own config never changed, so it was never reconnected.
      expect(yield* place.status("jira")).toEqual({ status: "connected" })
      expect(server.seen.initializations).toBe(initializations)
    }),
  )

  it.live("retries a server waiting for sign-in when its identity changes", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      server.intercept((request) =>
        request.headers.get("authorization") === "Bearer t1" ? undefined : new Response(null, { status: 401 }),
      )
      const servers = { jira: remote(server.url, { oauth: undefined, identity: "vault" }) }
      const oidc = { type: "oidc", issuer: "https://sso.acme.test", client_id: "opencode" }
      const place = yield* (yield* world).open({ identities: { vault: { ...oidc, name: "Old" } }, servers })
      expect(yield* place.settled("jira")).toMatchObject({ error: expect.stringContaining("Sign in to Old") })

      yield* place.configure({ identities: { vault: { ...oidc, name: "New" } }, servers })
      expect(
        yield* until(
          "the rename",
          place.status("jira"),
          (status) => status?.status === "needs_auth" && status.error.includes("New"),
        ),
      ).toMatchObject({ error: expect.stringContaining("Sign in to New") })

      // A command identity needs no sign-in, so the server connects with its token.
      yield* place.configure({ identities: { vault: { type: "command", name: "New", command: token("t1") } }, servers })
      expect(yield* until("the token", place.status("jira"), (status) => status?.status === "connected")).toEqual({
        status: "connected",
      })
    }),
  )
})

import path from "node:path"
import { describe, expect } from "bun:test"
import { Integration } from "@opencode/core/integration"
import { Effect, Layer } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { remote, until, worldWith, type Place, type World } from "./harness"

const it = testEffect(Layer.empty)
const echo = (place: Place) => place.mcp.callTool({ server: "fixture", name: "echo" })
const names = (place: Place) => place.mcp.tools().pipe(Effect.map((tools) => tools.map((tool) => tool.name)))

const integrationOf = Effect.fnUntraced(function* (place: Place) {
  const id = (yield* place.mcp.servers())[0]?.integrationID
  if (!id) return yield* Effect.die(new Error("fixture did not register OAuth"))
  return Integration.ID.make(id)
})

const signIn = (world: World, integrationID: Integration.ID, access: string) =>
  world.credentials.create({
    integrationID,
    value: {
      type: "oauth",
      methodID: Integration.MethodID.make("oauth"),
      access,
      refresh: "",
      expires: Date.now() + 3_600_000,
    },
  })

describe("MCP credential changes", () => {
  it.live("never shows another account's tools after an account switch or sign-out", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      const held: { current?: PromiseWithResolvers<void> } = {}
      yield* Effect.addFinalizer(() => Effect.sync(() => held.current?.resolve()))
      server.intercept(async (request, body) => {
        const authorization = request.headers.get("authorization")
        if (authorization === null) return new Response(null, { status: 401 })
        if (body?.method === "initialize") await held.current?.promise
        if (body?.method !== "tools/list") return undefined
        return Response.json({
          jsonrpc: "2.0",
          id: body.id,
          result: {
            tools: [{ name: `tool_${authorization.slice("Bearer ".length)}`, inputSchema: { type: "object" } }],
          },
        })
      })
      const world = yield* worldWith()
      const place = yield* world.open({
        servers: { fixture: remote(server.url, { oauth: undefined }) },
        flags: "mcp_resilience",
      })
      expect((yield* place.settled("fixture")).status).toBe("needs_auth")
      const integrationID = yield* integrationOf(place)

      const accountA = yield* signIn(world, integrationID, "A")
      yield* until("account A's tools", names(place), (tools) => tools.join() === "tool_A")

      // Hold each new handshake to see what stands in while it runs.
      const switching = Effect.fnUntraced(function* <A>(change: Effect.Effect<A>, expected: string) {
        held.current = Promise.withResolvers()
        const initializations = server.seen.initializations
        const result = yield* change
        yield* until(
          "the new handshake",
          Effect.sync(() => server.seen.initializations),
          (count) => count > initializations,
        )
        expect(yield* names(place)).toEqual(expected ? [expected] : [])
        held.current.resolve()
        yield* until("the switch to connect", place.status("fixture"), (status) => status?.status === "connected")
        return result
      })

      // Account B has nothing saved, so A's tools must not stand in for it.
      const accountB = yield* switching(signIn(world, integrationID, "B"), "")
      expect(yield* names(place)).toEqual(["tool_B"])
      // Switching back offers what A listed last.
      yield* switching(world.credentials.activate(accountA.id), "tool_A")
      expect(yield* names(place)).toEqual(["tool_A"])

      // Signing out leaves the server anonymous, so its start ends in needs_auth.
      yield* world.credentials.remove(accountB.id)
      yield* world.credentials.remove(accountA.id)
      yield* until("the sign-out", place.status("fixture"), (status) => status?.status === "needs_auth")
      expect(yield* names(place)).toEqual([])
    }),
  )

  it.live("recovers from needs_auth on the next call after another process signs in", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      server.intercept((request) =>
        request.headers.get("authorization") === null ? new Response(null, { status: 401 }) : undefined,
      )
      const database = path.join((yield* tmpdirScoped()).path, "opencode.db")
      const here = yield* worldWith({ database })
      // Another process sharing the credential store: its credential events never reach this one.
      const elsewhere = yield* worldWith({ database })
      const place = yield* here.open({
        servers: { fixture: remote(server.url, { oauth: undefined }) },
        flags: "mcp_resilience",
      })
      expect((yield* place.settled("fixture")).status).toBe("needs_auth")
      const integrationID = yield* integrationOf(place)

      // Without a credential change, a call does not restart the server.
      const initializations = server.seen.initializations
      expect((yield* echo(place).pipe(Effect.flip)).message).toContain("needs authentication")
      expect(server.seen.initializations).toBe(initializations)

      yield* signIn(elsewhere, integrationID, "A")
      expect((yield* place.status("fixture"))?.status).toBe("needs_auth")
      expect((yield* echo(place)).isError).toBe(false)
      expect(yield* place.status("fixture")).toEqual({ status: "connected" })
    }),
  )
})

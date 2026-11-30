import { describe, expect } from "bun:test"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { Deferred, Effect, Fiber, Layer } from "effect"
import { TestClock } from "effect/testing"
import { fakeStdio } from "./fixture/fake-stdio"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { remote, until, world, type Place } from "./harness"

const it = testEffect(Layer.empty)
const config = new ConfigMCP.Local({ type: "local", command: ["fake-mcp"], protocol: "legacy" })

const open = (fake: ReturnType<typeof fakeStdio>, flags = "mcp_resilience") =>
  world.pipe(
    Effect.flatMap((world) => world.open({ servers: { fixture: config }, environment: fake.environment, flags })),
  )
const echo = (place: Place) => place.mcp.callTool({ server: "fixture", name: "echo" })

describe("MCP reconnect", () => {
  it.effect("keeps a dropped server's tools and shares the next call's reconnect", () =>
    Effect.gen(function* () {
      const fake = fakeStdio()
      const place = yield* open(fake)
      yield* place.settled("fixture")
      const tools = yield* place.mcp.tools()

      fake.state.exit(1, "database is locked")
      yield* until("the dropped connection", place.status("fixture"), (status) => status?.status === "failed")
      expect((yield* place.status("fixture"))?.status === "failed").toBe(true)
      expect((yield* place.mcp.tools())[0]).toBe(tools[0])

      yield* TestClock.adjust("1 minute")
      yield* drain
      expect(fake.state.spawns).toBe(1)

      const gate = yield* Deferred.make<void>()
      fake.state.gate = gate
      const calls = yield* Effect.all([echo(place), echo(place)], { concurrency: "unbounded" }).pipe(
        Effect.forkChild({ startImmediately: true }),
      )
      yield* until(
        "one shared reconnect",
        Effect.sync(() => fake.state.spawns),
        (spawns) => spawns === 2,
      )
      yield* Deferred.succeed(gate, undefined)
      expect((yield* Fiber.join(calls)).map((result) => result.isError)).toEqual([false, false])
      expect(fake.state.spawns).toBe(2)
      expect(yield* place.status("fixture")).toEqual({ status: "connected" })
      expect(yield* place.mcp.tools()).toEqual(tools)
    }),
  )

  it.effect("backs off failed reconnects without dropping tools", () =>
    Effect.gen(function* () {
      const fake = fakeStdio()
      const place = yield* open(fake)
      yield* place.settled("fixture")
      const tools = yield* place.mcp.tools()
      fake.state.exit(1)
      yield* until("the dropped connection", place.status("fixture"), (status) => status?.status === "failed")

      fake.state.broken = "missing API key"
      expect((yield* echo(place).pipe(Effect.flip)).message).toContain("missing API key")
      expect(fake.state.spawns).toBe(2)
      expect(yield* place.mcp.tools()).toEqual(tools)

      const message = (yield* echo(place).pipe(Effect.flip)).message
      expect(message).toContain("lost its connection: ")
      expect(message).toContain("It reconnects on the next call; try again shortly.")
      expect(message).not.toContain("/mcps")
      expect(fake.state.spawns).toBe(2)

      yield* TestClock.adjust("999 millis")
      yield* echo(place).pipe(Effect.flip)
      expect(fake.state.spawns).toBe(2)
      yield* TestClock.adjust("1 millis")
      yield* echo(place).pipe(Effect.flip)
      expect(fake.state.spawns).toBe(3)
      yield* TestClock.adjust("1999 millis")
      yield* echo(place).pipe(Effect.flip)
      expect(fake.state.spawns).toBe(3)

      fake.state.broken = undefined
      yield* TestClock.adjust("1 millis")
      expect((yield* echo(place)).isError).toBe(false)
      expect(fake.state.spawns).toBe(4)
      expect(yield* place.status("fixture")).toEqual({ status: "connected" })
    }),
  )

  it.effect("drops retained tools on an explicit disconnect but not a manual reconnect", () =>
    Effect.gen(function* () {
      const fake = fakeStdio()
      const place = yield* open(fake)
      yield* place.settled("fixture")
      const tools = yield* place.mcp.tools()

      const gate = yield* Deferred.make<void>()
      fake.state.gate = gate
      const reconnecting = yield* place.mcp.connect("fixture").pipe(Effect.forkChild({ startImmediately: true }))
      yield* until(
        "the manual reconnect",
        Effect.sync(() => fake.state.spawns),
        (spawns) => spawns === 2,
      )
      expect((yield* place.mcp.tools())[0]).toBe(tools[0])
      yield* Deferred.succeed(gate, undefined)
      yield* Fiber.join(reconnecting)
      expect(yield* place.mcp.tools()).toEqual(tools)

      fake.state.exit(1)
      yield* until("the dropped connection", place.status("fixture"), (status) => status?.status === "failed")
      yield* place.mcp.disconnect("fixture")
      expect(yield* place.mcp.tools()).toEqual([])
      expect(yield* place.status("fixture")).toEqual({ status: "disabled" })
      yield* echo(place).pipe(Effect.flip)
      expect(fake.state.spawns).toBe(2)
    }),
  )

  it.effect("drops tools after a process exits when the flag is off", () =>
    Effect.gen(function* () {
      const fake = fakeStdio()
      const place = yield* open(fake, "-mcp_resilience")
      yield* place.settled("fixture")
      fake.state.exit(1)
      yield* until("the failed connection", place.status("fixture"), (status) => status?.status === "failed")
      expect(yield* place.mcp.tools()).toEqual([])
      yield* echo(place).pipe(Effect.flip)
      expect(fake.state.spawns).toBe(1)
    }),
  )

  it.effect("keeps tools through needs_auth and waits for a credential change", () =>
    Effect.gen(function* () {
      const denied = { value: false }
      const server = yield* serve({ era: "legacy" })
      server.intercept((request) => {
        if (!denied.value) return undefined
        if (new URL(request.url).pathname !== "/") return new Response(null, { status: 404 })
        if (request.headers.get("mcp-session-id") === null) return new Response(null, { status: 401 })
        return undefined
      })
      const place = yield* (yield* world).open({
        servers: { fixture: remote(server.url, { oauth: undefined }) },
        flags: "mcp_resilience",
      })
      yield* place.settled("fixture")
      yield* echo(place)
      const tools = yield* place.mcp.tools()

      denied.value = true
      yield* server.restart()
      yield* echo(place).pipe(Effect.flip)
      expect((yield* place.status("fixture"))?.status).toBe("needs_auth")
      expect(yield* place.mcp.tools()).toEqual(tools)

      const initializations = server.seen.initializations
      yield* TestClock.adjust("1 minute")
      expect((yield* echo(place).pipe(Effect.flip)).message).toContain("needs authentication")
      expect(server.seen.initializations).toBe(initializations)
    }),
  )

  it.effect("does not resurrect instructions superseded by skills", () =>
    Effect.gen(function* () {
      const denied = { value: false }
      const server = yield* serve({ era: "legacy", skills: true })
      server.intercept((request) =>
        denied.value && request.headers.get("mcp-session-id") === null
          ? new Response(null, { status: 501 })
          : undefined,
      )
      const place = yield* (yield* world).open({
        servers: { fixture: remote(server.url) },
        flags: "mcp_skills,mcp_resilience",
      })
      yield* place.settled("fixture")
      yield* until("the skills listing", place.skills.list(), (skills) => skills.length > 0)
      expect(yield* place.mcp.instructions()).toEqual([])

      denied.value = true
      yield* server.restart()
      yield* echo(place).pipe(Effect.flip)
      expect((yield* place.status("fixture"))?.status).toBe("failed")
      expect(yield* place.mcp.instructions()).toEqual([])
    }),
  )
})

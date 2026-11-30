import path from "node:path"
import { describe, expect } from "bun:test"
import BunSqlite from "bun:sqlite"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { McpResilience } from "@opencode/core/mcp/resilience"
import { Clock, Deferred, Effect, Layer } from "effect"
import { TestClock } from "effect/testing"
import { tmpdirScoped } from "../fixture/tmpdir"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { fakeStdio } from "./fixture/fake-stdio"
import { DIRECTORIES, until, worldWith, type Place } from "./harness"

const it = testEffect(Layer.empty)
const echo = (place: Place) => place.mcp.callTool({ server: "fixture", name: "echo" })

describe("saved MCP tools", () => {
  it.effect("offers saved tools before connecting, seeds a new directory, and isolates changed configs", () =>
    Effect.gen(function* () {
      const fake = fakeStdio()
      const cache = yield* tmpdirScoped()
      const database = path.join(cache.path, "opencode.db")
      const config = new ConfigMCP.Local({
        type: "local",
        command: ["fake-mcp"],
        protocol: "legacy",
        environment: { TOKEN: "do-not-store" },
      })
      const first = yield* (yield* worldWith({ database })).open({
        servers: { fixture: config },
        environment: fake.environment,
        flags: "mcp_resilience",
      })
      yield* first.settled("fixture")
      const listed = yield* first.mcp.tools()
      yield* first.close

      const gate = yield* Deferred.make<void>()
      yield* Effect.addFinalizer(() => Deferred.succeed(gate, undefined))
      fake.state.gate = gate
      const second = yield* (yield* worldWith({ database })).open({
        directory: DIRECTORIES[1],
        servers: { fixture: config },
        environment: fake.environment,
        flags: "mcp_resilience",
      })
      // The second process has not listed yet: this came from the first process's saved fallback for a new directory.
      expect(yield* second.mcp.tools()).toEqual(listed)
      yield* until(
        "the second spawn",
        Effect.sync(() => fake.state.spawns),
        (spawns) => spawns === 2,
      )

      fake.state.broken = "offline"
      yield* Deferred.succeed(gate, undefined)
      yield* until("the failed start", second.status("fixture"), (status) => status?.status === "failed")
      expect(yield* second.mcp.tools()).toEqual(listed)
      yield* echo(second).pipe(Effect.flip)
      expect(fake.state.spawns).toBe(2)

      fake.state.broken = undefined
      yield* TestClock.adjust("1 second")
      expect((yield* echo(second)).isError).toBe(false)
      expect(fake.state.spawns).toBe(3)

      const sqlite = new BunSqlite(database)
      const rows = sqlite.query("SELECT key, value FROM kv WHERE key LIKE 'mcp/tools/%'").all()
      sqlite.close()
      expect(rows.length).toBeGreaterThanOrEqual(2)
      expect(JSON.stringify(rows)).not.toContain("do-not-store")

      const changed = new ConfigMCP.Local({ ...config, environment: { TOKEN: "different" } })
      const thirdGate = yield* Deferred.make<void>()
      yield* Effect.addFinalizer(() => Deferred.succeed(thirdGate, undefined))
      fake.state.gate = thirdGate
      const third = yield* (yield* worldWith({ database })).open({
        servers: { fixture: changed },
        environment: fake.environment,
        flags: "mcp_resilience",
      })
      yield* drain
      expect(yield* third.mcp.tools()).toEqual([])
      yield* Deferred.succeed(thirdGate, undefined)
      yield* third.settled("fixture")
      expect(yield* third.mcp.tools()).toEqual(listed)
    }),
  )

  it.effect("prunes expired and malformed saved entries", () =>
    Effect.gen(function* () {
      const cache = yield* tmpdirScoped()
      const database = path.join(cache.path, "opencode.db")
      // Bootstrap the schema before inserting rows directly to exercise the next service's pruning pass.
      yield* (yield* worldWith({ database })).open({ servers: {}, flags: "-mcp_resilience" })
      const now = yield* Clock.currentTimeMillis
      const sqlite = new BunSqlite(database)
      const insert = sqlite.query("INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)")
      const saved = (updated: number) =>
        JSON.stringify(McpResilience.encodeSaved({ updated, tools: [], instructions: "saved" }))
      insert.run("mcp/tools/expired", saved(now - McpResilience.SAVED_TTL_MS - 1), now, now)
      insert.run("mcp/tools/recent", saved(now), now, now)
      insert.run("mcp/tools/malformed", JSON.stringify({ nope: true }), now, now)
      insert.run("unrelated", JSON.stringify({ keep: true }), now, now)

      yield* (yield* worldWith({ database })).open({ servers: {}, flags: "mcp_resilience" })
      const keys = () =>
        sqlite
          .query<{ key: string }, []>("SELECT key FROM kv")
          .all()
          .map((row) => row.key)
      yield* until("the pruning", Effect.sync(keys), (current) => !current.includes("mcp/tools/expired"))
      expect(new Set(keys())).toEqual(new Set(["mcp/tools/recent", "unrelated"]))
      sqlite.close()
    }),
  )
})

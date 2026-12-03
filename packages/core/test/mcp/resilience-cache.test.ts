import path from "node:path"
import { describe, expect } from "bun:test"
import BunSqlite from "bun:sqlite"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { Database } from "@opencode/core/database/database"
import { McpResilience } from "@opencode/core/mcp/resilience"
import { McpPool } from "@opencode/core/mcp/pool"
import { Integration } from "@opencode/core/integration"
import { Hash } from "@opencode/util/hash"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { KV } from "@opencode/core/kv"
import { KVTable } from "@opencode/core/kv/sql"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Clock, Context, Deferred, Effect, Fiber, Layer } from "effect"
import { TestClock } from "effect/testing"
import { tmpdirScoped } from "../fixture/tmpdir"
import { drain } from "../lib/clock"
import { TestDatabase } from "../lib/database"
import { testEffect } from "../lib/effect"
import { fakeStdio } from "./fixture/fake-stdio"
import { serve } from "./fixture/http"
import { DIRECTORIES, remote, until, worldWith, type Place } from "./harness"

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

  it.effect("keeps a runtime disconnect across Location eviction without loading saved tools", () =>
    Effect.gen(function* () {
      const fake = fakeStdio()
      const places = yield* worldWith()
      const open = () =>
        places.open({
          servers: { fixture: new ConfigMCP.Local({ type: "local", command: ["fake-mcp"], protocol: "legacy" }) },
          environment: fake.environment,
          flags: "mcp_resilience",
        })
      const first = yield* open()
      yield* first.settled("fixture")
      yield* first.mcp.disconnect("fixture")
      yield* first.close

      const second = yield* open()
      yield* drain
      expect(yield* second.status("fixture")).toEqual({ status: "disabled" })
      expect(yield* second.mcp.tools()).toEqual([])
      expect(fake.state.spawns).toBe(1)

      yield* second.mcp.connect("fixture")
      yield* second.close
      const third = yield* open()
      expect(yield* third.settled("fixture")).toEqual({ status: "connected" })
      expect(fake.state.spawns).toBe(3)

      yield* third.mcp.disconnect("fixture")
      yield* third.mcp.remove("fixture")
      yield* third.mcp.add("fixture", new ConfigMCP.Local({ type: "local", command: ["fake-mcp"], protocol: "legacy" }))
      expect(yield* third.settled("fixture")).toEqual({ status: "connected" })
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
      insert.run(
        "mcp/tools/expired",
        saved(now - McpResilience.SAVED_TTL_MS - 1),
        now - McpResilience.SAVED_TTL_MS - 1,
        now - McpResilience.SAVED_TTL_MS - 1,
      )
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

  it.effect("serializes saves so a later skills change cannot overtake them", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern", skills: true })
      const gate = yield* Deferred.make<void>()
      yield* Effect.addFinalizer(() => Deferred.succeed(gate, undefined))
      const seen: KV.Value[] = []
      const delayed = (real: KV.Interface) =>
        KV.Service.of({
          ...real,
          set: (key, value) => {
            seen.push(value)
            const write = real.set(key, value)
            return seen.length === 1 ? Deferred.await(gate).pipe(Effect.andThen(write)) : write
          },
        })
      const place = yield* (yield* worldWith()).open({
        servers: { fixture: remote(server.url) },
        flags: "mcp_skills,mcp_resilience",
        kv: delayed,
      })

      yield* until(
        "the first save",
        Effect.sync(() => seen.length),
        (length) => length === 1,
      )
      expect(JSON.stringify(seen[0])).toContain("instructions")
      expect(seen.length).toBe(1)
      yield* Deferred.succeed(gate, undefined)
      yield* until(
        "the skills save",
        Effect.sync(() => seen.length),
        (length) => length >= 2,
      )
      expect(JSON.stringify(seen.at(-1))).toContain('"instructions":null')
      yield* place.settled("fixture")
    }),
  )

  it.live("does not delete a fresh save that landed between a prune scan and delete", () =>
    Effect.gen(function* () {
      const context = yield* Layer.build(
        AppNodeBuilder.build(LayerNode.group([KV.node, Database.node]), [TestDatabase.replacement]),
      )
      const kv = Context.get(context, KV.Service)
      const database = Context.get(context, Database.Service)
      const key = "mcp/tools/race"
      const now = Date.now()
      const expired = now - McpResilience.SAVED_TTL_MS - 1
      yield* database.db
        .insert(KVTable)
        .values({
          key,
          value: McpResilience.encodeSaved({ updated: expired, tools: [] }),
          time_created: expired,
          time_updated: expired,
        })
        .run()
        .pipe(Effect.orDie)

      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const gated = Object.create(database.db)
      gated.delete = (table: typeof KVTable) => {
        const query = database.db.delete(table)
        return {
          ...query,
          where: (condition: Parameters<typeof query.where>[0]) => {
            const filtered = query.where(condition)
            return {
              ...filtered,
              run: () =>
                Deferred.succeed(started, undefined).pipe(
                  Effect.andThen(() => Deferred.await(release)),
                  Effect.andThen(() => filtered.run()),
                ),
            }
          },
        }
      }
      const pruning = yield* McpResilience.prune({ db: gated }).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(started)

      const fresh = McpResilience.encodeSaved({ updated: now, tools: [] })
      yield* kv.set(key, fresh)
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(pruning)
      expect(yield* kv.get(key)).toEqual(fresh)
    }),
  )

  it.live("does not save a handshake's tools under a credential switched mid-start", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      const gate = yield* Deferred.make<void>()
      yield* Effect.addFinalizer(() => Deferred.succeed(gate, undefined))
      const started = yield* Deferred.make<void>()
      server.intercept(async (request, body) => {
        if (request.headers.get("authorization") === null) return new Response(null, { status: 401 })
        if (body?.method === "initialize") {
          await Effect.runPromise(Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(gate))))
        }
        if (body?.method !== "tools/list") return undefined
        const name = request.headers.get("authorization") === "Bearer A" ? "tool_a" : "tool_b"
        return Response.json({
          jsonrpc: "2.0",
          id: body.id,
          result: { tools: [{ name, inputSchema: { type: "object", properties: {} } }] },
        })
      })
      const places = yield* worldWith()
      const config = remote(server.url, { oauth: undefined })
      const place = yield* places.open({ servers: { fixture: config }, flags: "mcp_resilience" })
      expect((yield* place.settled("fixture")).status).toBe("needs_auth")
      const integrationID = (yield* place.mcp.servers())[0]?.integrationID
      if (!integrationID) return yield* Effect.die(new Error("fixture did not register OAuth"))
      const signIn = (access: string) =>
        places.credentials.create({
          integrationID: Integration.ID.make(integrationID),
          value: {
            type: "oauth",
            methodID: Integration.MethodID.make("oauth"),
            access,
            refresh: "",
            expires: Date.now() + 3_600_000,
          },
        })

      const accountA = yield* signIn("A")
      yield* Deferred.await(started)
      const accountB = yield* signIn("B")
      yield* Deferred.succeed(gate, undefined)
      yield* until("account B to connect", place.status("fixture"), (status) => status?.status === "connected")

      const savedKey = (credential: string) =>
        McpResilience.SAVED_PREFIX +
        Hash.sha256(
          JSON.stringify([undefined, McpPool.catalogKey({ config, credential, clientInfo: undefined, skills: false })]),
        )
      expect(JSON.stringify(yield* place.kv.get(savedKey(accountA.id)))).toContain("tool_a")
      expect(JSON.stringify(yield* place.kv.get(savedKey(accountB.id)))).toContain("tool_b")
      expect(JSON.stringify(yield* place.kv.get(savedKey(accountB.id)))).not.toContain("tool_a")
    }),
  )

  it.effect("runs saved-tool maintenance only once across Locations", () =>
    Effect.gen(function* () {
      const cache = yield* tmpdirScoped()
      const database = path.join(cache.path, "opencode.db")
      yield* (yield* worldWith({ database })).open({ servers: {}, flags: "-mcp_resilience" })
      const now = yield* Clock.currentTimeMillis
      const sqlite = new BunSqlite(database)
      const expired = now - McpResilience.SAVED_TTL_MS - 1
      const insert = sqlite.query("INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)")
      const seed = () =>
        insert.run(
          "mcp/tools/expired",
          JSON.stringify(McpResilience.encodeSaved({ updated: expired, tools: [] })),
          expired,
          expired,
        )
      seed()
      const places = yield* worldWith({ database })
      yield* places.open({ servers: {}, flags: "mcp_resilience" })
      const keys = () =>
        sqlite
          .query<{ key: string }, []>("SELECT key FROM kv")
          .all()
          .map((row) => row.key)
      yield* until("the first pruning", Effect.sync(keys), (current) => !current.includes("mcp/tools/expired"))

      seed()
      yield* places.open({ servers: {}, flags: "mcp_resilience" })
      yield* drain
      expect(keys()).toContain("mcp/tools/expired")
      sqlite.close()
    }),
  )
})

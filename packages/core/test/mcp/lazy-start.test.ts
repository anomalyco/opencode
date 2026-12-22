import fs from "node:fs/promises"
import path from "node:path"
import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { stdio, until, world, type Place } from "./harness"

const it = testEffect(Layer.empty)

// A Location that starts its servers lazily (the default) versus one that starts them at boot (`eager`). The
// fixture appends its pid to `pids`, so a test can tell a spawned server from one that never started.
const open = (eager: boolean, pids: string) =>
  world.pipe(Effect.flatMap((world) => world.open({ servers: { fixture: stdio({ era: "modern" }, { pids }) }, eager })))

const readPids = (pids: string) => Effect.promise(() => fs.readFile(pids, "utf8").catch(() => ""))
const processes = (pids: string) => readPids(pids).pipe(Effect.map((text) => text.trim().split("\n").filter(Boolean)))
const entry = (place: Place) => until("the server entry", place.mcp.servers(), (list) => list.length === 1)

describe("MCP lazy start", () => {
  it.effect("starts nothing at boot, then connects on the first step (issue #37844)", () =>
    Effect.gen(function* () {
      const pids = path.join((yield* tmpdirScoped()).path, "pids")
      const place = yield* open(false, pids)

      // The entry and its saved tools exist, but no connection has started and no process was spawned.
      expect((yield* entry(place))[0]?.status.status).toBe("pending")
      expect(yield* place.mcp.tools()).toEqual([])
      expect(yield* processes(pids)).toEqual([])

      // The step that uses the Location connects it, so the active project still works on its first turn.
      yield* place.mcp.awaitStartup()
      yield* until("the lazy server's tools", place.mcp.tools(), (list) => list.some((tool) => tool.name === "echo"))
      expect(yield* processes(pids)).toHaveLength(1)
    }),
  )

  it.effect("connects a lazy server on its first tool call, without a prior step", () =>
    Effect.gen(function* () {
      const pids = path.join((yield* tmpdirScoped()).path, "pids")
      const place = yield* open(false, pids)
      yield* entry(place)

      const result = yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { text: "hi" } })
      expect(result.isError).not.toBe(true)
      expect(yield* processes(pids)).toHaveLength(1)
    }),
  )

  it.effect("keeps a server disconnected before its first use disconnected", () =>
    Effect.gen(function* () {
      const pids = path.join((yield* tmpdirScoped()).path, "pids")
      const place = yield* open(false, pids)
      yield* entry(place)

      yield* place.mcp.disconnect("fixture")
      expect((yield* place.mcp.servers())[0]?.status.status).toBe("disabled")

      // A later step must not start a server the user deliberately disconnected.
      yield* place.mcp.awaitStartup()
      expect((yield* place.mcp.servers())[0]?.status.status).toBe("disabled")
      expect(yield* processes(pids)).toEqual([])
    }),
  )

  it.effect("starts at boot when the Location opts in to eager", () =>
    Effect.gen(function* () {
      const pids = path.join((yield* tmpdirScoped()).path, "pids")
      const place = yield* open(true, pids)
      expect((yield* place.settled("fixture")).status).toBe("connected")
      expect(yield* processes(pids)).toHaveLength(1)
    }),
  )
})

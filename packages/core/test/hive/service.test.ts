import { describe, expect } from "bun:test"
import { Hive } from "@opencode/schema/hive"
import { HivePaths } from "@opencode/core/hive/paths"
import { Effect, Layer, Stream } from "effect"
import path from "path"
import { testEffect } from "../lib/effect"
import { boot, eventually, swarm } from "./support"

const it = testEffect(Layer.empty)

const write = (file: string, value: unknown) => Effect.promise(() => Bun.write(file, JSON.stringify(value)))
const readJson = (file: string) => Effect.promise(() => Bun.file(file).json())
const exists = (file: string) => Effect.promise(() => Bun.file(file).exists())

describe("HiveService", () => {
  it.live("adds, replaces and removes a user swarm with its compiled agents", () =>
    Effect.gen(function* () {
      const h = yield* boot()
      const dirs = HivePaths.dirs(h.config)
      const file = path.join(h.dir, "mine.json")
      yield* write(file, swarm("mine", 2))

      const first = yield* h.hive.addSwarm(file, false)
      expect(first).toEqual({ name: "mine", exists: false })
      expect(yield* exists(path.join(dirs.swarms, "mine.json"))).toBe(true)
      expect(yield* exists(path.join(dirs.agents, "mine", "lead.md"))).toBe(true)
      expect(yield* exists(path.join(dirs.agents, "mine", "AGENTS.md"))).toBe(true)

      // exists without replace writes nothing
      yield* write(file, swarm("mine", 3))
      expect(yield* h.hive.addSwarm(file, false)).toEqual({ name: "mine", exists: true })
      expect((yield* readJson(path.join(dirs.swarms, "mine.json"))).maxParallel).toBe(2)

      // replace removes stale compiled files
      yield* Effect.promise(() => Bun.write(path.join(dirs.agents, "mine", "stale.md"), "x"))
      expect(yield* h.hive.addSwarm(file, true)).toEqual({ name: "mine", exists: true })
      expect(yield* exists(path.join(dirs.agents, "mine", "stale.md"))).toBe(false)
      expect((yield* h.hive.maxParallel("hive/mine/lead")) ?? 0).toBe(3)

      expect((yield* h.hive.swarms()).map((item) => item.name)).toEqual(["hivemind", "mine"])
      yield* h.hive.remove("swarm", "mine")
      expect(yield* exists(path.join(dirs.swarms, "mine.json"))).toBe(false)
      expect(yield* exists(path.join(dirs.agents, "mine"))).toBe(false)
    }),
  )

  it.live("refuses built-in names, invalid files and removing built-ins", () =>
    Effect.gen(function* () {
      const h = yield* boot()
      const file = path.join(h.dir, "bad.json")
      yield* write(file, swarm("hivemind", 1))
      expect((yield* h.hive.addSwarm(file, true).pipe(Effect.flip)).message).toContain("built-in")
      yield* write(file, { name: "x" })
      expect((yield* h.hive.addSwarm(file, true).pipe(Effect.flip)).path).toBe(file)
      expect((yield* h.hive.addSwarm(path.join(h.dir, "missing.json"), true).pipe(Effect.flip)).message).toContain("cannot be read")
      expect((yield* h.hive.remove("swarm", "hivemind").pipe(Effect.flip)).message).toContain("built-in")
      expect((yield* h.hive.remove("stack", "Anthropic").pipe(Effect.flip)).message).toContain("custom")
    }),
  )

  it.live("builds auto stacks, resolves routes and reports problems", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)] })
      const status = yield* h.hive.status()
      expect(status.stacks.map((stack) => stack.name)).toContain("Anthropic")
      expect(status.agents).toEqual([])

      // No silent fallback: an active swarm with no stack gets the first usable auto stack.
      yield* h.hive.selectSwarm("mine")
      expect((yield* h.hive.status()).state.stack).toBe("Anthropic")

      yield* h.hive.selectStack("Anthropic")
      const ready = yield* h.hive.status()
      expect(ready.maxParallel).toBe(2)
      expect(ready.agents.map((agent) => [agent.id, agent.route, agent.problem])).toEqual([
        ["hive/mine/lead", "anthropic/claude-opus-5", undefined],
        ["hive/mine/worker", "anthropic/claude-haiku-5", undefined],
      ])
      expect(yield* h.hive.route("hive/mine/worker")).toBe("anthropic/claude-haiku-5")
      expect(yield* h.hive.route("hive/hivemind/scout")).toBeUndefined()
    }),
  )

  it.live("pins validate the route, persist, and clear when the stack changes", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)] })
      yield* h.hive.selectStack("Anthropic")
      yield* h.hive.selectSwarm("mine")
      expect((yield* h.hive.pin("worker", "nowhere/model").pipe(Effect.flip)).message).toContain("not reachable")
      expect((yield* h.hive.pin("ghost", "alt/rescue").pipe(Effect.flip)).message).toContain("no agent")
      yield* h.hive.pin("worker", "alt/rescue")
      const pinned = (yield* h.hive.status()).agents.find((agent) => agent.name === "worker")
      expect(pinned).toMatchObject({ route: "alt/rescue", pinned: true })
      expect((yield* readJson(HivePaths.dirs(h.config).state)).pins).toEqual({ mine: { worker: "alt/rescue" } })

      yield* h.hive.setRouteKind("Anthropic", "api")
      expect((yield* h.hive.status()).state.routeKind).toEqual({ Anthropic: "api" })

      // Switching the stack clears every pin, even to the same stack.
      yield* h.hive.selectStack("Anthropic")
      const cleared = yield* h.hive.status()
      expect(cleared.state.pins).toEqual({})
      expect(cleared.agents.find((agent) => agent.name === "worker")?.pinned).toBe(false)

      // Replacing a swarm clears only its pins.
      yield* h.hive.pin("worker", "alt/rescue")
      const file = path.join(h.dir, "mine.json")
      yield* write(file, swarm("mine", 4))
      yield* h.hive.addSwarm(file, true)
      expect((yield* h.hive.status()).state.pins).toEqual({})
    }),
  )

  it.live("selecting an unknown swarm or a stack with problems fails; removing the active swarm deselects it", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)] })
      expect((yield* h.hive.selectSwarm("nope").pipe(Effect.flip)).message).toContain("Unknown swarm")
      expect((yield* h.hive.selectStack("nope").pipe(Effect.flip)).message).toContain("Unknown stack")

      const stack = path.join(h.dir, "broken.json")
      yield* write(stack, { name: "broken", tiers: { $: "ghost/model" } })
      expect(yield* h.hive.addStack(stack, false)).toEqual({ name: "broken", exists: false })
      expect(yield* h.hive.addStack(stack, false)).toEqual({ name: "broken", exists: true })
      expect((yield* h.hive.selectStack("broken").pipe(Effect.flip)).message).toContain("cannot be used")
      yield* h.hive.remove("stack", "broken")
      expect((yield* h.hive.status()).stacks.map((item) => item.name)).not.toContain("broken")

      yield* h.hive.selectSwarm("mine")
      yield* h.hive.remove("swarm", "mine")
      expect((yield* h.hive.status()).state.swarm).toBeUndefined()
    }),
  )

  it.live("persists the active swarm and stack to state.json", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)], active: "mine" })
      const state = yield* readJson(HivePaths.dirs(h.config).state)
      expect(state).toMatchObject({ swarm: "mine", stack: "Anthropic" })
      const decoded = Hive.State.make(state)
      expect(decoded.swarm).toBe("mine")
    }),
  )

  it.live("lists directories and json files, and publishes updates", () =>
    Effect.gen(function* () {
      const h = yield* boot()
      yield* write(path.join(h.dir, "a.json"), {})
      yield* Effect.promise(() => Bun.write(path.join(h.dir, "notes.txt"), "x"))
      yield* Effect.promise(() => Bun.write(path.join(h.dir, "sub", "b.json"), "{}"))
      const listing = yield* h.hive.files(h.dir)
      expect(listing.entries.map((entry) => [entry.name, entry.type])).toEqual([
        ["sub", "directory"],
        ["a.json", "file"],
        ["opencode.json", "file"],
      ])
      expect(listing.parent).toBe(path.dirname(h.dir))
    }),
  )

  it.live("writes the built-in compiled agents at startup", () =>
    Effect.gen(function* () {
      const h = yield* boot()
      const dirs = HivePaths.dirs(h.config)
      // The first read is forked off startup.
      yield* eventually(exists(path.join(dirs.agents, "hivemind", "brainstorm.md")).pipe(Effect.map((found) => (found ? true : undefined))))
      expect(yield* exists(path.join(dirs.agents, "hivemind", "scout.md"))).toBe(true)
    }),
  )

  it.live("selects the first usable auto stack when the stack is unset or no longer exists", () =>
    Effect.gen(function* () {
      const h = yield* boot({
        swarms: [swarm("mine", 2)],
        state: { stack: "Vanished", routeKind: {}, pins: { mine: { worker: "alt/rescue" } } },
      })
      const updates: number[] = []
      yield* h.bus.subscribe(Hive.Event.Updated).pipe(
        Stream.runForEach(() => Effect.sync(() => void updates.push(updates.length))),
        Effect.forkScoped({ startImmediately: true }),
      )
      // Nothing is active yet, so nothing is chosen.
      expect((yield* h.hive.status()).state.stack).toBe("Vanished")
      yield* h.hive.selectSwarm("mine")
      const status = yield* h.hive.status()
      expect(status.state).toMatchObject({ swarm: "mine", stack: "Anthropic", pins: {} })
      expect(status.agents.map((agent) => agent.route)).toEqual(["anthropic/claude-opus-5", "anthropic/claude-haiku-5"])
      expect((yield* readJson(HivePaths.dirs(h.config).state)).stack).toBe("Anthropic")
      expect(updates.length).toBeGreaterThan(0)
    }),
  )

  it.live("announces a signed-out harness once, and an orchestrator on a harness without the subagent bridge", () =>
    Effect.gen(function* () {
      const harness = (id: string, extra: Partial<Hive.Harness>): Hive.Harness => ({
        id,
        providerID: `acp-${id}`,
        command: id,
        args: [],
        found: true,
        models: [{ id: "m", name: "M" }],
        ...extra,
      })
      const h = yield* boot({
        swarms: [swarm("mine", 2)],
        active: "mine",
        harnesses: [
          harness("out", { signedIn: false, problem: "Run `out --login` once." }),
          harness("nobridge", { signedIn: true, mcpHttp: false }),
        ],
      })
      yield* eventually(Effect.sync(() => (h.notices.length > 0 ? true : undefined)))
      yield* h.hive.status()
      yield* h.hive.status()
      expect(h.notices.filter((notice) => notice.message.includes("out --login"))).toHaveLength(1)

      yield* h.hive.pin("lead", "acp-nobridge/m")
      const lead = (yield* h.hive.status()).agents.find((agent) => agent.name === "lead")
      expect(lead?.problem).toBe("nobridge cannot host the subagent bridge; orchestrators routed to it cannot dispatch")
      yield* h.hive.status()
      expect(h.notices.filter((notice) => notice.message.includes("subagent bridge"))).toHaveLength(1)
      // Subagents are not affected by the bridge.
      yield* h.hive.pin("worker", "acp-nobridge/m")
      expect((yield* h.hive.status()).agents.find((agent) => agent.name === "worker")?.problem).toBeUndefined()
    }),
  )

  it.live("warns once when an orchestrator has no route", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)], models: [], state: { swarm: "mine", stack: "Ghost", routeKind: {}, pins: {} } })
      yield* h.hive.status()
      yield* h.hive.status()
      expect(h.notices.filter((notice) => notice.variant === "warning" && notice.message.includes("lead has no route"))).toHaveLength(1)
      expect((yield* h.hive.status()).agents.every((agent) => agent.route === undefined)).toBe(true)
    }),
  )

  it.live("refuses names that would escape the hive directories", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)], active: "mine" })
      const outside = path.join(h.config, "victim.json")
      yield* write(outside, {})
      for (const name of ["../../victim", "..", "a/b", "Mine"]) {
        expect((yield* h.hive.remove("swarm", name).pipe(Effect.flip)).message).toContain("Invalid")
        expect((yield* h.hive.remove("stack", name).pipe(Effect.flip)).message).toContain("not a custom stack")
        expect((yield* h.hive.selectSwarm(name).pipe(Effect.flip)).message).toContain("Invalid")
        expect((yield* h.hive.pin(name, "alt/rescue").pipe(Effect.flip)).message).toContain("Invalid")
      }
      expect((yield* h.hive.remove("swarm", "ghost").pipe(Effect.flip)).message).toContain("Unknown swarm")
      expect(yield* exists(outside)).toBe(true)
    }),
  )

  it.live("pinMany persists several pins at once and validates all of them first", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)], active: "mine" })
      yield* h.hive.pinMany([
        { agent: "worker", route: "alt/rescue" },
        { agent: "hive/mine/lead", route: "alt/rescue" },
      ])
      expect((yield* readJson(HivePaths.dirs(h.config).state)).pins).toEqual({ mine: { worker: "alt/rescue", lead: "alt/rescue" } })
      yield* h.hive.selectStack("Anthropic")
      expect((yield* h.hive.pinMany([{ agent: "worker", route: "alt/rescue" }, { agent: "ghost", route: "alt/rescue" }]).pipe(Effect.flip)).message).toContain("no agent")
      expect((yield* h.hive.status()).state.pins).toEqual({})
    }),
  )

  it.live("leaves no temporary files and keeps the cache on the last persisted state when the write fails", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("mine", 2)], active: "mine" })
      const state = HivePaths.dirs(h.config).state
      expect(yield* exists(`${state}.tmp`)).toBe(false)
      // A directory squatting on the target makes the rename fail.
      yield* Effect.promise(() => import("node:fs/promises").then((fs) => fs.rm(state, { force: true })))
      yield* Effect.promise(() => import("node:fs/promises").then((fs) => fs.mkdir(state, { recursive: true })))
      const before = (yield* h.hive.status()).state
      expect((yield* h.hive.selectSwarm(undefined).pipe(Effect.flip)).message).toContain("File access failed")
      expect((yield* h.hive.status()).state).toEqual(before)
    }),
  )
})

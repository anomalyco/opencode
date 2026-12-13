import { describe, expect } from "bun:test"
import { Effect, Layer, Stream } from "effect"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Database } from "@opencode/core/database/database"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Session } from "@opencode/core/session"
import type { SessionSchema } from "@opencode/core/session/schema"
import { Tool } from "@opencode/core/tool"
import { Task } from "@opencode/core/task"
import { TaskTools } from "@opencode/core/tool/plugin/task"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, registerToolPlugin, toolDefinitions, toolIdentity, toolNodeReplacements } from "./lib/tool"

const sessionID = Session.ID.make("ses_task_tool_test")
const projectID = "prj_task_tool_test" as Task.Info["projectID"]

const it = testEffect(
  Layer.mergeAll(
    AppNodeBuilder.build(LayerNode.group([Tool.node, Task.node, Database.node, PluginHooks.node]), [
      ...toolNodeReplacements(),
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
    ]),
    // Tasks are scoped to the calling session's project; the mock is that one fact.
    Layer.mock(
      Session.Service,
      { get: () => Effect.succeed({ projectID } as SessionSchema.Info) } as unknown as Session.Interface,
    ),
  ),
)

const setup = () =>
  Effect.gen(function* () {
    yield* registerToolPlugin(TaskTools.Plugin, { event: { subscribe: () => Stream.never } }).pipe(
      Effect.provide(permissionLayer({ assert: () => Effect.void })),
    )
    return yield* Tool.Service
  })

const names = (registry: Tool.Interface) =>
  toolDefinitions(registry).pipe(Effect.map((definitions) => definitions.map((definition) => definition.name)))

const call = (registry: Tool.Interface, name: string, input: Record<string, unknown>) =>
  executeTool(registry, {
    sessionID,
    ...toolIdentity,
    call: { type: "tool-call", id: `call_${name}`, name, input },
  })

const text = (result: { content?: ReadonlyArray<{ type: string; text?: string }> }) =>
  (result.content?.[0] as { text: string }).text

describe("TaskTools", () => {
  it.effect("registers the four task tools on the native tool list", () =>
    Effect.gen(function* () {
      const registered = yield* names(yield* setup())
      for (const name of ["task_create", "task_get", "task_list", "task_update"])
        expect(registered).toContain(name)
    }),
  )

  it.effect("creates, lists, updates and reads tasks in the caller's project", () =>
    Effect.gen(function* () {
      const registry = yield* setup()

      const created = yield* call(registry, "task_create", { subject: "Ship the ledger", description: "With tests" })
      expect(created.status).toBe("completed")
      const id = (created.output as Task.Info).id
      expect(created.content?.[0]).toMatchObject({ type: "text" })
      expect(text(created)).toBe(`Created task ${id} [pending] Ship the ledger`)

      const listed = yield* call(registry, "task_list", {})
      expect((listed.output as { tasks: ReadonlyArray<Task.Info> }).tasks).toHaveLength(1)
      expect(text(listed)).toContain("Ship the ledger")

      const updated = yield* call(registry, "task_update", { id, status: "completed", owner: "ses_other" })
      expect(updated.status).toBe("completed")
      expect((updated.output as Task.Info).status).toBe("completed")
      expect((updated.output as Task.Info).owner).toBe("ses_other")

      const fetched = yield* call(registry, "task_get", { id })
      expect((fetched.output as Task.Info).subject).toBe("Ship the ledger")

      const missing = yield* call(registry, "task_get", { id: "task_nope" })
      expect(missing.status).toBe("error")
    }),
  )

  it.effect("fires task.created and task.completed hooks around the ledger", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const hookService = yield* PluginHooks.Service
      const events: Array<{ event: "created" | "completed"; status: string }> = []
      yield* hookService.register("task", "created", (payload) =>
        Effect.sync(() => {
          events.push({ event: "created", status: payload.task.status })
        }),
      )
      yield* hookService.register("task", "completed", (payload) =>
        Effect.sync(() => {
          events.push({ event: "completed", status: payload.task.status })
        }),
      )

      const created = yield* call(registry, "task_create", { subject: "Hooked task" })
      const id = (created.output as Task.Info).id
      expect(events).toEqual([{ event: "created", status: "pending" }])

      const updated = yield* call(registry, "task_update", { id, status: "completed" })
      expect(text(updated)).toBe("Task completed. Call task.list now to find your next available task.")
      expect(events).toEqual([
        { event: "created", status: "pending" },
        { event: "completed", status: "completed" },
      ])

      // Reopening fires nothing; completing again fires completed again.
      yield* call(registry, "task_update", { id, status: "in_progress" })
      expect(events).toHaveLength(2)
      yield* call(registry, "task_update", { id, status: "completed" })
      expect(events).toHaveLength(3)
      expect(events[2]).toEqual({ event: "completed", status: "completed" })
    }),
  )

  it.effect("rejects statuses outside the pending/in_progress/completed vocabulary", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const created = yield* call(registry, "task_create", { subject: "Vocabulary", status: "cancelled" })
      expect(created.status).toBe("error")
      const fresh = yield* call(registry, "task_create", { subject: "Vocabulary" })
      const id = (fresh.output as Task.Info).id
      const updated = yield* call(registry, "task_update", { id, status: "cancelled" })
      expect(updated.status).toBe("error")
      const listed = yield* call(registry, "task_list", { status: "in_progress" })
      expect((listed.output as { tasks: ReadonlyArray<Task.Info> }).tasks).toHaveLength(0)
    }),
  )

  it.effect("round-trips activeForm and metadata through create, update and get", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const created = yield* call(registry, "task_create", {
        subject: "Ship the ledger",
        activeForm: "Shipping the ledger",
        metadata: { tier: "high", pr: null },
      })
      expect(created.status).toBe("completed")
      const id = (created.output as Task.Info).id
      expect((created.output as Task.Info).activeForm).toBe("Shipping the ledger")
      // Create stores the metadata map verbatim, null values included.
      expect((created.output as Task.Info).metadata).toEqual({ tier: "high", pr: null })

      const fetched = yield* call(registry, "task_get", { id })
      expect((fetched.output as Task.Info).activeForm).toBe("Shipping the ledger")
      expect((fetched.output as Task.Info).metadata).toEqual({ tier: "high", pr: null })

      // Update merges: a null value deletes its key, absent keys are untouched.
      const updated = yield* call(registry, "task_update", { id, metadata: { tier: null, area: "ledger" } })
      expect((updated.output as Task.Info).metadata).toEqual({ pr: null, area: "ledger" })

      const unchanged = yield* call(registry, "task_update", { id, metadata: {} })
      expect((unchanged.output as Task.Info).metadata).toEqual({ pr: null, area: "ledger" })
    }),
  )

  it.effect("writes a dependency edge and reads it in both directions", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const a = yield* call(registry, "task_create", { subject: "Ship A" })
      const b = yield* call(registry, "task_create", { subject: "Ship B" })
      const aID = (a.output as Task.Info).id
      const bID = (b.output as Task.Info).id

      const blocked = yield* call(registry, "task_update", { id: bID, addBlockedBy: [aID] })
      expect(blocked.status).toBe("completed")
      expect((blocked.output as Task.Info).blockedBy).toEqual([aID])
      expect((blocked.output as Task.Info).blocks).toEqual([])

      const forward = yield* call(registry, "task_get", { id: aID })
      expect((forward.output as Task.Info).blocks).toEqual([bID])
      expect((forward.output as Task.Info).blockedBy).toEqual([])

      const listed = yield* call(registry, "task_list", {})
      const lines = text(listed).split("\n")
      expect(lines.some((entry) => entry.includes(`[blocked by ${aID}]`))).toBe(true)
      expect(lines.some((entry) => entry.includes(`[${bID}]`) && entry.includes("[blocked by"))).toBe(false)

      // Re-adding the edge is a silent no-op; self-edges are dropped.
      const again = yield* call(registry, "task_update", { id: bID, addBlockedBy: [aID] })
      expect((again.output as Task.Info).blockedBy).toEqual([aID])
      const self = yield* call(registry, "task_update", { id: aID, addBlockedBy: [aID] })
      expect(self.status).toBe("completed")
      expect((self.output as Task.Info).blockedBy).toEqual([])
    }),
  )

  it.effect("rejects a dependency on a missing task id", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const b = yield* call(registry, "task_create", { subject: "Ship B" })
      const bID = (b.output as Task.Info).id
      const failed = yield* call(registry, "task_update", { id: bID, addBlockedBy: ["task_nope"] })
      expect(failed.status).toBe("error")
      const fetched = yield* call(registry, "task_get", { id: bID })
      expect((fetched.output as Task.Info).blockedBy).toEqual([])
    }),
  )

  it.effect("a completion unblocks dependents and says so", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const a = yield* call(registry, "task_create", { subject: "Ship A" })
      const b = yield* call(registry, "task_create", { subject: "Ship B" })
      const c = yield* call(registry, "task_create", { subject: "Ship C" })
      const aID = (a.output as Task.Info).id
      const bID = (b.output as Task.Info).id
      const cID = (c.output as Task.Info).id
      yield* call(registry, "task_update", { id: aID, addBlocks: [bID] })
      yield* call(registry, "task_update", { id: aID, addBlocks: [cID] })

      const completed = yield* call(registry, "task_update", { id: aID, status: "completed" })
      expect(completed.status).toBe("completed")
      expect(text(completed)).toBe(
        `Task completed. Unblocked ${bID} Ship B, ${cID} Ship C. Call task.list now to find your next available task.`,
      )

      const unblocked = yield* call(registry, "task_get", { id: bID })
      expect((unblocked.output as Task.Info).blockedBy).toEqual([])

      // Completing a task with no dependents keeps the base message.
      const plain = yield* call(registry, "task_update", { id: bID, status: "completed" })
      expect(text(plain)).toBe("Task completed. Call task.list now to find your next available task.")
    }),
  )

  it.effect("deleting a task removes it and unblocks its dependents", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const a = yield* call(registry, "task_create", { subject: "Ship A" })
      const b = yield* call(registry, "task_create", { subject: "Ship B" })
      const aID = (a.output as Task.Info).id
      const bID = (b.output as Task.Info).id
      yield* call(registry, "task_update", { id: aID, addBlocks: [bID] })

      const deleted = yield* call(registry, "task_update", { id: aID, status: "deleted" })
      expect(deleted.status).toBe("completed")
      expect(text(deleted)).toBe(`Deleted task ${aID} Ship A.`)

      const listed = yield* call(registry, "task_list", {})
      expect((listed.output as { tasks: ReadonlyArray<Task.Info> }).tasks.map((task) => task.id)).toEqual([bID])

      const freed = yield* call(registry, "task_get", { id: bID })
      expect((freed.output as Task.Info).blockedBy).toEqual([])

      const gone = yield* call(registry, "task_get", { id: aID })
      expect(gone.status).toBe("error")
    }),
  )
})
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
      expect((created.content?.[0] as { text: string }).text).toBe(`Created task ${id} [pending] Ship the ledger`)

      const listed = yield* call(registry, "task_list", {})
      expect((listed.output as { tasks: ReadonlyArray<Task.Info> }).tasks).toHaveLength(1)
      expect((listed.content?.[0] as { text: string }).text).toContain("Ship the ledger")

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
      expect((updated.content?.[0] as { text: string }).text).toBe(
        "Task completed. Call task.list now to find your next available task.",
      )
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
})
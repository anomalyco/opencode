import { describe, expect } from "bun:test"
import { Money } from "@opencode/schema/money"
import { Project } from "@opencode/schema/project"
import { Session } from "@opencode/schema/session"
import { SessionEvent } from "@opencode/schema/session-event"
import { AbsolutePath } from "@opencode/core/schema"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { ProjectTable } from "@opencode/core/project/sql"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Fiber, Stream } from "effect"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, SessionStore.node, SessionProjector.node]), [
    Bus.node.replace(Bus.configured({ persist: true })),
  ]),
)

const projectID = Project.ID.make("rollup-project")

describe("Subagent cost & token rollup", () => {
  it.effect("rolls up nested descendants recursively without crossing fork boundaries and propagates live UsageUpdated to ancestors", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service

      const rootID = Session.ID.make("ses_rollup_root")
      const child1ID = Session.ID.make("ses_rollup_child1")
      const child2ID = Session.ID.make("ses_rollup_child2")
      const grandchildID = Session.ID.make("ses_rollup_grandchild")
      const forkID = Session.ID.make("ses_rollup_fork")
      const forkChildID = Session.ID.make("ses_rollup_fork_child")

      yield* db
        .insert(ProjectTable)
        .values({ id: projectID, worktree: AbsolutePath.make("/rollup"), name: "rollup", sandboxes: [] })
        .run()
        .pipe(Effect.orDie)

      yield* db
        .insert(SessionTable)
        .values([
          {
            id: rootID,
            project_id: projectID,
            slug: "root",
            directory: "/rollup",
            version: "test",
            cost: 1.0,
            tokens_input: 1000,
            tokens_output: 200,
            tokens_reasoning: 50,
            tokens_cache_read: 9000,
            tokens_cache_write: 100,
            time_created: 1000,
            time_updated: 1000,
          },
          {
            id: child1ID,
            project_id: projectID,
            parent_id: rootID,
            slug: "child1",
            directory: "/rollup",
            version: "test",
            cost: 0.4,
            tokens_input: 400,
            tokens_output: 100,
            tokens_reasoning: 20,
            tokens_cache_read: 3000,
            tokens_cache_write: 0,
            time_created: 1001,
            time_updated: 1001,
          },
          {
            id: child2ID,
            project_id: projectID,
            parent_id: rootID,
            slug: "child2",
            directory: "/rollup",
            version: "test",
            cost: 0.3,
            tokens_input: 300,
            tokens_output: 80,
            tokens_reasoning: 10,
            tokens_cache_read: 2000,
            tokens_cache_write: 50,
            time_created: 1002,
            time_updated: 1002,
          },
          {
            id: grandchildID,
            project_id: projectID,
            parent_id: child1ID,
            slug: "grandchild",
            directory: "/rollup",
            version: "test",
            cost: 0.25,
            tokens_input: 250,
            tokens_output: 60,
            tokens_reasoning: 5,
            tokens_cache_read: 1500,
            tokens_cache_write: 25,
            time_created: 1003,
            time_updated: 1003,
          },
          {
            id: forkID,
            project_id: projectID,
            fork_session_id: rootID,
            slug: "fork",
            directory: "/rollup",
            version: "test",
            cost: 0.2,
            tokens_input: 200,
            tokens_output: 50,
            tokens_reasoning: 0,
            tokens_cache_read: 1000,
            tokens_cache_write: 0,
            time_created: 1004,
            time_updated: 1004,
          },
          {
            id: forkChildID,
            project_id: projectID,
            parent_id: forkID,
            slug: "fork-child",
            directory: "/rollup",
            version: "test",
            cost: 0.1,
            tokens_input: 100,
            tokens_output: 25,
            tokens_reasoning: 0,
            tokens_cache_read: 500,
            tokens_cache_write: 0,
            time_created: 1005,
            time_updated: 1005,
          },
        ])
        .run()
        .pipe(Effect.orDie)

      // 1. SessionStore.get rolls up all 3 descendants (child1 + child2 + grandchild), never crossing fork.
      const root = yield* store.get(rootID)
      expect(root?.cost).toBe(Money.USD.make(1.0))
      expect(root?.experimental?.subagents).toEqual({
        count: 3,
        cost: Money.USD.make(0.95),
        tokens: {
          input: 950,
          output: 240,
          reasoning: 35,
          cache: { read: 6500, write: 75 },
        },
      })

      // 2. Depth-1 child rolls up its grandchild.
      const child1 = yield* store.get(child1ID)
      expect(child1?.experimental?.subagents).toEqual({
        count: 1,
        cost: Money.USD.make(0.25),
        tokens: {
          input: 250,
          output: 60,
          reasoning: 5,
          cache: { read: 1500, write: 25 },
        },
      })

      // 3. Leaf session has no experimental.subagents noise.
      const grandchild = yield* store.get(grandchildID)
      expect(grandchild?.experimental).toBeUndefined()

      // 4. Fork only counts its own subagent subtree, completely isolated from root.
      const fork = yield* store.get(forkID)
      expect(fork?.experimental?.subagents).toEqual({
        count: 1,
        cost: Money.USD.make(0.1),
        tokens: {
          input: 100,
          output: 25,
          reasoning: 0,
          cache: { read: 500, write: 0 },
        },
      })

      // 5. Batched list() returns identical rollups in one pass.
      const listed = yield* store.list({ project: projectID })
      const byID = new Map(listed.map((s) => [s.id, s]))
      expect(byID.get(rootID)?.experimental?.subagents?.count).toBe(3)
      expect(byID.get(rootID)?.experimental?.subagents?.cost).toBe(Money.USD.make(0.95))
      expect(byID.get(forkID)?.experimental?.subagents?.cost).toBe(Money.USD.make(0.1))

      // 6. Publishing UsageRecorded on the depth-2 grandchild propagates live UsageUpdated to grandchild, child1, AND root!
      const updates: Array<typeof SessionEvent.UsageUpdated.Type> = []
      const fiber = yield* bus.subscribe(SessionEvent.UsageUpdated).pipe(
        Stream.take(3),
        Stream.runForEach((event) =>
          Effect.sync(() => {
            updates.push(event)
          }),
        ),
        Effect.forkChild({ startImmediately: true }),
      )

      yield* bus.publish(SessionEvent.UsageRecorded, {
        sessionID: grandchildID,
        source: "compaction",
        cost: Money.USD.make(0.05),
        tokens: { input: 50, output: 10, reasoning: 0, cache: { read: 450, write: 0 } },
      })

      yield* Fiber.join(fiber)

      expect(updates.map((u) => u.data.sessionID)).toEqual([grandchildID, child1ID, rootID])
      expect(updates[0]?.data.cost).toBeCloseTo(0.3, 10)
      expect(updates[1]?.data.experimental?.subagents?.cost).toBeCloseTo(0.3, 10)
      expect(updates[2]?.data.experimental?.subagents?.cost).toBeCloseTo(1.0, 10)
      expect(updates[2]?.data.experimental?.subagents?.tokens.cache.read).toBe(6950)

      // 7. Deleting the depth-2 grandchild notifies child1 and root, clearing child1's experimental.subagents!
      const delUpdates: Array<typeof SessionEvent.UsageUpdated.Type> = []
      const delFiber = yield* bus.subscribe(SessionEvent.UsageUpdated).pipe(
        Stream.take(2),
        Stream.runForEach((event) =>
          Effect.sync(() => {
            delUpdates.push(event)
          }),
        ),
        Effect.forkChild({ startImmediately: true }),
      )
      yield* bus.publish(SessionEvent.Deleted, { sessionID: grandchildID })
      yield* Fiber.join(delFiber)
      expect(delUpdates.map((u) => u.data.sessionID)).toEqual([child1ID, rootID])
      expect(delUpdates[0]?.data.experimental).toBeUndefined()
      expect(delUpdates[1]?.data.experimental?.subagents?.count).toBe(2)
      expect(delUpdates[1]?.data.experimental?.subagents?.cost).toBeCloseTo(0.7, 10)
    }),
  )
})
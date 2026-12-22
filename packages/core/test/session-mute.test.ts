import { describe, expect } from "bun:test"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EventTable } from "@opencode/core/event/sql"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { isMuted } from "@opencode/core/session/info"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionStore } from "@opencode/core/session/store"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { DateTime, Effect } from "effect"
import { eq } from "drizzle-orm"
import { testEffect } from "./lib/effect"
import { globalProjectNode } from "./lib/project"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionStore.node, Session.node]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Project.node.replace(globalProjectNode),
      SessionExecution.node.replace(SessionExecution.noopLayer),
    ],
  ),
)
const location = Location.Ref.make({ directory: AbsolutePath.make("/project") })

describe("Session.setMute", () => {
  it.effect("mutes until a time, until cleared, or not at all, without changing session recency", () =>
    Effect.gen(function* () {
      const session = yield* Session.Service
      const created = yield* session.create({ location })
      expect(created.experimental).toEqual({ mute: null, unread: false })
      expect(isMuted(created, 0)).toBe(false)

      yield* session.setMute({ sessionID: created.id, mute: { until: 1_000 } })
      const timed = yield* session.get(created.id)
      expect(timed.experimental?.mute).toEqual({ until: 1_000 })
      expect(isMuted(timed, 999)).toBe(true)
      expect(isMuted(timed, 1_000)).toBe(false)
      expect(timed.time.updated).toEqual(created.time.updated)

      yield* session.setMute({ sessionID: created.id, mute: {} })
      const muted = yield* session.get(created.id)
      expect(muted.experimental?.mute).toEqual({})
      expect(isMuted(muted, Number.MAX_SAFE_INTEGER)).toBe(true)

      yield* session.setMute({ sessionID: created.id, mute: null })
      expect((yield* session.get(created.id)).experimental?.mute).toBeNull()
    }),
  )
})

describe("Session.setUnread", () => {
  it.effect("marks a viewed session unread until it is viewed again", () =>
    Effect.gen(function* () {
      const session = yield* Session.Service
      const bus = yield* Bus.Service
      const { db } = yield* Database.Service
      const created = yield* session.create({ location })
      yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID: created.id })
      const idle = (yield* session.get(created.id)).time.idle
      if (!idle) return yield* Effect.die(new Error("Expected idle time"))
      const view = session.view({ sessionID: created.id, idle: DateTime.toEpochMillis(idle) })
      yield* view

      yield* session.setUnread({ sessionID: created.id, unread: true })
      yield* session.setUnread({ sessionID: created.id, unread: true })
      const unread = yield* session.get(created.id)
      expect(unread.experimental?.unread).toBe(true)
      expect(unread.time.updated).toEqual(created.time.updated)
      expect(
        (yield* db
          .select({ type: EventTable.type })
          .from(EventTable)
          .where(eq(EventTable.aggregate_id, created.id))
          .all()).filter((event) => event.type === Bus.versionedType(SessionEvent.UnreadUpdated.type, 1)),
      ).toHaveLength(1)

      yield* view
      const viewed = yield* session.get(created.id)
      expect(viewed.experimental?.unread).toBe(false)
      expect(viewed.time.viewed).toEqual(idle)
    }),
  )
})

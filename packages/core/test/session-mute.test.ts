import { describe, expect } from "bun:test"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { isMuted } from "@opencode/core/session/info"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionStore } from "@opencode/core/session/store"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect } from "effect"
import { testEffect } from "./lib/effect"
import { globalProjectNode } from "./lib/project"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionStore.node, Session.node]),
    [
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
      expect(created.mute).toBeNull()
      expect(isMuted(created, 0)).toBe(false)

      yield* session.setMute({ sessionID: created.id, mute: { until: 1_000 } })
      const timed = yield* session.get(created.id)
      expect(timed.mute).toEqual({ until: 1_000 })
      expect(isMuted(timed, 999)).toBe(true)
      expect(isMuted(timed, 1_000)).toBe(false)
      expect(timed.time.updated).toEqual(created.time.updated)

      yield* session.setMute({ sessionID: created.id, mute: {} })
      const muted = yield* session.get(created.id)
      expect(muted.mute).toEqual({})
      expect(isMuted(muted, Number.MAX_SAFE_INTEGER)).toBe(true)

      yield* session.setMute({ sessionID: created.id, mute: null })
      expect((yield* session.get(created.id)).mute).toBeNull()
    }),
  )
})

import { describe, expect } from "bun:test"
import { Effect, Exit } from "effect"
import { PluginBackground } from "@opencode/core/plugin/background"
import { SessionSchema } from "@opencode/core/session/schema"
import { testEffect } from "../lib/effect"

const it = testEffect(PluginBackground.layer)

const session = SessionSchema.ID.make("ses_background")
const other = SessionSchema.ID.make("ses_background_other")

describe("PluginBackground", () => {
  it.effect("lists an active task and removes it when it completes", () =>
    Effect.gen(function* () {
      const background = yield* PluginBackground.Service
      const task = yield* background.register({
        pluginID: "bench",
        sessionID: session,
        description: "Remote GPU benchmark",
      })

      expect(task.id).toEqual(expect.any(String))
      expect(yield* background.active).toEqual([
        { id: task.id, sessionID: session, description: "Remote GPU benchmark" },
      ])

      yield* task.complete
      // Completing twice is a no-op, not an error.
      yield* task.complete
      expect(yield* background.active).toEqual([])
    }),
  )

  it.effect("removes a failed or cancelled task", () =>
    Effect.gen(function* () {
      const background = yield* PluginBackground.Service
      const failed = yield* background.register({ pluginID: "bench", sessionID: session, description: "Broken" })
      const cancelled = yield* background.register({ pluginID: "bench", sessionID: session, description: "Stopped" })

      yield* failed.fail(new Error("worker crashed"))
      yield* cancelled.cancel

      expect(yield* background.active).toEqual([])
    }),
  )

  it.effect("rejects a duplicate id from the same plugin and keeps the first task", () =>
    Effect.gen(function* () {
      const background = yield* PluginBackground.Service
      yield* background.register({ pluginID: "bench", sessionID: session, description: "Original", id: "same-id" })

      const duplicate = yield* background
        .register({ pluginID: "bench", sessionID: other, description: "Duplicate", id: "same-id" })
        .pipe(Effect.exit)
      expect(Exit.isFailure(duplicate)).toBe(true)
      expect(yield* background.active).toMatchObject([{ id: "same-id", sessionID: session, description: "Original" }])
    }),
  )

  it.effect("allows different plugins to use the same id and tracks their sessions independently", () =>
    Effect.gen(function* () {
      const background = yield* PluginBackground.Service
      const one = yield* background.register({ pluginID: "one", sessionID: session, description: "One", id: "shared" })
      const two = yield* background.register({ pluginID: "two", sessionID: other, description: "Two", id: "shared" })

      yield* one.complete
      expect(yield* background.active).toMatchObject([{ id: "shared", sessionID: other, description: "Two" }])

      yield* two.complete
      expect(yield* background.active).toEqual([])
    }),
  )

  it.effect("a stale handle cannot remove a task that reused its id", () =>
    Effect.gen(function* () {
      const background = yield* PluginBackground.Service
      const first = yield* background.register({
        pluginID: "bench",
        sessionID: session,
        description: "First",
        id: "reused",
      })
      yield* first.complete
      const second = yield* background.register({
        pluginID: "bench",
        sessionID: session,
        description: "Second",
        id: "reused",
      })

      yield* first.complete
      expect(yield* background.active).toMatchObject([{ id: "reused", sessionID: session, description: "Second" }])

      yield* second.cancel
      expect(yield* background.active).toEqual([])
    }),
  )

  it.effect("removes tasks when the plugin scope closes", () =>
    Effect.gen(function* () {
      const background = yield* PluginBackground.Service
      const task = yield* Effect.scoped(
        background.register({ pluginID: "bench", sessionID: session, description: "Unloaded" }),
      )

      expect(yield* background.active).toEqual([])
      // A late completion after disposal does nothing.
      yield* task.complete
      expect(yield* background.active).toEqual([])
    }),
  )
})

import { describe, expect } from "bun:test"
import { Context, Effect, Exit, Queue, Scope } from "effect"
import { define } from "@opencode/plugin/effect/plugin"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Plugin } from "@opencode/core/plugin"
import { PluginBackground } from "@opencode/core/plugin/background"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/schema/session"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"
import { tmpdirScoped } from "../fixture/tmpdir"

const it = testEffect(PluginTestLayer)
const sessionID = Session.ID.make("ses_background_plugin")

describe("plugin background tasks through the plugin context", () => {
  it.live("registers from a session hook, completes asynchronously, and cleans up with the plugin scope", () =>
    Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      const hooks = yield* PluginHooks.Service
      const background = yield* PluginBackground.make
      const scope = yield* Scope.make()
      const handles = yield* Queue.unbounded<Effect.Effect<void>>()

      const plugin = define({
        id: "test.background",
        effect: (ctx) =>
          Effect.gen(function* () {
            yield* ctx.session.hook("experimental.idle", (event) =>
              Effect.gen(function* () {
                const task = yield* ctx.background
                  .register({
                    sessionID: event.sessionID,
                    description: "Local worker",
                  })
                  .pipe(Effect.orDie)
                yield* Queue.offer(handles, task.complete)
              }),
            )
          }),
      })

      const host = yield* PluginHost.make(plugins, plugin.id, scope).pipe(
        Effect.provideService(PluginBackground.Service, background),
      )
      yield* plugin.effect(host).pipe(Effect.provideService(Scope.Scope, scope))

      // The hook runs outside the plugin scope, as it does for a real Session.
      yield* hooks.trigger("session", "experimental.idle", { sessionID, background: [] })
      const complete = yield* Queue.take(handles)
      expect(yield* background.active).toMatchObject([{ sessionID, description: "Local worker" }])

      // External work finishes later and settles the task.
      yield* complete
      expect(yield* background.active).toEqual([])

      // A second task is removed when the plugin unloads, even without a completion notice.
      yield* hooks.trigger("session", "experimental.idle", { sessionID, background: [] })
      const orphaned = yield* Queue.take(handles)
      expect(yield* background.active).toHaveLength(1)

      yield* Scope.close(scope, Exit.void)
      expect(yield* background.active).toEqual([])
      // A late completion after disposal is a no-op.
      yield* orphaned
    }),
  )

  it.live("uses the Location registry when the plugin service activates the plugin", () =>
    Effect.gen(function* () {
      const directory = yield* tmpdirScoped()
      const locations = yield* LocationServiceMap.Service
      const context = yield* locations.contextEffect(
        Location.Ref.make({ directory: AbsolutePath.make(directory.path) }),
      )
      const plugins = Context.get(context, Plugin.Service)
      const hooks = Context.get(context, PluginHooks.Service)
      const background = Context.get(context, PluginBackground.Service)
      const handles = yield* Queue.unbounded<Effect.Effect<void>>()

      const plugin = define({
        id: "test.location.background",
        effect: (ctx) =>
          ctx.session.hook("experimental.idle", (event) =>
            Effect.gen(function* () {
              const task = yield* ctx.background
                .register({ sessionID: event.sessionID, description: "Location worker" })
                .pipe(Effect.orDie)
              yield* Queue.offer(handles, task.complete)
            }),
          ),
      })

      yield* plugins.activate([{ ...plugin, revision: "1" }])
      yield* hooks.trigger("session", "experimental.idle", { sessionID, background: [] })
      const complete = yield* Queue.take(handles)
      expect(yield* background.active).toMatchObject([{ sessionID, description: "Location worker" }])

      yield* complete
      expect(yield* background.active).toEqual([])

      // Deactivating the plugin closes its activation scope and removes unfinished tasks.
      yield* hooks.trigger("session", "experimental.idle", { sessionID, background: [] })
      yield* Queue.take(handles)
      expect(yield* background.active).toHaveLength(1)
      yield* plugins.activate([])
      expect(yield* background.active).toEqual([])
    }),
  )
})

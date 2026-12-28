import { expect } from "bun:test"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { AbsolutePath } from "@opencode/core/schema"
import { Context, Effect, Layer } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { makePluginTestLayer } from "./fixture"

// Each Location builds its own pending set, like the real service keeps them in memory per Location.
const permission = Layer.effect(
  Permission.Service,
  Effect.sync(() => {
    const pending = new Map<Permission.ID, Permission.Request>()
    return Permission.Service.of({
      close: Effect.void,
      ask: (input) =>
        Effect.sync(() => {
          const id = input.id ?? Permission.ID.create()
          pending.set(id, { id, sessionID: input.sessionID, action: input.action, resources: input.resources })
          return { id, effect: "ask" as const }
        }),
      assert: () => Effect.void,
      assertEditable: () => Effect.undefined,
      assertNotDenied: () => Effect.void,
      allows: () => Effect.succeed(false),
      reply: (input) => Effect.sync(() => void pending.delete(input.requestID)),
      get: (id) => Effect.sync(() => pending.get(id)),
      forSession: (sessionID) =>
        Effect.sync(() => Array.from(pending.values()).filter((request) => request.sessionID === sessionID)),
      list: () => Effect.sync(() => Array.from(pending.values())),
      nested: () => Effect.void,
      scopedGrants: () => Effect.void,
      grant: () => Effect.void,
      granted: () => Effect.succeed([]),
    })
  }),
)

const it = testEffect(makePluginTestLayer(permission))

it.live("plugins read and reply to pending permissions in the Location that owns the session", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const locations = yield* LocationServiceMap.Service
    const own = yield* Permission.Service
    const ref = Location.Ref.make({ directory: AbsolutePath.make((yield* tmpdirScoped()).path) })
    const owner = Context.get(yield* locations.contextEffect(ref), Permission.Service)
    expect(owner).not.toBe(own)

    const host = yield* PluginHost.make(plugins, "test")
    const session = yield* host.session.create({ title: "Other location", location: ref })
    const asked = yield* owner.ask({ sessionID: session.id, action: "probe", resources: ["x"] })

    expect((yield* host.permission.list({ sessionID: session.id })).map((request) => request.id)).toEqual([asked.id])
    expect(yield* host.permission.get({ sessionID: session.id, requestID: asked.id })).toMatchObject({
      id: asked.id,
      sessionID: session.id,
    })
    yield* host.permission.reply({ sessionID: session.id, requestID: asked.id, decision: "once" })
    expect(yield* owner.forSession(session.id)).toEqual([])
  }),
)

it.live("listing pending permissions does not boot a Location that isn't loaded", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const locations = yield* LocationServiceMap.Service
    const ref = Location.Ref.make({ directory: AbsolutePath.make((yield* tmpdirScoped()).path) })

    const host = yield* PluginHost.make(plugins, "test")
    const session = yield* host.session.create({ title: "Idle location", location: ref })
    expect(yield* locations.has(ref)).toBe(false)

    expect(yield* host.permission.list({ sessionID: session.id })).toEqual([])
    expect(yield* locations.has(ref)).toBe(false)
  }),
)

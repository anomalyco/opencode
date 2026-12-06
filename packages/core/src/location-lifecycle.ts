export * as LocationLifecycle from "./location-lifecycle.js"

import { Context, Deferred, Effect, Layer, Scope, Stream } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LocationEvent } from "@opencode/schema/location-event"
import { Bus } from "./bus.js"
import { Form } from "./form.js"
import { Location } from "./location.js"
import { LocationServiceMap } from "./location-service-map.js"
import { Permission } from "./permission.js"
import { Project } from "./project.js"
import { Rpc } from "./rpc.js"
import { SessionEvent } from "./session/event.js"
import { InteractionSettlement } from "./session/interaction-settlement.js"

const durableSessionEventTypes: ReadonlySet<string> = new Set(
  SessionEvent.DurableDefinitions.map((definition) => definition.type),
)
const locationKey = (ref: Location.Ref) => `${ref.directory}\0${ref.workspaceID ?? ""}`

interface DurableDispatcher {
  readonly listeners: Map<string, Set<() => Effect.Effect<void>>>
  unsubscribe: Bus.Unsubscribe | undefined
}

// One bus listener per Bus instance routes durable session events by canonical Location key in O(1),
// avoiding L listener invocations and L canonicalizations when L Locations are loaded.
const dispatchers = new WeakMap<Bus.Interface, DurableDispatcher>()

function subscribeDurable(bus: Bus.Interface, id: string, handler: () => Effect.Effect<void>) {
  return Effect.acquireRelease(
    Effect.gen(function* () {
      const existing = dispatchers.get(bus)
      const dispatcher: DurableDispatcher = existing ?? { listeners: new Map(), unsubscribe: undefined }
      if (!existing) dispatchers.set(bus, dispatcher)
      while (!dispatcher.unsubscribe) {
        const unsubscribe = yield* bus.listen((event) => {
          if (!event.location || !event.durable || !durableSessionEventTypes.has(event.type)) return Effect.void
          const handlers =
            dispatcher.listeners.get(locationKey(event.location)) ??
            dispatcher.listeners.get(locationKey(LocationServiceMap.canonical(event.location)))
          if (!handlers || handlers.size === 0) return Effect.void
          if (handlers.size === 1) {
            const first = handlers.values().next()
            return first.done ? Effect.void : first.value()
          }
          return Effect.forEach(Array.from(handlers), (run) => run(), { discard: true })
        })
        if (!dispatcher.unsubscribe) {
          dispatcher.unsubscribe = unsubscribe
          break
        }
        yield* unsubscribe
      }
      const bucket = dispatcher.listeners.get(id) ?? new Set()
      bucket.add(handler)
      dispatcher.listeners.set(id, bucket)
      return dispatcher
    }),
    (dispatcher) =>
      Effect.suspend(() => {
        const bucket = dispatcher.listeners.get(id)
        if (bucket) {
          bucket.delete(handler)
          if (bucket.size === 0) dispatcher.listeners.delete(id)
        }
        if (dispatcher.listeners.size > 0 || !dispatcher.unsubscribe) return Effect.void
        const unsubscribe = dispatcher.unsubscribe
        dispatcher.unsubscribe = undefined
        return unsubscribe
      }),
  )
}

export class Service extends Context.Service<
  Service,
  {
    readonly isClosed: () => boolean
    readonly shutdown: Effect.Effect<void>
    /** Completes once shutdown has run. Long-lived holders release the Location on it so its scope can close. */
    readonly awaitShutdown: Effect.Effect<void>
    /** Keeps the idle sweep from evicting the Location for the calling scope, for open client connections. */
    readonly retain: Effect.Effect<void, never, Scope.Scope>
    readonly isRetained: () => boolean
  }
>()("@opencode/LocationLifecycle") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const location = yield* Location.Service
    const permission = yield* Permission.Service
    const forms = yield* Form.Service
    const rpc = yield* Rpc.Service
    const project = yield* Project.Service
    const scope = yield* Effect.scope
    const self = LocationServiceMap.canonical(
      Location.Ref.make({ directory: location.directory, workspaceID: location.workspaceID }),
    )
    yield* project.activate(location.project.id)
    // Listeners run inside publish; keep the write and its Project event off that path.
    const activate = project.activate(location.project.id, { forkIn: scope })
    yield* subscribeDurable(bus, locationKey(self), () => activate)
    // A Session that moves away must not leave its forms and permission requests behind in this
    // Location: the session-scoped routes resolve the new Location and cannot settle them. The Bus
    // routes session.moved to both the source and the destination, so the destination skips its
    // own settlement and keeps interactions created there after the move. Deletes stay with the
    // Form and Permission layers, which own those caches.
    yield* bus.subscribe(SessionEvent.Moved).pipe(
      Stream.runForEach((event) => {
        const destination = LocationServiceMap.canonical(event.data.location)
        if (destination.directory === self.directory && destination.workspaceID === self.workspaceID) return Effect.void
        return InteractionSettlement.settle({ sessionID: event.data.sessionID, forms, permission })
      }),
      Effect.forkScoped({ startImmediately: true }),
    )
    let closed = false
    let retained = 0
    const done = yield* Deferred.make<void>()
    const shutdown = Effect.suspend(() => {
      if (closed) return Deferred.await(done)
      closed = true
      return Effect.gen(function* () {
        yield* permission.close
        yield* forms.close
        yield* rpc.close
        yield* bus.publish(
          LocationEvent.Shutdown,
          {},
          {
            location: Location.Ref.make({ directory: location.directory, workspaceID: location.workspaceID }),
          },
        )
      }).pipe(Effect.ensuring(Deferred.succeed(done, undefined)))
    }).pipe(Effect.uninterruptible)
    return Service.of({
      isClosed: () => closed,
      shutdown,
      awaitShutdown: Deferred.await(done),
      retain: Effect.acquireRelease(
        Effect.sync(() => {
          retained++
        }),
        () =>
          Effect.sync(() => {
            retained--
          }),
      ),
      isRetained: () => retained > 0,
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, Location.node, Permission.node, Project.node, Form.node, Rpc.node],
})

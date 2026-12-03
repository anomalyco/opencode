import { describe, expect } from "bun:test"
import { Context, Deferred, Effect, Fiber, Layer, Scope } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Database } from "@opencode/core/database/database"
import { Bus } from "@opencode/core/bus"
import { Instance } from "@opencode/core/instance/service"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunCoordinator } from "@opencode/core/session/run-coordinator"
import { SessionStore } from "@opencode/core/session/store"
import { SessionEnvironment } from "@opencode/core/session/environment"
import { LocationServiceMap } from "@opencode/core/location-services"
import { testEffect } from "./lib/effect"
import { eventually } from "./lib/eventually"
import { globalProjectNode } from "./lib/project"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"

const closed: Session.ID[] = []
const transportScopes = new Set<Scope.Scope>()
const transport = Layer.effect(
  SessionModelTransport.Service,
  Effect.gen(function* () {
    const scope = yield* Scope.Scope
    transportScopes.add(scope)
    yield* Effect.addFinalizer(() => Effect.sync(() => transportScopes.delete(scope)))
    return SessionModelTransport.Service.of({
      bind: () => ({ execute: () => Effect.die("Unexpected WebSocket execution") }),
      close: (sessionID) => Effect.sync(() => closed.push(sessionID)),
      closeAll: Effect.void,
    })
  }),
)
const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      SessionEnvironment.node,
      Session.node,
      Instance.node,
      LocationServiceMap.node,
    ]),
    [
      Project.node.replace(globalProjectNode),
      SessionExecution.node.replace(SessionExecution.noopLayer),
      SessionModelTransport.node.replace(transport),
      offlineModels,
    ],
  ),
)

class ExecutionControl extends Context.Service<
  ExecutionControl,
  {
    started: Deferred.Deferred<void>
    cleanupStarted: Deferred.Deferred<void>
    cleanupGate: Deferred.Deferred<void>
    successorStarted: Deferred.Deferred<void>
    runs: number
  }
>()("test/SessionRemove/ExecutionControl") {}

const executionControl = Layer.effect(
  ExecutionControl,
  Effect.gen(function* () {
    return {
      started: yield* Deferred.make<void>(),
      cleanupStarted: yield* Deferred.make<void>(),
      cleanupGate: yield* Deferred.make<void>(),
      successorStarted: yield* Deferred.make<void>(),
      runs: 0,
    }
  }),
)

// Mirrors the production coordinator so a wake admitted during cleanup starts a successor.
const execution = Layer.effect(
  SessionExecution.Service,
  Effect.gen(function* () {
    const control = yield* ExecutionControl
    const coordinator = yield* SessionRunCoordinator.make<Session.ID, never>({
      drain: () =>
        Effect.sync(() => ++control.runs).pipe(
          Effect.flatMap((run) => {
            if (run === 1)
              return Deferred.succeed(control.started, undefined).pipe(
                Effect.andThen(Effect.never),
                Effect.onInterrupt(() =>
                  Deferred.succeed(control.cleanupStarted, undefined).pipe(
                    Effect.andThen(Deferred.await(control.cleanupGate)),
                  ),
                ),
              )
            return Deferred.succeed(control.successorStarted, undefined).pipe(Effect.andThen(Effect.never))
          }),
        ),
    })
    return SessionExecution.Service.of({
      active: coordinator.active,
      isActive: coordinator.isActive,
      resume: coordinator.run,
      wake: coordinator.wake,
      interrupt: (sessionID, options) =>
        options?.final ? coordinator.close(sessionID) : coordinator.interrupt(sessionID),
      awaitIdle: coordinator.awaitIdle,
    })
  }),
)

const itWithExecution = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      SessionEnvironment.node,
      Session.node,
      SessionExecution.node,
      Instance.node,
      LocationServiceMap.node,
    ]),
    [
      Project.node.replace(globalProjectNode),
      SessionExecution.node.replace(execution.pipe(Layer.provide(executionControl))),
      SessionModelTransport.node.replace(transport),
      offlineModels,
    ],
  ).pipe(Layer.provideMerge(executionControl)),
)

describe("Session.remove", () => {
  it.effect("removes a session and its children", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const location = Location.Ref.make({ directory: AbsolutePath.make(temporary.path) })
      const session = yield* Session.Service
      const parent = yield* session.create({ location })
      const child = yield* session.create({ parentID: parent.id })
      yield* session.environment({ sessionID: parent.id, variables: { SESSION_ENV: "parent" } })
      yield* session.environment({ sessionID: child.id, variables: { SESSION_ENV: "child" } })
      const locations = yield* LocationServiceMap.Service
      yield* Effect.acquireRelease(locations.contextEffect(location), () => locations.invalidate(location))
      closed.length = 0

      yield* session.remove(parent.id)

      expect((yield* session.list()).data).toEqual([])
      expect(closed).toEqual([parent.id, child.id])
      const environments = yield* SessionEnvironment.Service
      expect(yield* environments.get(parent.id)).toBeUndefined()
      expect(yield* environments.get(child.id)).toBeUndefined()
      expect(yield* Effect.result(session.get(parent.id))).toMatchObject({ _tag: "Failure" })
      expect(yield* Effect.result(session.get(child.id))).toMatchObject({ _tag: "Failure" })
    }),
  )

  it.live("removes unloaded sessions and children without initializing an instance", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const sessions = yield* Session.Service
      const locations = yield* LocationServiceMap.Service
      const parent = yield* sessions.create({
        location: Location.Ref.make({ directory: AbsolutePath.make(temporary.path) }),
      })
      const child = yield* sessions.create({ parentID: parent.id })
      closed.length = 0
      expect(yield* locations.keys).toEqual([])

      yield* sessions.remove(parent.id)

      expect(closed).toEqual([parent.id, child.id])
      expect(transportScopes.size).toBe(1)
      expect(yield* locations.keys).toEqual([])
      expect((yield* sessions.list()).data).toEqual([])
    }),
  )

  itWithExecution.effect("does not start work admitted while remove waits for the interrupted execution", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const location = Location.Ref.make({ directory: AbsolutePath.make(temporary.path) })
      const session = yield* Session.Service
      const execution = yield* SessionExecution.Service
      const control = yield* ExecutionControl
      const created = yield* session.create({ location })

      const running = yield* execution.resume(created.id).pipe(Effect.forkScoped)
      yield* Deferred.await(control.started)
      const removing = yield* session.remove(created.id).pipe(Effect.forkScoped)
      yield* Deferred.await(control.cleanupStarted)

      // A second client's prompt is rejected while DELETE waits out the interrupted turn.
      expect(yield* Effect.result(session.prompt({ sessionID: created.id, text: "bravo" }))).toMatchObject({
        _tag: "Failure",
        failure: { _tag: "Session.ClosedError", sessionID: created.id },
      })
      // Even a wake that reaches the deleting execution during cleanup must not start a successor.
      yield* execution.wake(created.id)
      yield* Deferred.succeed(control.cleanupGate, undefined)

      const outcome = yield* Effect.raceFirst(
        Fiber.await(removing).pipe(Effect.as("removed" as const)),
        Deferred.await(control.successorStarted).pipe(Effect.as("successor" as const)),
      )
      expect(outcome).toBe("removed")
      expect(control.runs).toBe(1)
      yield* Fiber.await(running).pipe(Effect.ignore)
    }),
    20_000,
  )

  itWithExecution.live(
    "finishes removal in the background when the request is interrupted",
    () =>
      Effect.gen(function* () {
        const temporary = yield* tmpdirScoped()
        const location = Location.Ref.make({ directory: AbsolutePath.make(temporary.path) })
        const session = yield* Session.Service
        const execution = yield* SessionExecution.Service
        const control = yield* ExecutionControl
        const created = yield* session.create({ location })

        yield* execution.resume(created.id).pipe(Effect.forkScoped)
        yield* Deferred.await(control.started)
        const removing = yield* session.remove(created.id).pipe(Effect.forkScoped)
        yield* Deferred.await(control.cleanupStarted)

        // The client gives up while DELETE waits for cleanup. The request must stop waiting,
        // but deletion must still finish instead of leaving the process-local close marks behind.
        const cancelling = yield* Fiber.interrupt(removing).pipe(Effect.forkScoped)
        const outcome = yield* Effect.raceFirst(
          Fiber.await(removing).pipe(Effect.as("stopped" as const)),
          Effect.sleep("500 millis").pipe(Effect.as("waiting" as const)),
        )
        yield* Deferred.succeed(control.cleanupGate, undefined)
        expect(outcome).toBe("stopped")
        yield* eventually(session.list(), (value) => value.data.length === 0)
        yield* Fiber.await(cancelling).pipe(Effect.ignore)
      }),
    20_000,
  )

  it.effect("fails when the session does not exist", () =>
    Effect.gen(function* () {
      const session = yield* Session.Service
      const sessionID = Session.ID.make("ses_missing")

      expect(yield* Effect.result(session.remove(sessionID))).toMatchObject({
        _tag: "Failure",
        failure: { _tag: "Session.NotFoundError", sessionID },
      })
    }),
  )
})

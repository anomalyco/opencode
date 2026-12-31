import type { FileSystem } from "@opencode/core/filesystem"
import { describe, expect } from "bun:test"
import path from "path"
import { chmod, mkdir, readdir, rm, symlink } from "fs/promises"
import { Cause, Context, Deferred, Duration, Effect, Exit, Fiber, Layer, LayerMap, Queue } from "effect"
import { Worktree } from "@opencode/schema/worktree"
import { Workspace } from "@opencode/schema/workspace"
import { asc } from "drizzle-orm"
import { Automation } from "@opencode/schema/automation"
import { AutomationTable } from "@opencode/core/automation/sql"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Instance } from "@opencode/core/instance"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import type { LocationServices } from "@opencode/core/location-services"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionDoorbell } from "@opencode/core/session/doorbell"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionMove } from "@opencode/core/session/move"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionQuestion } from "@opencode/core/session/question"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionQuestionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Agent } from "@opencode/schema/agent"
import { Form } from "@opencode/schema/form"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { globalProjectNode } from "./lib/project"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionStore.node, Session.node]),
    [Project.node.replace(globalProjectNode), SessionExecution.node.replace(SessionExecution.noopLayer), offlineModels],
  ),
)
const itWithActiveExecution = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      SessionExecution.node,
      Session.node,
    ]),
    [
      Project.node.replace(globalProjectNode),
      LocationServiceMap.node.replace(
        Layer.effect(
          LocationServiceMap.Service,
          makeLocationServiceMap(
            (ref: Location.Ref) =>
              Layer.merge(
                LayerNode.compile(Location.boundNode(ref), {
                  replacements: [Project.node.replace(globalProjectNode), offlineModels],
                }),
                Layer.succeed(SessionRunner.Service, { drain: () => Effect.never }),
              ) as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>,
          ),
        ),
      ),
    ],
  ),
)
const unavailableLocations = Layer.effect(
  LocationServiceMap.Service,
  makeLocationServiceMap(
    () =>
      Layer.effectDiscard(Effect.die(new Error("broken location"))) as unknown as Layer.Layer<
        LocationServices,
        FileSystem.DirectoryNotFoundError
      >,
  ),
)
const itWithUnavailableDestination = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionStore.node, Session.node]),
    [
      Project.node.replace(globalProjectNode),
      SessionExecution.node.replace(SessionExecution.noopLayer),
      LocationServiceMap.node.replace(unavailableLocations),
    ],
  ),
)
const itWithExecution = testEffect(
  AppNodeBuilder.build(LayerNode.group([Session.node, SessionExecution.node]), [
    Global.node.replace(tempGlobalLayer),
    offlineModels,
  ]),
)
const closedTransports: Session.ID[] = []
const itWithModelTransport = testEffect(
  AppNodeBuilder.build(LayerNode.group([Session.node, SessionExecution.node]), [
    Global.node.replace(tempGlobalLayer),
    SessionExecution.node.replace(SessionExecution.noopLayer),
    SessionModelTransport.node.replace(
      Layer.succeed(
        SessionModelTransport.Service,
        SessionModelTransport.Service.of({
          context: () => Context.empty(),
          close: (sessionID) => Effect.sync(() => void closedTransports.push(sessionID)),
          closeAll: Effect.void,
        }),
      ),
    ),
    offlineModels,
  ]),
)
// Windows does not enforce POSIX mode bits, and root can traverse mode-000 directories.
const itWithPermissions =
  process.platform === "win32" || process.getuid?.() === 0 ? itWithExecution.live.skip : itWithExecution.live
const itWithInstance = testEffect(Layer.empty)
const sourceProbe = (options: { execution?: boolean } = {}) =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const source = AbsolutePath.make(path.join(tmp.path, "source"))
    const destination = AbsolutePath.make(tmp.path)
    yield* Effect.promise(() => mkdir(source))
    const probes = yield* Queue.unbounded<Deferred.Deferred<void>>()
    const context = yield* Layer.build(
      AppNodeBuilder.build(LayerNode.group([Session.node, Bus.node, SessionExecution.node]), [
        Global.node.replace(tempGlobalLayer),
        ...(options.execution ? [] : [SessionExecution.node.replace(SessionExecution.noopLayer)]),
        offlineModels,
        Instance.node.replace(
          makeGlobalNode({
            service: Instance.Service,
            deps: [LocationServiceMap.node],
            layer: Layer.effect(
              Instance.Service,
              Effect.gen(function* () {
                const locations = yield* LocationServiceMap.Service
                return Instance.Service.of({
                  provide: (session) => (effect) =>
                    Effect.gen(function* () {
                      if (session.location.directory === source) {
                        const release = yield* Deferred.make<void>()
                        yield* Queue.offer(probes, release)
                        yield* Deferred.await(release)
                      }
                      return yield* effect.pipe(Effect.provide(locations.get(session.location)))
                    }),
                })
              }),
            ),
          }),
        ),
      ]),
    )
    return {
      source,
      destination,
      probes,
      session: Context.get(context, Session.Service),
      bus: Context.get(context, Bus.Service),
      execution: Context.get(context, SessionExecution.Service),
    }
  })

describe("Session.move", () => {
  itWithInstance.live("moves through the bound service without depending on the Session facade", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const directory = AbsolutePath.make(tmp.path)
      const context = yield* Layer.build(
        AppNodeBuilder.build(LayerNode.group([SessionMove.node, SessionStore.node, Bus.node, Project.node]), [
          Global.node.replace(tempGlobalLayer),
          Project.node.replace(globalProjectNode),
          SessionExecution.node.replace(SessionExecution.noopLayer),
          offlineModels,
        ]),
      )
      const moves = Context.get(context, SessionMove.Service)
      const store = Context.get(context, SessionStore.Service)
      const bus = Context.get(context, Bus.Service)
      const projects = Context.get(context, Project.Service)
      const sessionID = Session.ID.create()

      // Call outside the construction context: the service owns all of its dependencies.
      expect(yield* moves.move({ sessionID, directory }).pipe(Effect.flip)).toEqual(
        new Session.NotFoundError({ sessionID }),
      )
      yield* projects.resolve(directory)
      yield* bus.publish(SessionEvent.Created, {
        sessionID,
        slug: "move-service",
        version: "test",
        projectID: Project.ID.global,
        location: Location.Ref.make({ directory: AbsolutePath.make(path.join(tmp.path, "missing")) }),
      })
      yield* moves.move({ sessionID, directory })
      expect(yield* store.get(sessionID)).toMatchObject({
        location: { directory },
        projectID: Project.ID.global,
      })
    }),
  )

  itWithInstance.live("delegates to the provided move service", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const directory = AbsolutePath.make(tmp.path)
      const rejection = new Session.DestinationUnavailableError({ directory })
      const context = yield* Layer.build(
        AppNodeBuilder.build(Session.node, [
          Global.node.replace(tempGlobalLayer),
          Project.node.replace(globalProjectNode),
          SessionExecution.node.replace(SessionExecution.noopLayer),
          SessionMove.node.replace(Layer.succeed(SessionMove.Service, { move: () => Effect.fail(rejection) })),
          offlineModels,
        ]),
      )
      const sessions = Context.get(context, Session.Service)
      const created = yield* sessions.create({ location: Location.Ref.make({ directory }) })

      expect(yield* sessions.move({ sessionID: created.id, directory }).pipe(Effect.flip)).toBe(rejection)
      expect(yield* sessions.inbox(created.id)).toEqual([])
    }),
  )

  for (const broken of [false, true]) {
    itWithExecution.live(
      `moves an idle session from ${broken ? "broken" : "healthy"} source configuration`,
      () =>
        Effect.gen(function* () {
          const tmp = yield* tmpdirScoped()
          const source = AbsolutePath.make(path.join(tmp.path, "source"))
          const destination = AbsolutePath.make(path.join(tmp.path, "destination"))
          yield* Effect.promise(() => Promise.all([mkdir(source), mkdir(destination)]))
          if (broken)
            yield* Effect.promise(() =>
              Bun.write(path.join(source, "opencode.json"), JSON.stringify({ instructions: ["{file:.}"] })),
            )
          const session = yield* Session.Service
          const execution = yield* SessionExecution.Service
          const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })

          yield* session.move({ sessionID: created.id, directory: destination })
          yield* execution.awaitIdle(created.id)

          expect((yield* session.get(created.id)).location.directory).toBe(destination)
          expect(yield* session.inbox(created.id)).toEqual([])
        }),
      { timeout: 15_000 },
    )
  }

  itWithModelTransport.live(
    "closes the model transport when applying an idle move",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const source = AbsolutePath.make(path.join(tmp.path, "source"))
        const destination = AbsolutePath.make(path.join(tmp.path, "destination"))
        yield* Effect.promise(() => Promise.all([mkdir(source), mkdir(destination)]))
        const session = yield* Session.Service
        const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })
        closedTransports.length = 0

        yield* session.move({ sessionID: created.id, directory: destination })

        expect((yield* session.get(created.id)).location.directory).toBe(destination)
        expect(closedTransports).toEqual([created.id])
      }),
    { timeout: 15_000 },
  )

  itWithPermissions(
    "recovers an idle session from an unreadable source directory",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const source = AbsolutePath.make(path.join(tmp.path, "source"))
        const destination = AbsolutePath.make(path.join(tmp.path, "destination"))
        yield* Effect.promise(() => Promise.all([mkdir(source), mkdir(destination)]))
        const session = yield* Session.Service
        const execution = yield* SessionExecution.Service
        const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })
        yield* Effect.addFinalizer(() => Effect.promise(() => chmod(source, 0o755)))
        yield* Effect.promise(() => chmod(source, 0o000))
        expect(
          yield* Effect.promise(() =>
            readdir(source).then(
              () => false,
              () => true,
            ),
          ),
        ).toBe(true)

        yield* session.move({ sessionID: created.id, directory: destination })
        yield* execution.awaitIdle(created.id)

        expect((yield* session.get(created.id)).location.directory).toBe(destination)
        expect(yield* session.inbox(created.id)).toEqual([])
      }),
    { timeout: 15_000 },
  )

  for (const broken of [false, true]) {
    itWithInstance.live(
      `moves an idle session directly with a ${broken ? "broken" : "healthy"} discovery-disabled selected instance`,
      () =>
        Effect.gen(function* () {
          const tmp = yield* tmpdirScoped()
          const source = Location.Ref.make({ directory: AbsolutePath.make(path.join(tmp.path, "source")) })
          const destination = AbsolutePath.make(path.join(tmp.path, "destination"))
          yield* Effect.promise(() => Promise.all([mkdir(source.directory), mkdir(destination)]))
          const config = JSON.stringify({ instructions: ["{file:.}"] })
          if (!broken) yield* Effect.promise(() => Bun.write(path.join(source.directory, "opencode.json"), config))
          const selectedID = Session.ID.create()
          const replacements: LayerNode.Replacements = [
            Global.node.replace(tempGlobalLayer),
            SessionExecution.node.replace(SessionExecution.noopLayer),
            offlineModels,
            Instance.node.replace(
              makeGlobalNode({
                service: Instance.Service,
                deps: [LocationServiceMap.node],
                layer: Layer.effect(
                  Instance.Service,
                  Effect.gen(function* () {
                    const locations = yield* LocationServiceMap.Service
                    const privateInstances = yield* LayerMap.make(
                      () =>
                        Instance.layer(source, {
                          discovery: false,
                          replacements: [
                            ...bindings,
                            ...(broken
                              ? [Config.node.replace(Layer.effect(Config.Service, Effect.die("broken config")))]
                              : []),
                          ],
                        }),
                      { idleTimeToLive: Duration.infinity },
                    )
                    const selector = Instance.Service.of({
                      provide: (session) =>
                        Effect.provide(
                          session.id === selectedID && session.location.directory === source.directory
                            ? privateInstances.get(session.id)
                            : locations.get(session.location),
                        ),
                    })
                    const bindings: LayerNode.Replacements = [
                      ...replacements,
                      Instance.node.replace(Layer.succeed(Instance.Service, selector)),
                      LocationServiceMap.node.replace(Layer.succeed(LocationServiceMap.Service, locations)),
                    ]
                    return selector
                  }),
                ),
              }),
            ),
          ]
          const context = yield* Layer.build(AppNodeBuilder.build(Session.node, replacements))
          const session = Context.get(context, Session.Service)
          const created = yield* session.create({ id: selectedID, location: source })
          const pending = yield* session.synthetic({
            sessionID: created.id,
            text: "Keep pending",
            delivery: "queue",
            resume: false,
          })

          yield* session.move({ sessionID: created.id, directory: destination, delivery: "queue" })

          expect((yield* session.get(created.id)).location.directory).toBe(destination)
          expect(yield* session.inbox(created.id)).toEqual([pending])
        }),
      { timeout: 15_000 },
    )
  }

  for (const interrupt of ["source", "caller"] as const) {
    itWithInstance.live(`does not recover or enqueue a move when the ${interrupt} interrupts the probe`, () =>
      Effect.gen(function* () {
        const fixture = yield* sourceProbe()
        const created = yield* fixture.session.create({ location: Location.Ref.make({ directory: fixture.source }) })
        const pending = yield* fixture.session.synthetic({ sessionID: created.id, text: "Keep pending", resume: false })
        const moving = yield* fixture.session
          .move({ sessionID: created.id, directory: fixture.destination })
          .pipe(Effect.forkScoped)
        const release = yield* Queue.take(fixture.probes)

        if (interrupt === "source") yield* Deferred.interrupt(release)
        if (interrupt === "caller") yield* Fiber.interrupt(moving)
        const exit = yield* Fiber.await(moving)

        expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBe(true)
        expect((yield* fixture.session.get(created.id)).location.directory).toBe(fixture.source)
        expect(yield* fixture.session.inbox(created.id)).toEqual([pending])
      }).pipe(Effect.timeout("5 seconds")),
    )
  }

  itWithInstance.live("does not recover if execution starts during the source probe", () =>
    Effect.gen(function* () {
      const fixture = yield* sourceProbe({ execution: true })
      const created = yield* fixture.session.create({ location: Location.Ref.make({ directory: fixture.source }) })
      const moving = yield* fixture.session
        .move({ sessionID: created.id, directory: fixture.destination })
        .pipe(Effect.forkScoped)
      const release = yield* Queue.take(fixture.probes)

      yield* fixture.execution.wake(created.id)
      // The real coordinator now owns execution; its separate instance acquisition stays suspended.
      yield* Queue.take(fixture.probes)
      expect(yield* fixture.execution.isActive(created.id)).toBe(true)
      yield* Deferred.die(release, new Error("source unavailable"))
      yield* Fiber.join(moving)

      expect((yield* fixture.session.get(created.id)).location.directory).toBe(fixture.source)
      expect(yield* fixture.session.inbox(created.id)).toMatchObject([{ type: "move", delivery: "steer" }])
      expect(yield* fixture.execution.isActive(created.id)).toBe(true)
      yield* fixture.execution.interrupt(created.id)
      yield* fixture.execution.awaitIdle(created.id)
    }).pipe(Effect.timeout("5 seconds")),
  )

  itWithInstance.live(
    "recovers a missing source without initializing its instance and retains destination workspace identity",
    () =>
      Effect.gen(function* () {
        const fixture = yield* sourceProbe()
        const created = yield* fixture.session.create({
          location: Location.Ref.make({ directory: fixture.source, workspaceID: Workspace.ID.create() }),
        })
        yield* Effect.promise(() => rm(fixture.source, { recursive: true }))
        const workspaceID = Workspace.ID.create()

        yield* fixture.session.move({ sessionID: created.id, directory: fixture.destination, workspaceID })

        expect((yield* fixture.session.get(created.id)).location).toEqual(
          Location.Ref.make({ directory: fixture.destination, workspaceID }),
        )
        expect(yield* fixture.session.inbox(created.id)).toEqual([])
        expect(yield* Queue.size(fixture.probes)).toBe(0)
      }).pipe(Effect.timeout("5 seconds")),
  )

  for (const changed of ["directory", "workspace"] as const) {
    itWithInstance.live(`allows inbox cancellation during a source probe and rejects stale ${changed} recovery`, () =>
      Effect.gen(function* () {
        const fixture = yield* sourceProbe()
        const created = yield* fixture.session.create({ location: Location.Ref.make({ directory: fixture.source }) })
        const pending = yield* fixture.session.synthetic({
          sessionID: created.id,
          text: "Cancel pending",
          resume: false,
        })
        const moving = yield* fixture.session
          .move({ sessionID: created.id, directory: fixture.destination })
          .pipe(Effect.exit, Effect.forkScoped)
        const release = yield* Queue.take(fixture.probes)

        yield* fixture.session.cancelInbox({ sessionID: created.id, inboxID: pending.id }).pipe(
          Effect.timeout("2 seconds"),
          Effect.onError(() => Deferred.interrupt(release)),
        )
        expect(yield* fixture.session.inbox(created.id)).toEqual([])
        expect(moving.pollUnsafe()).toBeUndefined()
        const location = Location.Ref.make({
          directory: changed === "directory" ? fixture.destination : fixture.source,
          workspaceID: changed === "workspace" ? Workspace.ID.create() : undefined,
        })
        yield* fixture.bus.publish(SessionEvent.Moved, {
          sessionID: created.id,
          location,
          projectID: created.projectID,
        })
        yield* Deferred.die(release, new Error("source unavailable"))
        expect(Exit.isSuccess(yield* Fiber.join(moving))).toBe(true)

        expect((yield* fixture.session.get(created.id)).location).toEqual(location)
        expect(yield* fixture.session.inbox(created.id)).toMatchObject([
          { type: "move", payload: { location: { directory: fixture.destination } } },
        ])
      }).pipe(Effect.timeout("5 seconds")),
    )
  }

  itWithUnavailableDestination.effect("rejects an unavailable destination before admitting the move", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const session = yield* Session.Service
          const source = AbsolutePath.make(path.join(tmp.path, "source"))
          const destination = AbsolutePath.make(path.join(tmp.path, "destination"))
          yield* Effect.promise(() => Promise.all([mkdir(source), mkdir(destination)]))
          const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })

          const error = yield* session.move({ sessionID: created.id, directory: destination }).pipe(Effect.flip)

          expect(error).toEqual(new Session.DestinationUnavailableError({ directory: destination }))
          expect((yield* session.get(created.id)).location.directory).toBe(source)
          expect(yield* session.inbox(created.id)).toEqual([])
        }),
      ),
    ),
  )

  it.effect("applies a move immediately when the source directory no longer exists", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const session = yield* Session.Service
          const bus = yield* Bus.Service
          const destination = AbsolutePath.make(tmp.path)
          const source = AbsolutePath.make(path.join(tmp.path, "source"))
          yield* Effect.promise(() => mkdir(source))
          const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })
          const pending = yield* session.synthetic({
            sessionID: created.id,
            text: "Keep queued",
            delivery: "queue",
            resume: false,
          })
          yield* bus.publish(SessionEvent.InboxEnqueued, {
            inboxID: SessionMessage.ID.create(),
            sessionID: created.id,
            item: {
              type: "move",
              payload: {
                location: Location.Ref.make({ directory: destination }),
                projectID: Project.ID.global,
              },
              delivery: "steer",
            },
          })
          yield* Effect.promise(() => rm(source, { recursive: true }))

          yield* session.move({ sessionID: created.id, directory: destination })

          expect((yield* session.get(created.id)).location.directory).toBe(destination)
          expect(yield* session.inbox(created.id)).toEqual([pending])

          // A second idle move is applied directly instead of parking another move row.
          yield* session.move({ sessionID: created.id, directory: destination })
          expect(yield* session.inbox(created.id)).toEqual([pending])

          yield* Effect.promise(() => mkdir(path.join(tmp.path, "other")))
          const steered = yield* session.create({
            location: Location.Ref.make({ directory: AbsolutePath.make(path.join(tmp.path, "other")) }),
          })
          yield* session.move({ sessionID: steered.id, directory: destination, delivery: "queue" })
          expect((yield* session.get(steered.id)).location.directory).toBe(destination)
          expect(yield* session.inbox(steered.id)).toEqual([])
        }),
      ),
    ),
  )

  // Windows needs elevated rights to create directory symlinks.
  ;(process.platform === "win32" ? it.effect.skip : it.effect)(
    "resolves a destination reached through a symlinked parent",
    () =>
      tmpdirScoped().pipe(
        Effect.flatMap((tmp) =>
          Effect.gen(function* () {
            const session = yield* Session.Service
            const source = AbsolutePath.make(path.join(tmp.path, "source"))
            const destination = AbsolutePath.make(path.join(tmp.path, "real", "dest"))
            yield* Effect.promise(() => mkdir(source))
            yield* Effect.promise(() => mkdir(destination, { recursive: true }))
            yield* Effect.promise(() => symlink(path.join(tmp.path, "real"), path.join(tmp.path, "link")))
            const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })
            yield* Effect.promise(() => rm(source, { recursive: true }))

            yield* session.move({
              sessionID: created.id,
              directory: AbsolutePath.make(path.join(tmp.path, "link", "dest")),
            })

            expect((yield* session.get(created.id)).location.directory).toBe(destination)
          }),
        ),
      ),
  )

  for (const removed of [false, true]) {
    it.effect(`moves children from the ${removed ? "removed" : "same"} source with their parent`, () =>
      tmpdirScoped().pipe(
        Effect.flatMap((tmp) =>
          Effect.gen(function* () {
            const session = yield* Session.Service
            const bus = yield* Bus.Service
            const source = AbsolutePath.make(path.join(tmp.path, "source"))
            const other = AbsolutePath.make(path.join(tmp.path, "other"))
            const destination = AbsolutePath.make(tmp.path)
            yield* Effect.promise(() => Promise.all([mkdir(source), mkdir(other)]))
            const parent = yield* session.create({ location: Location.Ref.make({ directory: source }) })
            const child = yield* session.create({ parentID: parent.id })
            const grandchild = yield* session.create({ parentID: child.id })
            const elsewhere = yield* session.create({ parentID: parent.id })
            yield* bus.publish(SessionEvent.Moved, {
              sessionID: elsewhere.id,
              location: Location.Ref.make({ directory: other }),
              projectID: Project.ID.global,
            })
            if (removed) yield* Effect.promise(() => rm(source, { recursive: true }))

            yield* session.move({ sessionID: parent.id, directory: destination })

            for (const id of [parent.id, child.id, grandchild.id]) {
              expect((yield* session.get(id)).location.directory).toBe(destination)
              expect(yield* session.inbox(id)).toEqual([])
            }
            expect((yield* session.get(elsewhere.id)).location.directory).toBe(other)
            expect(yield* session.inbox(elsewhere.id)).toEqual([])
          }),
        ),
      ),
    )
  }

  itWithInstance.live("queues moves and blocks reverts during a question owned by another server", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const source = AbsolutePath.make(tmp.path)
      const destination = AbsolutePath.make((yield* tmpdirScoped()).path)
      const context = yield* Layer.build(
        AppNodeBuilder.build(LayerNode.group([Session.node, SessionStore.node, Bus.node, Database.node]), [
          Database.node.replace(Database.configured({ path: path.join(tmp.path, "sessions.db") })),
          Global.node.replace(tempGlobalLayer),
          Project.node.replace(globalProjectNode),
          offlineModels,
        ]),
      )
      const session = Context.get(context, Session.Service)
      const db = Context.get(context, Database.Service).db
      const sessionID = (yield* session.create({ location: { directory: source } })).id
      const assistantMessageID = SessionMessage.ID.create()
      yield* Context.get(context, SessionStore.Service).claim(sessionID)
      yield* Context.get(context, Bus.Service).publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID,
        agent: Agent.ID.make("build"),
        model: { id: Model.ID.make("test"), providerID: Provider.ID.make("test") },
        started: 0,
      })
      const form: Form.Info = {
        id: Form.ID.create(),
        sessionID,
        title: "Question",
        fields: [{ key: "q0", type: "string" }],
      }
      yield* SessionQuestion.create(db, form, assistantMessageID, "call_1")
      yield* db.update(SessionQuestionTable).set({ owner: "peer" }).run()
      const stage = session.revert.stage({ sessionID, messageID: assistantMessageID, files: false })
      const busy = { _tag: "Session.BusyError", sessionID }
      expect(yield* Effect.flip(stage)).toMatchObject(busy)
      expect(yield* Effect.flip(session.revert.clear(sessionID))).toMatchObject(busy)
      expect(yield* Effect.flip(session.revert.commit(sessionID))).toMatchObject(busy)
      yield* session.move({ sessionID, directory: destination })
      expect((yield* session.active).has(sessionID)).toBe(false)
      expect(yield* SessionDoorbell.peek(db, sessionID)).toBe(true)
      expect((yield* session.get(sessionID)).location.directory).toBe(source)
      expect(yield* session.inbox(sessionID)).toMatchObject([
        { type: "move", payload: { location: { directory: destination } } },
      ])
      expect(yield* SessionQuestion.list(db, sessionID)).toEqual([form])
    }),
  )

  itWithActiveExecution.live("defers an active move when the source directory no longer exists", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const session = yield* Session.Service
          const execution = yield* SessionExecution.Service
          const source = AbsolutePath.make(path.join(tmp.path, "source"))
          const destination = AbsolutePath.make(tmp.path)
          yield* Effect.promise(() => mkdir(source))
          const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })

          // Hold real execution open so the move cannot be consumed before admission is checked.
          yield* execution.wake(created.id)
          expect(yield* execution.isActive(created.id)).toBe(true)
          yield* Effect.promise(() => rm(source, { recursive: true }))

          yield* session.move({ sessionID: created.id, directory: destination })

          expect((yield* session.get(created.id)).location.directory).toBe(source)
          expect(yield* session.inbox(created.id)).toMatchObject([
            {
              type: "move",
              delivery: "steer",
              payload: { location: { directory: destination } },
            },
          ])
          expect(yield* execution.isActive(created.id)).toBe(true)

          yield* execution.interrupt(created.id)
          yield* execution.awaitIdle(created.id)
        }),
      ),
    ),
  )

  it.effect("keeps a moved session out of its former directory's new identity", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const session = yield* Session.Service
          const bus = yield* Bus.Service
          const previous = AbsolutePath.make(path.join(tmp.path, "previous"))
          const destination = AbsolutePath.make(tmp.path)
          const created = yield* session.create({ location: Location.Ref.make({ directory: previous }) })

          // Moves are admitted through the inbox and applied by the drain;
          // publish the applied move directly since execution is a no-op here.
          yield* bus.publish(SessionEvent.Moved, {
            sessionID: created.id,
            location: Location.Ref.make({ directory: destination }),
            projectID: Project.ID.global,
          })
          // The former directory becomes a project after the session left it.
          yield* bus.publish(Worktree.Event.Resolved, {
            projectID: Project.ID.make("adopting"),
            directory: previous,
            previous: Project.ID.global,
          })

          expect(yield* session.get(created.id)).toMatchObject({
            projectID: Project.ID.global,
            location: { directory: destination },
            subpath: undefined,
          })
        }),
      ),
    ),
  )

  it.effect("moves the session's automations to its new project", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const session = yield* Session.Service
          const bus = yield* Bus.Service
          const { db } = yield* Database.Service
          const source = AbsolutePath.make(path.join(tmp.path, "source"))
          const created = yield* session.create({ location: Location.Ref.make({ directory: source }) })
          const other = yield* session.create({ location: Location.Ref.make({ directory: source }) })
          const automation = (id: string, sessionID: Session.ID, action: Automation.Action) => ({
            id: Automation.ID.make(id),
            // Automations have no project foreign key, so a stand-in for the session's former project is enough.
            project_id: Project.ID.make("previous"),
            session_id: sessionID,
            directory: source,
            name: id,
            trigger: { type: "at" as const, at: "2030-01-01T00:00:00Z" },
            tz: "UTC",
            action,
          })
          const code = { type: "code" as const, code: "return" }
          yield* db
            .insert(AutomationTable)
            .values([
              automation("aut_code", created.id, code),
              automation("aut_other", other.id, code),
              automation("aut_self", created.id, { type: "prompt", prompt: "Run", to: { session: created.id } }),
              // A prompt to another session runs in that session's project, so the creator moving does not move it.
              automation("aut_target", created.id, { type: "prompt", prompt: "Run", to: { session: other.id } }),
            ])
            .run()
            .pipe(Effect.orDie)

          const destination = Project.ID.global
          yield* bus.publish(SessionEvent.Moved, {
            sessionID: created.id,
            location: Location.Ref.make({ directory: AbsolutePath.make(path.join(tmp.path, "destination")) }),
            projectID: destination,
          })

          expect(
            yield* db
              .select({ id: AutomationTable.id, projectID: AutomationTable.project_id })
              .from(AutomationTable)
              .orderBy(asc(AutomationTable.id))
              .all()
              .pipe(Effect.orDie),
          ).toEqual([
            { id: Automation.ID.make("aut_code"), projectID: destination },
            { id: Automation.ID.make("aut_other"), projectID: Project.ID.make("previous") },
            { id: Automation.ID.make("aut_self"), projectID: destination },
            { id: Automation.ID.make("aut_target"), projectID: Project.ID.make("previous") },
          ])
        }),
      ),
    ),
  )
})

describe("Session.move home expansion", () => {
  const isolated = testEffect(Layer.empty)
  // `~\` is the native form on Windows; elsewhere both spellings are `~/`.
  for (const separator of new Set(["/", path.sep]))
    isolated.live(`expands a destination written as ~${separator}dest`, () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const home = path.join(tmp.path, "home")
        const destination = path.join(home, "dest")
        yield* Effect.promise(() => mkdir(destination, { recursive: true }))
        const context = yield* Layer.build(
          AppNodeBuilder.build(LayerNode.group([SessionMove.node, SessionStore.node, Bus.node, Project.node]), [
            Global.node.replace(
              Global.layerWith({
                home,
                data: path.join(tmp.path, "data"),
                cache: path.join(tmp.path, "cache"),
                config: path.join(tmp.path, "config"),
                state: path.join(tmp.path, "state"),
                tmp: path.join(tmp.path, "tmp"),
                bin: path.join(tmp.path, "cache", "bin"),
                log: path.join(tmp.path, "data", "log"),
                repos: path.join(tmp.path, "data", "repos"),
              }),
            ),
            Project.node.replace(globalProjectNode),
            SessionExecution.node.replace(SessionExecution.noopLayer),
            offlineModels,
          ]),
        )
        const moves = Context.get(context, SessionMove.Service)
        const store = Context.get(context, SessionStore.Service)
        const bus = Context.get(context, Bus.Service)
        yield* Context.get(context, Project.Service).resolve(AbsolutePath.make(destination))
        const sessionID = Session.ID.create()
        yield* bus.publish(SessionEvent.Created, {
          sessionID,
          slug: "move-home",
          version: "test",
          projectID: Project.ID.global,
          location: Location.Ref.make({ directory: AbsolutePath.make(path.join(tmp.path, "source")) }),
        })

        yield* moves.move({ sessionID, directory: AbsolutePath.make(`~${separator}dest`) })
        expect((yield* store.get(sessionID))?.location.directory).toBe(AbsolutePath.make(destination))
      }),
    )
})

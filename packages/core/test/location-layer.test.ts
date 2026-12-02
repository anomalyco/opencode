import type { FileSystem } from "@opencode/core/filesystem"
import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Event } from "@opencode/schema/config"
import { Money } from "@opencode/schema/money"
import {
  Context,
  DateTime,
  Deferred,
  Duration,
  Effect,
  Equal,
  Exit,
  Fiber,
  Layer,
  Logger,
  Option,
  Scope,
  Stream,
} from "effect"
import { TestClock } from "effect/testing"
import { Agent } from "@opencode/core/agent"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { LocationServiceMap, buildLocationServiceMap, type LocationServices } from "@opencode/core/location-services"
import { LocationActivity } from "@opencode/core/location-activity"
import { Location } from "@opencode/core/location"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { Config } from "@opencode/core/config"
import { LocationWatcher } from "@opencode/core/filesystem/location-watcher"
import { Plugin } from "@opencode/core/plugin"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Model } from "@opencode/core/model"
import { Project } from "@opencode/core/project"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { Workspace } from "@opencode/core/workspace"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { tmpdir, tmpdirScoped } from "./fixture/tmpdir"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { testEffect } from "./lib/effect"
import { toolDefinitions } from "./lib/tool"
import { Database } from "../src/database/database"
import { Bus } from "../src/bus"
import { Reference } from "../src/reference"
import { Tool } from "../src/tool"
import { makeLocationServiceMap } from "./fixture/location-service-map"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, LocationServiceMap.node]), [
    Global.node.replace(tempGlobalLayer),
    offlineModels,
  ]),
)
const activityLocations = Layer.effect(
  LocationServiceMap.Service,
  makeLocationServiceMap(
    (ref) =>
      // LocationActivity reads each location's config during its sweep.
      // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
      Layer.merge(
        Layer.succeed(
          Location.Service,
          Location.Service.of({
            directory: ref.directory,
            workspaceID: ref.workspaceID,
            project: { id: Project.ID.global, directory: ref.directory, canonical: ref.directory },
          }),
        ),
        Config.testLayer(),
      ) as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>,
    { idleTimeToLive: Duration.infinity },
  ),
)
const itWithActivity = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, LocationServiceMap.node, LocationActivity.node]), [
    LocationServiceMap.node.replace(activityLocations),
  ]),
)

describe("LocationServiceMap", () => {
  for (const failure of ["file", "permissions"] as const) {
    for (const invalidate of [false, true]) {
      // The file-path fixture boots on Windows rather than failing during
      // discovery. Windows does not enforce POSIX directory modes, and root bypasses them.
      const test =
        (failure === "file" && process.platform === "win32") ||
        (failure === "permissions" && (process.platform === "win32" || process.getuid?.() === 0))
          ? it.live.skip
          : it.live
      test(`retries after repairing ${failure}${invalidate ? " with explicit invalidation" : ""}`, () =>
        Effect.gen(function* () {
          const dir = yield* tmpdirScoped()
          const directory = path.join(dir.path, "repaired")
          const ref = Location.Ref.make({ directory: AbsolutePath.make(directory) })
          const locations = yield* LocationServiceMap.Service
          const load = Location.Service.pipe(Effect.provide(locations.get(ref)), Effect.scoped)

          if (failure === "file") yield* Effect.promise(() => fs.writeFile(directory, "file"))
          if (failure === "permissions") {
            yield* Effect.promise(() => fs.mkdir(directory, { mode: 0o000 }))
            yield* Effect.addFinalizer(() => Effect.promise(() => fs.chmod(directory, 0o755)))
          }
          const first = yield* Effect.exit(load)
          expect(Exit.isFailure(first)).toBe(true)
          if (!invalidate) expect(yield* locations.contextEffectOption(ref).pipe(Effect.scoped)).toEqual(Option.none())

          if (failure === "file") {
            yield* Effect.promise(() => fs.rm(directory))
            yield* Effect.promise(() => fs.mkdir(directory))
          }
          if (failure === "permissions") yield* Effect.promise(() => fs.chmod(directory, 0o755))
          expect((yield* Effect.promise(() => fs.stat(directory))).isDirectory()).toBe(true)
          if (invalidate) yield* locations.invalidate(ref)
          const repaired = yield* Effect.exit(load)
          expect(Exit.isSuccess(repaired)).toBe(true)
          // A successful graph remains cached after its last borrower releases.
          expect(yield* load).toBe(yield* repaired)
        }))
    }
  }

  for (const failure of ["file", "missing"] as const) {
    // A file-path Location boots on Windows; the missing directory covers it there.
    const test = failure === "file" && process.platform === "win32" ? it.live.skip : it.live
    test(`keeps the repaired graph after concurrent ${failure} failures release`, () =>
      Effect.gen(function* () {
        const dir = yield* tmpdirScoped()
        const directory = path.join(dir.path, "concurrent")
        const ref = Location.Ref.make({ directory: AbsolutePath.make(directory) })
        const locations = yield* LocationServiceMap.Service
        if (failure === "file") yield* Effect.promise(() => fs.writeFile(directory, "file"))

        const scopes = yield* Effect.forEach(Array.from({ length: 8 }), () =>
          Effect.acquireRelease(Scope.make(), (scope) => Scope.close(scope, Exit.void)),
        )
        const failures = yield* Effect.forEach(
          scopes,
          (scope) => locations.contextEffect(ref).pipe(Scope.provide(scope), Effect.exit),
          { concurrency: "unbounded" },
        )
        expect(failures.every(Exit.isFailure)).toBe(true)
        if (failure === "file") yield* Effect.promise(() => fs.rm(directory))
        yield* Effect.promise(() => fs.mkdir(directory))
        const repaired = yield* locations.contextEffect(ref)

        yield* Effect.forEach(scopes, (scope) => Scope.close(scope, Exit.void))
        expect(yield* locations.contextEffect(ref)).toBe(repaired)
        expect(Option.getOrThrow(yield* locations.contextEffectOption(ref))).toBe(repaired)
      }))
  }

  for (const disposition of ["retry", "invalidate", "interrupt"] as const) {
    testEffect(Layer.empty).live(
      disposition === "invalidate"
        ? "does not let an invalidated boot failure evict its replacement"
        : disposition === "interrupt"
          ? "finishes a failed boot after its acquisition scopes close"
          : "shares a failed boot across acquisition APIs and retries",
      () =>
        Effect.gen(function* () {
          const entered = yield* Deferred.make<void>()
          const release = yield* Deferred.make<void>()
          const builds = { started: 0 }
          const finalized: number[] = []
          const layer = AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, LocationServiceMap.node]), [
            Global.node.replace(tempGlobalLayer),
            offlineModels,
            LocationWatcher.node.replace(
              LocationWatcher.node.mapLayer((layer) =>
                layer.pipe(
                  Layer.tap(() =>
                    Effect.gen(function* () {
                      const build = ++builds.started
                      yield* Effect.addFinalizer(() => Effect.sync(() => finalized.push(build)))
                      if (build !== 1) return
                      yield* Deferred.succeed(entered, undefined)
                      yield* Deferred.await(release)
                      yield* Effect.die("first boot failed")
                    }),
                  ),
                ),
              ),
            ),
          ])
          yield* Effect.gen(function* () {
            const dir = yield* tmpdirScoped()
            const ref = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
            const locations = yield* LocationServiceMap.Service
            const first = yield* locations.contextEffect(ref).pipe(Effect.scoped, Effect.exit, Effect.forkScoped)
            yield* Effect.addFinalizer(() => Deferred.succeed(release, undefined))
            yield* Deferred.await(entered)
            const scope = yield* Effect.acquireRelease(Scope.make(), (scope) => Scope.close(scope, Exit.void))
            const second = yield* Location.Service.pipe(
              Effect.provide(locations.get(ref)),
              Effect.exit,
              Effect.forkScoped({ startImmediately: true }),
            )
            const third = yield* locations
              .contextEffectOption(ref)
              .pipe(Scope.provide(scope), Effect.exit, Effect.forkScoped({ startImmediately: true }))
            if (disposition === "invalidate") yield* locations.invalidate(ref)
            if (disposition === "interrupt") {
              yield* Fiber.interrupt(first)
              yield* Fiber.interrupt(second)
              yield* Scope.close(scope, Exit.void)
            }
            const replacement = disposition === "invalidate" ? yield* locations.contextEffect(ref) : undefined
            yield* Deferred.succeed(release, undefined)
            if (disposition !== "interrupt") {
              expect(Exit.isFailure(yield* Fiber.join(first))).toBe(true)
              expect(Exit.isFailure(yield* Fiber.join(second))).toBe(true)
            }
            expect(Exit.isFailure(yield* Fiber.join(third).pipe(Effect.timeout("2 seconds")))).toBe(true)
            expect(finalized).toEqual([1])
            expect(builds.started).toBe(disposition === "invalidate" ? 2 : 1)
            const recovered = yield* locations.contextEffect(ref)
            if (replacement) expect(recovered).toBe(replacement)
            yield* Scope.close(scope, Exit.void)
            expect(yield* locations.contextEffect(ref)).toBe(recovered)
            expect(builds.started).toBe(2)
          }).pipe(Effect.provide(layer))
          expect(finalized).toEqual([1, 2])
        }),
    )
  }

  testEffect(Layer.empty).live("closes every location concurrently on shutdown, including borrowed ones", () =>
    Effect.gen(function* () {
      const count = 3
      const closing = { started: 0 }
      const allClosing = yield* Deferred.make<void>()
      const overlapped: boolean[] = []
      const layer = AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, LocationServiceMap.node]), [
        Global.node.replace(tempGlobalLayer),
        offlineModels,
        LocationWatcher.node.replace(
          LocationWatcher.node.mapLayer((layer) =>
            layer.pipe(
              Layer.tap(() =>
                Effect.addFinalizer(() =>
                  Effect.gen(function* () {
                    if (++closing.started === count) yield* Deferred.succeed(allClosing, undefined)
                    // Sequential teardown would leave this finalizer waiting alone.
                    const waited = yield* Deferred.await(allClosing).pipe(Effect.timeoutOption("5 seconds"))
                    overlapped.push(Option.isSome(waited))
                  }),
                ),
              ),
            ),
          ),
        ),
      ])
      const dirs = yield* Effect.forEach(Array.from({ length: count }), () => tmpdirScoped())
      const borrow = yield* Scope.make()
      yield* Effect.gen(function* () {
        const locations = yield* LocationServiceMap.Service
        const refs = dirs.map((dir) => Location.Ref.make({ directory: AbsolutePath.make(dir.path) }))
        yield* Effect.forEach(refs.slice(1), (ref) => locations.contextEffect(ref).pipe(Effect.scoped))
        yield* locations.contextEffect(refs[0]).pipe(Scope.provide(borrow))
      }).pipe(Effect.provide(layer))
      expect(overlapped).toEqual(Array.from({ length: count }, () => true))
      yield* Scope.close(borrow, Exit.void)
    }),
  )

  itWithActivity.effect("does not refresh lifetime from inferred Session routing", () =>
    Effect.gen(function* () {
      const locations = yield* LocationServiceMap.Service
      const bus = yield* Bus.Service
      const ref = Location.Ref.make({ directory: AbsolutePath.make("/project") })
      const sessionID = Session.ID.make("ses_routing_activity")
      yield* Location.Service.pipe(Effect.provide(locations.get(ref)), Effect.scoped)
      yield* bus.publish(SessionEvent.Created, {
        sessionID,
        location: ref,
        projectID: Project.ID.global,
        slug: "routing",
        version: "test",
      })
      yield* TestClock.adjust("59 minutes")
      const event = yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID })
      expect(event).not.toHaveProperty("location")
      yield* TestClock.adjust("2 minutes")
      expect(yield* locations.keys).toEqual([])
    }),
  )

  itWithActivity.effect("refreshes lifetime from Session events only", () =>
    Effect.gen(function* () {
      const locations = yield* LocationServiceMap.Service
      const bus = yield* Bus.Service
      const ref = Location.Ref.make({ directory: AbsolutePath.make("/project") })
      const sessionID = Session.ID.make("ses_location_activity")
      const read = Location.Service.pipe(Effect.provide(locations.get(ref)), Effect.scoped)

      yield* read
      yield* TestClock.adjust("59 minutes")
      yield* bus.publish(Provider.Event.Updated, {}, { location: ref })
      yield* bus.publish(Model.Event.Updated, {}, { location: ref })
      yield* TestClock.adjust("2 minutes")
      expect(yield* locations.keys).toEqual([])

      yield* read
      yield* bus.publish(SessionEvent.Execution.Started, { sessionID }, { location: ref })
      yield* TestClock.adjust("59 minutes")
      yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID }, { location: ref })
      yield* TestClock.adjust("1 minute")
      expect(yield* locations.keys).toEqual([ref])
      yield* TestClock.adjust("59 minutes")
      expect(yield* locations.keys).toEqual([])
    }),
  )

  for (const holder of ["stays", "releases on shutdown"] as const)
    it.effect(
      `warns when a borrower ${holder === "stays" ? "still holds" : "lets go of"} an invalidated location`,
      () => {
        const warnings: unknown[] = []
        const logger = Logger.map(Logger.formatStructured, (entry) => {
          if (entry.level === "WARN") warnings.push(entry.message)
        })
        return Effect.gen(function* () {
          const dir = yield* tmpdirScoped()
          const ref = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
          const locations = yield* LocationServiceMap.Service
          const borrow = yield* Scope.make()
          const context = yield* locations.contextEffect(ref).pipe(Scope.provide(borrow))
          if (holder === "releases on shutdown")
            yield* Context.get(context, LocationLifecycle.Service).awaitShutdown.pipe(
              Effect.andThen(Scope.close(borrow, Exit.void)),
              Effect.forkScoped,
            )

          yield* locations.invalidate(ref)
          yield* Effect.yieldNow
          yield* TestClock.adjust("30 seconds")
          expect(warnings).toEqual(
            holder === "stays"
              ? [["location still held after shutdown", { directory: dir.path, workspaceID: undefined, holders: 1 }]]
              : [],
          )
          yield* Scope.close(borrow, Exit.void)
        }).pipe(Effect.provide(Logger.layer([logger])))
      },
    )

  it.live("keeps a workspace location admitted when its directory does not exist locally", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((dir) =>
        Effect.gen(function* () {
          const locations = yield* LocationServiceMap.Service
          const directory = AbsolutePath.make(path.join(dir.path, "workspace-only"))
          const workspaceRef = Location.Ref.make({ directory, workspaceID: Workspace.ID.make("wrk_liveness") })
          const localRef = Location.Ref.make({ directory })

          // The directory only exists inside the workspace, so neither liveness
          // nor boot may consult the local filesystem: the full location graph
          // must construct and the entry must survive release instead of being
          // evicted by a zero idle time-to-live.
          const location = yield* Location.Service.pipe(Effect.provide(locations.get(workspaceRef)), Effect.scoped)
          expect(location.directory).toBe(directory)
          expect(yield* locations.keys).toEqual([workspaceRef])

          // A local ref with the same missing directory is dropped after its
          // boot failure so a retry can rebuild it.
          yield* Location.Service.pipe(Effect.provide(locations.get(localRef)), Effect.scoped, Effect.exit)
          expect(yield* locations.keys).toEqual([workspaceRef])
        }),
      ),
    ),
  )

  it.live("routes located events only to their location", () =>
    Effect.acquireRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      (dirs) => Effect.promise(() => Promise.all(dirs.map((dir) => dir[Symbol.asyncDispose]())).then(() => undefined)),
    ).pipe(
      Effect.flatMap(([first, second]) =>
        Effect.scoped(
          Effect.gen(function* () {
            const locations = yield* LocationServiceMap.Service
            const bus = yield* Bus.Service
            const firstRef = Location.Ref.make({ directory: AbsolutePath.make(first.path) })
            const secondRef = Location.Ref.make({ directory: AbsolutePath.make(second.path) })
            const firstContext = yield* locations.contextEffect(firstRef)
            const secondContext = yield* locations.contextEffect(secondRef)
            const received = { first: 0, second: 0 }
            yield* bus.subscribe(Event.Updated).pipe(
              Stream.runForEach(() => Effect.sync(() => received.first++)),
              Effect.provideContext(firstContext),
              Effect.forkScoped({ startImmediately: true }),
            )
            yield* bus.subscribe(Event.Updated).pipe(
              Stream.runForEach(() => Effect.sync(() => received.second++)),
              Effect.provideContext(secondContext),
              Effect.forkScoped({ startImmediately: true }),
            )
            yield* Effect.sleep("10 millis")

            yield* bus.publish(Event.Updated, {}, { location: firstRef })
            yield* Effect.sleep("10 millis")

            expect(received).toEqual({ first: 1, second: 0 })
          }),
        ),
      ),
    ),
  )

  it.live("normalizes equivalent refs to one cached location graph", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((dir) =>
        Effect.scoped(
          Effect.gen(function* () {
            const locations = yield* LocationServiceMap.Service
            const directory = AbsolutePath.make(dir.path)
            const alternate = AbsolutePath.make(directory.replaceAll("\\", "/"))
            const absent = Location.Ref.make({ directory: alternate })
            const present = Location.Ref.make({ directory, workspaceID: undefined })
            // The two shapes are not structurally Equal: own-key sets differ.
            expect(Object.keys(absent)).toEqual(["directory"])
            expect(Object.keys(present)).toEqual(["directory", "workspaceID"])
            expect(Equal.equals(absent, present)).toBe(false)
            if (process.platform === "win32") expect(absent.directory).not.toBe(present.directory)

            expect(yield* locations.contextEffectOption(absent)).toEqual(Option.none())
            expect(yield* locations.keys).toHaveLength(0)

            const first = yield* locations.contextEffect(absent)
            expect(yield* locations.contextEffect(present)).toBe(first)
            expect(Option.getOrThrow(yield* locations.contextEffectOption(absent))).toBe(first)
            expect(Option.getOrThrow(yield* locations.contextEffectOption(present))).toBe(first)
            expect(yield* locations.keys).toEqual([Location.Ref.make({ directory, workspaceID: undefined })])

            const variants = [
              `${directory}${path.sep}`,
              `${directory}${path.sep}${path.sep}`,
              `${path.dirname(directory)}${path.sep}${path.sep}${path.basename(directory)}`,
              `${directory}${path.sep}.${path.sep}child${path.sep}..${path.sep}`,
            ]
            for (const variant of variants) {
              const ref = Location.Ref.make({ directory: AbsolutePath.make(variant) })
              expect(LocationServiceMap.canonical(ref).directory).toBe(directory)
              expect(yield* locations.contextEffect(ref)).toBe(first)
            }
            expect(yield* locations.keys).toHaveLength(1)
            const root = path.parse(directory).root
            expect(
              LocationServiceMap.canonical(Location.Ref.make({ directory: AbsolutePath.make(root) })).directory,
            ).toBe(AbsolutePath.make(root))

            // Invalidating with the shape opposite to the one that booted must evict.
            yield* locations.invalidate(present)
            expect(yield* locations.contextEffectOption(absent)).toEqual(Option.none())
            expect(yield* locations.contextEffectOption(present)).toEqual(Option.none())
            expect(yield* locations.keys).toHaveLength(0)
          }),
        ),
      ),
    ),
  )

  it.live("isolates provider state by location", () =>
    Effect.acquireRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      (dirs) => Effect.promise(() => Promise.all(dirs.map((dir) => dir[Symbol.asyncDispose]())).then(() => undefined)),
    ).pipe(
      Effect.flatMap(([blocked, allowed]) =>
        Effect.gen(function* () {
          const update = (directory: string, providerID: Provider.ID) =>
            Effect.gen(function* () {
              yield* Reference.Service
              const providers = yield* Provider.Service
              yield* providers.transform((editor) => editor.update(providerID, () => {}))
              const plugins = yield* Plugin.Service
              yield* plugins.awaitActivation
              const registry = yield* Tool.Service
              return {
                providers: yield* providers.all(),
                tools: yield* toolDefinitions(registry),
              }
            }).pipe(
              Effect.scoped,
              Effect.provide(
                LocationServiceMap.Service.get(Location.Ref.make({ directory: AbsolutePath.make(directory) })),
              ),
            )

          const blockedID = Provider.ID.make("blocked-location")
          const allowedID = Provider.ID.make("allowed-location")
          const blockedState = yield* update(blocked.path, blockedID)
          expect(blockedState.providers.some((provider) => provider.id === blockedID)).toBe(true)
          expect(blockedState.providers.some((provider) => provider.id === allowedID)).toBe(false)
          // Code Mode and media generation depend on the bundled catalog (usable image and video models), not the location.
          const media = ["generate_image", "generate_video"]
          const builtIn = (name: string) => name !== "execute" && !media.includes(name)
          const blockedTools = blockedState.tools.map((tool) => tool.name)
          expect(blockedTools.filter(builtIn).sort()).toEqual([
            "edit",
            "glob",
            "grep",
            "patch",
            "question",
            "read",
            "shell",
            "skill",
            "subagent",
            "webfetch",
            "websearch",
            "write",
          ])
          const allowedState = yield* update(allowed.path, allowedID)
          expect(allowedState.providers.some((provider) => provider.id === allowedID)).toBe(true)
          expect(allowedState.providers.some((provider) => provider.id === blockedID)).toBe(false)
          const allowedTools = allowedState.tools.map((tool) => tool.name)
          expect(blockedTools.includes("execute")).toBe(allowedTools.includes("execute"))
          media.forEach((name) => expect(allowedTools.includes(name)).toBe(blockedTools.includes(name)))
          expect(allowedTools.filter(builtIn).sort()).toEqual([
            "edit",
            "glob",
            "grep",
            "patch",
            "question",
            "read",
            "shell",
            "skill",
            "subagent",
            "webfetch",
            "websearch",
            "write",
          ])
        }),
      ),
    ),
  )

  it.live("allows the built-in Plan agent to be disabled", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((dir) =>
        Effect.gen(function* () {
          yield* Effect.promise(() =>
            fs.writeFile(
              path.join(dir.path, "opencode.json"),
              JSON.stringify({ agents: { plan: { disabled: true } } }),
            ),
          )
          yield* Effect.gen(function* () {
            const plugins = yield* Plugin.Service
            yield* plugins.awaitActivation
            const agents = yield* Agent.Service
            expect(yield* agents.get(Agent.ID.make("plan"))).toBeUndefined()
          }).pipe(
            Effect.provide(
              LocationServiceMap.Service.get(Location.Ref.make({ directory: AbsolutePath.make(dir.path) })),
            ),
          )
        }),
      ),
    ),
  )

  it.live("rejects an unavailable selected model during location model resolution", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((dir) =>
        Effect.gen(function* () {
          const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
          yield* Effect.promise(() =>
            fs.writeFile(
              path.join(dir.path, "opencode.json"),
              JSON.stringify({
                providers: {
                  unavailable: {
                    name: "Unavailable",
                    package: "test-provider",
                    models: { chat: { disabled: true } },
                  },
                },
              }),
            ),
          )
          const failure = yield* Effect.gen(function* () {
            const modelState = yield* Model.Service
            const models = yield* SessionRunnerModel.Service
            return yield* models.resolve(
              Session.Info.make({
                id: Session.ID.make("ses_unavailable_model"),
                projectID: Project.ID.global,
                title: "test",
                model: {
                  id: Model.ID.make("chat"),
                  providerID: Provider.ID.make("unavailable"),
                },
                cost: Money.USD.zero,
                tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
                time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
                location,
              }),
              modelState.available,
              { kind: "primary", agent: Agent.ID.make("build") },
            )
          }).pipe(Effect.provide(LocationServiceMap.Service.get(location)), Effect.flip)

          expect(failure).toMatchObject({
            _tag: "SessionRunnerModel.ModelUnavailableError",
            providerID: "unavailable",
            modelID: "chat",
          })
        }),
      ),
    ),
  )

  it.live("explains replacements for unavailable legacy provider models", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((dir) =>
        Effect.gen(function* () {
          const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
          for (const [providerID, replacement] of [
            ["azure-cognitive-services", "azure"],
            ["google-vertex-anthropic", "google-vertex"],
          ] as const) {
            const failure = yield* Effect.gen(function* () {
              const modelState = yield* Model.Service
              const models = yield* SessionRunnerModel.Service
              return yield* models.resolve(
                Session.Info.make({
                  id: Session.ID.make(`ses_removed_${providerID}`),
                  projectID: Project.ID.global,
                  title: "test",
                  model: {
                    id: Model.ID.make("chat"),
                    providerID: Provider.ID.make(providerID),
                  },
                  cost: Money.USD.zero,
                  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
                  time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
                  location,
                }),
                modelState.available,
                { kind: "primary", agent: Agent.ID.make("build") },
              )
            }).pipe(Effect.provide(LocationServiceMap.Service.get(location)), Effect.flip)

            expect(failure).toMatchObject({
              _tag: "SessionRunnerModel.ModelUnavailableError",
              providerID,
              modelID: "chat",
            })
            expect(failure.message).toBe(
              `Model unavailable: ${providerID}/chat. This provider has been deprecated; use ${replacement}/chat instead.`,
            )
          }
        }),
      ),
    ),
  )

  it.live("preserves the selected catalog identity when the package model id differs", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((dir) =>
        Effect.gen(function* () {
          const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
          const resolved = yield* Effect.gen(function* () {
            const providers = yield* Provider.Service
            const modelState = yield* Model.Service
            yield* providers.transform((editor) => {
              editor.update(Provider.ID.make("aliased"), (provider) => {
                provider.package = "@opencode/ai/providers/openai"
              })
              editor.models.update(Provider.ID.make("aliased"), Model.ID.make("fast"), (model) => {
                // Catalog id and package model id intentionally differ, like gpt-5.5-fast -> gpt-5.5.
                model.modelID = Model.ID.make("base")
                model.variants = [{ id: Model.VariantID.make("high") }]
              })
            })
            const models = yield* SessionRunnerModel.Service
            return yield* models.resolve(
              Session.Info.make({
                id: Session.ID.make("ses_aliased_model"),
                projectID: Project.ID.global,
                title: "test",
                model: {
                  id: Model.ID.make("fast"),
                  providerID: Provider.ID.make("aliased"),
                  variant: Model.VariantID.make("high"),
                },
                cost: Money.USD.zero,
                tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
                time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
                location,
              }),
              modelState.available,
              { kind: "primary", agent: Agent.ID.make("build") },
            )
          }).pipe(Effect.provide(LocationServiceMap.Service.get(location)))

          expect(resolved.ref).toEqual(
            Model.Ref.make({
              id: Model.ID.make("fast"),
              providerID: Provider.ID.make("aliased"),
              variant: Model.VariantID.make("high"),
            }),
          )
          expect(String(resolved.model.id)).toBe("base")
        }),
      ),
    ),
  )

  it.live("lets plugins serve a request with another model from the same provider", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((dir) =>
        Effect.gen(function* () {
          const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
          const router = Provider.ID.make("router")
          const result = yield* Effect.gen(function* () {
            const providers = yield* Provider.Service
            yield* providers.transform((editor) => {
              for (const id of ["router", "other"])
                editor.update(Provider.ID.make(id), (provider) => {
                  provider.package = "@opencode/ai/providers/openai"
                })
              editor.models.update(router, Model.ID.make("auto"), () => {})
              editor.models.update(router, Model.ID.make("hidden"), (model) => {
                model.enabled = false
              })
              editor.models.update(Provider.ID.make("other"), Model.ID.make("hidden"), () => {})
            })
            const seen: unknown[] = []
            const target = { providerID: router }
            const hooks = yield* PluginHooks.Service
            yield* hooks.register("session", "experimental.model.resolve", (event) =>
              Effect.sync(() => {
                seen.push({ kind: event.kind, agent: event.agent, model: event.model.id })
                if (event.model.id === "auto")
                  event.model = Model.Ref.make({ providerID: target.providerID, id: Model.ID.make("hidden") })
              }),
            )
            const modelState = yield* Model.Service
            const models = yield* SessionRunnerModel.Service
            const session = Session.Info.make({
              id: Session.ID.make("ses_routed_model"),
              projectID: Project.ID.global,
              title: "test",
              model: { id: Model.ID.make("auto"), providerID: router },
              cost: Money.USD.zero,
              tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
              time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
              location,
            })
            const resolved = yield* models.resolve(session, modelState.available, {
              kind: "compaction",
              agent: Agent.ID.make("compaction"),
            })
            target.providerID = Provider.ID.make("other")
            const crossed = yield* models
              .resolve(session, modelState.available, { kind: "primary", agent: Agent.ID.make("build") })
              .pipe(Effect.flip)
            return { resolved, crossed, seen }
          }).pipe(Effect.scoped, Effect.provide(LocationServiceMap.Service.get(location)))

          expect(result.seen[0]).toEqual({ kind: "compaction", agent: "compaction", model: "auto" })
          expect(result.resolved.ref).toEqual(Model.Ref.make({ id: Model.ID.make("hidden"), providerID: router }))
          expect(String(result.resolved.model.id)).toBe("hidden")
          // A model from another provider would bypass the selection's credentials and provider hooks.
          expect(result.crossed).toMatchObject({
            _tag: "SessionRunnerModel.ModelUnavailableError",
            providerID: "other",
            modelID: "hidden",
          })
        }),
      ),
    ),
  )

  it.live("fails loudly when a location has zero provider plugins instead of draining silently", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((dir) =>
        Effect.gen(function* () {
          const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
          const errors: unknown[] = []
          const executionFailures: SessionEvent.Execution.Failed[] = []
          const corruptLayer = AppNodeBuilder.build(
            LayerNode.group([Database.node, Bus.node, Session.node, SessionExecution.node, LocationServiceMap.node]),
            [
              Global.node.replace(tempGlobalLayer),
              offlineModels,
              LocationServiceMap.node.replace(
                buildLocationServiceMap([
                  Global.node.replace(tempGlobalLayer),
                  offlineModels,
                  // Simulate a corrupt location where builtin provider plugins never activated.
                  PluginSupervisor.node.replace(Layer.empty),
                ]),
              ),
            ],
          ).pipe(
            Layer.provideMerge(
              Logger.layer([
                Logger.make((entry) => {
                  if (entry.logLevel === "Error") errors.push(entry.message)
                }),
              ]),
            ),
          )

          yield* Effect.gen(function* () {
            const bus = yield* Bus.Service
            const sessions = yield* Session.Service
            const execution = yield* SessionExecution.Service
            yield* bus.project(SessionEvent.Execution.Failed, (event) =>
              Effect.sync(() => void executionFailures.push(event)),
            )

            // Case 1: Zero plugins at all (neither agents nor providers registered).
            const emptySession = yield* sessions.create({
              location,
              model: { providerID: Provider.ID.make("openai"), id: Model.ID.make("gpt-5") },
            })
            yield* sessions.prompt({ sessionID: emptySession.id, text: "hello", resume: false })
            const emptyFailure = yield* execution.resume(emptySession.id).pipe(Effect.flip)
            expect(emptyFailure).toMatchObject({
              _tag: "SessionRunnerModel.NoProvidersError",
              sessionID: emptySession.id,
            })

            // Case 2: An agent exists, but zero provider plugins are registered.
            yield* Effect.gen(function* () {
              const agents = yield* Agent.Service
              yield* agents.transform((editor) => {
                editor.update(Agent.ID.make("build"), (agent) => {
                  agent.mode = "primary"
                })
                editor.default(Agent.ID.make("build"))
              })
            }).pipe(Effect.provide(LocationServiceMap.Service.get(location)))

            const modelSession = yield* sessions.create({
              location,
              model: { providerID: Provider.ID.make("openai"), id: Model.ID.make("gpt-5") },
            })
            yield* sessions.prompt({ sessionID: modelSession.id, text: "hello again", resume: false })
            const modelFailure = yield* execution.resume(modelSession.id).pipe(Effect.flip)
            expect(modelFailure).toMatchObject({
              _tag: "SessionRunnerModel.NoProvidersError",
              sessionID: modelSession.id,
            })
          }).pipe(Effect.provide(corruptLayer), Effect.scoped)

          expect(executionFailures).toHaveLength(2)
          for (const event of executionFailures) {
            expect(event.data.error).toMatchObject({
              type: "provider.no-route",
              message: expect.stringContaining("builtin provider plugins failed to load"),
            })
          }
          expect(
            errors.some((message) =>
              JSON.stringify(message).includes(
                "location has no registered providers; builtin provider plugins are missing",
              ),
            ),
          ).toBe(true)
        }),
      ),
    ),
  )
})

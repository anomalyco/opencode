import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { DateTime, Duration, Effect, Layer, Schema, Stream } from "effect"
import { App } from "@opencode/core/app"
import { ConfigPluginSource } from "@opencode/core/config/plugin/source"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Instance } from "@opencode/core/instance"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-services"
import { KV } from "@opencode/core/kv"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { HomeMemoryPlugin } from "@opencode/core/plugin/home-memory"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionStore } from "@opencode/core/session/store"
import { ProjectTable } from "@opencode/core/project/sql"
import { Project } from "@opencode/core/project"
import { SessionID } from "@opencode/schema/session-id"
import { eq } from "drizzle-orm"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { Reference } from "@opencode/core/reference"
import { AbsolutePath } from "@opencode/core/schema"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Npm } from "@opencode/util/npm"
import { Bus } from "../../src/bus"
import { Database } from "../../src/database/database"
import { tempGlobalLayer } from "../fixture/global"
import { offlineModels } from "../fixture/models"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { makeLocationServiceMap } from "../fixture/location-service-map"

const unexpected = (pkg: string) =>
  Effect.fail(new Npm.InstallFailedError({ add: [pkg], dir: "", cause: new Error(`Unexpected Npm call: ${pkg}`) }))

const instances = makeGlobalNode({
  service: LocationServiceMap.Service,
  layer: Layer.effect(
    LocationServiceMap.Service,
    Effect.gen(function* () {
      const global = yield* Global.Service
      const map = yield* makeLocationServiceMap(
        (ref: Location.Ref) => Instance.layer(ref, { discovery: false, replacements: bindings }),
        { idleTimeToLive: Duration.infinity },
      )
      const bindings: LayerNode.Replacements = [
        App.node.replace(App.configured({ channel: "dev" })),
        Global.node.replace(Layer.succeed(Global.Service, global)),
        offlineModels,
        ConfigPluginSource.node.replace(
          Layer.succeed(
            ConfigPluginSource.Service,
            ConfigPluginSource.Service.of({ operations: () => Effect.succeed([]), changes: () => Stream.never }),
          ),
        ),
        Npm.node.replace(
          Layer.succeed(
            Npm.Service,
            Npm.Service.of({
              add: unexpected,
              resolve: (name) => Effect.succeed({ directory: "", name }),
              check: () => Effect.succeed(false),
              update: unexpected,
              follows: () => Effect.succeed(false),
              reject: () => Effect.succeed(false),
              which: () => Effect.undefined,
            }),
          ),
        ),
        SessionExecution.node.replace(SessionExecution.noopLayer),
        LocationServiceMap.node.replace(Layer.succeed(LocationServiceMap.Service, map)),
        Instance.node.replace(
          Layer.succeed(Instance.Service, { provide: (session) => Effect.provide(map.get(session.location)) }),
        ),
      ]
      return map
    }),
  ),
  deps: [Global.node],
})

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Global.node, Database.node, Bus.node, KV.node, SessionStore.node, SdkPlugins.node, LocationServiceMap.node]),
    [Global.node.replace(tempGlobalLayer), offlineModels, SessionExecution.node.replace(SessionExecution.noopLayer), LocationServiceMap.node.replace(instances)],
  ),
)

const references = (directory: string) =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    return yield* Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      yield* plugins.awaitActivation
      const service = yield* Reference.Service
      const location = yield* Location.Service
      return { list: yield* service.list(), project: location.project.id }
    }).pipe(
      Effect.scoped,
      Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory) }))),
    )
  })

describe("HomeMemoryPlugin", () => {
  it.live("gives sessions across projects the same global memory workspace", () =>
    Effect.gen(function* () {
      const project = yield* tmpdirScoped()
      const homeResult = yield* references(Global.Path.home)
      const projectResult = yield* references(project.path)
      const homeMemory = homeResult.list.find((reference) => reference.name === "memory")
      const projectMemory = projectResult.list.find((reference) => reference.name === "memory")
      const directory = homeMemory?.path ?? ""

      expect(directory.endsWith(path.join("data", "memory"))).toBe(true)
      expect(projectMemory?.path).toBe(homeMemory?.path)
      expect(homeMemory?.description).toContain(path.join(directory, "memory", "projects"))
      expect(homeMemory?.description).toContain(path.join(directory, "scripts"))
      expect(homeMemory?.description).toContain(path.join("config", "skills", "<name>", "SKILL.md"))

      const folders = yield* Effect.promise(() => fs.readdir(directory))
      expect(folders.toSorted()).toEqual(["docs", "memory", "scripts"])
      const memoryFolders = yield* Effect.promise(() => fs.readdir(path.join(directory, "memory")))
      expect(memoryFolders).toContain("projects")
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )

  it.live("migrates an existing per-project memory folder into memory/ and removes the legacy folder", () =>
    Effect.gen(function* () {
      const global = yield* Global.Service
      const root = path.join(global.data, "memory")
      const legacy = path.join(root, "f808224f276e4226298120c7aa1c62b1991fc779")
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(legacy, "memory", "people"), { recursive: true })
        await fs.mkdir(path.join(legacy, "docs"), { recursive: true })
        await fs.mkdir(path.join(legacy, "scripts"), { recursive: true })
        await fs.writeFile(path.join(legacy, "memory", "index.md"), "index")
        await fs.writeFile(path.join(legacy, "memory", "people", "liz.md"), "liz")
        await fs.writeFile(path.join(legacy, "docs", "notes.md"), "doc")
        await fs.writeFile(path.join(legacy, "scripts", "run.sh"), "#!/bin/sh\n")
      })

      const project = yield* tmpdirScoped()
      const result = yield* references(project.path)
      const directory = result.list.find((reference) => reference.name === "memory")?.path ?? ""

      expect(directory).toBe(root)
      const read = (relative: string) => Effect.promise(() => fs.readFile(path.join(directory, relative), "utf8"))
      expect(yield* read(path.join("memory", "index.md"))).toBe("index")
      expect(yield* read(path.join("memory", "people", "liz.md"))).toBe("liz")
      expect(yield* read(path.join("docs", "notes.md"))).toBe("doc")
      expect(yield* read(path.join("scripts", "run.sh"))).toBe("#!/bin/sh\n")

      const topLevel = yield* Effect.promise(() => fs.readdir(directory))
      expect(topLevel.toSorted()).toEqual(["docs", "memory", "scripts"])
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )

  it.live("leaves non-legacy folders alone", () =>
    Effect.gen(function* () {
      const global = yield* Global.Service
      const root = path.join(global.data, "memory")
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(root, "archive", "docs"), { recursive: true })
        await fs.writeFile(path.join(root, "archive", "docs", "plan.md"), "keep")
      })

      const project = yield* tmpdirScoped()
      yield* references(project.path)

      expect(yield* Effect.promise(() => fs.readFile(path.join(root, "archive", "docs", "plan.md"), "utf8"))).toBe(
        "keep",
      )
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )

  it.live("stays off when the flag is off", () =>
    Effect.gen(function* () {
      const project = yield* tmpdirScoped()
      const homeResult = yield* references(Global.Path.home)
      const projectResult = yield* references(project.path)
      expect(homeResult.list.map((reference) => reference.name)).not.toContain("memory")
      expect(projectResult.list.map((reference) => reference.name)).not.toContain("memory")
    }).pipe(Effect.provideService(Flag.Overrides, "-home_memory")),
  )

  it.live("preserves both the opening and conclusion when cutting long messages", () =>
    Effect.sync(() => {
      const short = "short message"
      expect(HomeMemoryPlugin.cut(short)).toBe(short)
      const long = "OPENING_SENTENCE_" + "x".repeat(5_000) + "_FINAL_CONCLUSION"
      const result = HomeMemoryPlugin.cut(long)
      expect(result).toContain("OPENING_SENTENCE_")
      expect(result).toContain("\n[cut]\n")
      expect(result).toContain("_FINAL_CONCLUSION")
      expect(result.length).toBeLessThan(long.length)
    }),
  )

  it.live("identifies tagged maintenance sessions for exclusion from future transcripts", () =>
    Effect.sync(() => {
      expect(HomeMemoryPlugin.isMaintenanceSession({ [HomeMemoryPlugin.MAINTENANCE_METADATA_KEY]: true })).toBe(true)
      expect(HomeMemoryPlugin.isMaintenanceSession({ [HomeMemoryPlugin.MAINTENANCE_METADATA_KEY]: false })).toBe(false)
      expect(HomeMemoryPlugin.isMaintenanceSession(undefined)).toBe(false)
    }),
  )

  it.live("does not advance state.last when session.prompt fails, then commits once prompt succeeds", () =>
    Effect.gen(function* () {
      const store = new Map<string, unknown>([["state/global", { last: 0 }]])
      const storage: HomeMemoryPlugin.MaintenanceStorage = {
        get: (key) => Effect.sync(() => store.get(key)),
        set: (key, value) => Effect.sync(() => void store.set(key, value)),
        remove: (key) => Effect.sync(() => void store.delete(key)),
        scan: () => Effect.succeed({ entries: [] }),
      }
      const userMsg = SessionMessage.User.make({
        id: SessionMessage.ID.make("msg_user_1"),
        type: "user",
        text: "Remember that I prefer concise replies.",
        time: { created: DateTime.makeUnsafe(1_000) },
      })
      const recentID = SessionID.make("ses_recent_retry")
      let prompts = 0
      let shouldFail = true
      let createdCount = 0
      const session: HomeMemoryPlugin.MaintenanceSession = {
        list: () =>
          Effect.succeed({
            data: [
              {
                id: recentID,
                title: "Recent chat",
                location: { directory: "/project" },
                time: { updated: DateTime.makeUnsafe(Date.now() - 1_000) },
              },
            ],
          }),
        context: () => Effect.succeed([userMsg]),
        create: () => Effect.sync(() => ({ id: SessionID.make(`ses_maint_${++createdCount}`) })),
        update: () => Effect.void,
        prompt: () =>
          Effect.suspend(() => {
            prompts += 1
            return shouldFail ? Effect.fail(new Error("prompt failed")) : Effect.void
          }),
      }

      const tick = HomeMemoryPlugin.runMaintenance({
        storage,
        session,
        directory: "/tmp/memory",
        skills: "/tmp/skills",
        home: AbsolutePath.make("/tmp/home"),
      })

      // First run fails during prompt -> state.last must stay at 0 so the next tick retries.
      const firstExit = yield* Effect.exit(tick)
      expect(firstExit._tag).toBe("Failure")
      expect(store.get("state/global")).toEqual({ last: 0 })
      expect(prompts).toBe(1)

      // Second run succeeds -> watermark commits and a third run within DAY is a no-op.
      shouldFail = false
      yield* tick
      const committed = store.get("state/global") as { session?: string; last: number }
      expect(committed.last).toBeGreaterThan(0)
      expect(committed.session).toBe("ses_maint_2")
      expect(prompts).toBe(2)

      yield* tick
      expect(prompts).toBe(2)
    }),
  )

  it.live("activates global.home from another project without deadlocking and creates fresh tagged maintenance sessions", () =>
    Effect.gen(function* () {
      const global = yield* Global.Service
      const database = yield* Database.Service
      const locations = yield* LocationServiceMap.Service
      const kv = yield* KV.Service
      const sessionStore = yield* SessionStore.Service

      const project = yield* tmpdirScoped()
      const storage = PluginHost.storage(kv, "opencode.home-memory")
      const twoDaysAgo = Date.now() - 2 * 24 * 60 * 60 * 1000
      yield* storage.set("state/global", { last: twoDaysAgo })

      // Seed one eligible top-level conversation in the non-home project before activating any location.
      const recentID = SessionID.make("ses_home_mem_recent")
      const now = Date.now()
      yield* database.db
        .insert(ProjectTable)
        .values({ id: Project.ID.global, worktree: AbsolutePath.make(project.path), sandboxes: [] })
        .onConflictDoNothing()
        .run()
        .pipe(Effect.orDie)
      yield* database.db
        .insert(SessionTable)
        .values({
          id: recentID,
          project_id: Project.ID.global,
          slug: recentID,
          directory: project.path,
          title: "Project chat",
          version: "test",
          time_created: now - 1_000,
          time_updated: now - 1_000,
        })
        .run()
        .pipe(Effect.orDie)
      const encodeMsg = Schema.encodeSync(SessionMessage.Info)
      const { id: _id, type, ...data } = encodeMsg(
        SessionMessage.User.make({
          id: SessionMessage.ID.make("msg_hm_user_1"),
          type: "user",
          text: "Please remember my preferred test command.",
          time: { created: DateTime.makeUnsafe(now - 1_000) },
        }),
      )
      yield* database.db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_hm_user_1"),
          session_id: recentID,
          type,
          seq: 1,
          time_created: now - 1_000,
          data,
        })
        .run()
        .pipe(Effect.orDie)

      // Activate ONLY the non-home project while global.home is still cold/unloaded.
      // Its background tick acquires maintenanceLock and creates+prompts in global.home,
      // triggering HomeMemoryPlugin activation in global.home (prepareLock) without deadlocking.
      const runFromProject = Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        // Poll briefly for the forked background tick to commit the updated watermark.
        const waitForCommit = (prevLast: number): Effect.Effect<{ session: SessionID; last: number }> =>
          Effect.gen(function* () {
            const current = (yield* storage.get("state/global")) as { session?: SessionID; last?: number } | undefined
            if (current?.session && typeof current.last === "number" && current.last > prevLast) {
              return { session: current.session, last: current.last }
            }
            yield* Effect.sleep("25 millis")
            return yield* waitForCommit(prevLast)
          })
        return yield* waitForCommit(twoDaysAgo).pipe(Effect.timeoutOrElse({ duration: "5 seconds", orElse: () => Effect.die(new Error("HomeMemoryPlugin tick deadlocked or timed out")) }))
      }).pipe(
        Effect.scoped,
        Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(project.path) }))),
      )

      const firstRun = yield* runFromProject
      const firstSession = yield* sessionStore.get(firstRun.session)
      expect(firstSession?.time.archived).toBeDefined()
      expect(HomeMemoryPlugin.isMaintenanceSession(firstSession?.metadata)).toBe(true)

      // Run a second maintenance cycle >= DAY later using real Session API (through a fresh project location)
      // after unarchiving & bumping Run 1's maintenance session, and verify Run 2 creates a distinct archived
      // maintenance session while excluding Run 1's session from collected transcripts.
      const threeDaysAgo = Date.now() - 3 * 24 * 60 * 60 * 1000
      yield* storage.set("state/global", { session: SessionID.make("ses_unrelated_old"), last: threeDaysAgo })
      yield* database.db
        .update(SessionTable)
        .set({ time_archived: null, time_updated: Date.now() })
        .where(eq(SessionTable.id, firstRun.session))
        .run()
        .pipe(Effect.orDie)

      // Add a user message to Run 1 so if it weren't excluded by metadata, it would appear in Run 2's prompt.
      const { id: _id2, type: type2, ...data2 } = encodeMsg(
        SessionMessage.User.make({
          id: SessionMessage.ID.make("msg_hm_maint_sentinel"),
          type: "user",
          text: "MAINTENANCE_RUN1_SENTINEL_SHOULD_NOT_BE_REINGESTED",
          time: { created: DateTime.makeUnsafe(Date.now()) },
        }),
      )
      yield* database.db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_hm_maint_sentinel"),
          session_id: firstRun.session,
          type: type2,
          seq: 100,
          time_created: Date.now(),
          data: data2,
        })
        .run()
        .pipe(Effect.orDie)

      const project2 = yield* tmpdirScoped()
      const secondRun = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        const waitForCommit = (prevLast: number): Effect.Effect<{ session: SessionID; last: number }> =>
          Effect.gen(function* () {
            const current = (yield* storage.get("state/global")) as { session?: SessionID; last?: number } | undefined
            if (current?.session && typeof current.last === "number" && current.last > prevLast) {
              return { session: current.session, last: current.last }
            }
            yield* Effect.sleep("25 millis")
            return yield* waitForCommit(prevLast)
          })
        return yield* waitForCommit(threeDaysAgo).pipe(Effect.timeoutOrElse({ duration: "5 seconds", orElse: () => Effect.die(new Error("Second HomeMemoryPlugin tick timed out")) }))
      }).pipe(
        Effect.scoped,
        Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(project2.path) }))),
      )

      expect(secondRun.session).not.toBe(firstRun.session)
      const secondSession = yield* sessionStore.get(secondRun.session)
      expect(secondSession?.time.archived).toBeDefined()
      expect(HomeMemoryPlugin.isMaintenanceSession(secondSession?.metadata)).toBe(true)

      // Check the queued prompt text in Run 2: it must include the real project chat and exclude Run 1's sentinel.
      const run2Inbox = yield* SessionInbox.list(database.db, secondRun.session)
      const allRun2Text = JSON.stringify(run2Inbox)
      expect(allRun2Text).toContain("Please remember my preferred test command.")
      expect(allRun2Text).not.toContain("MAINTENANCE_RUN1_SENTINEL_SHOULD_NOT_BE_REINGESTED")
      expect(global.home.length).toBeGreaterThan(0)
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )
})

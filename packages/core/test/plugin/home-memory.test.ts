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

  it.live("retries without advancing state.last or orphaning sessions, then creates fresh tagged sessions per cycle", () =>
    Effect.gen(function* () {
      const store = new Map<string, unknown>([["state/global", { last: 0 }]])
      const storage: HomeMemoryPlugin.MaintenanceStorage = {
        get: (key) => Effect.sync(() => store.get(key) as never),
        set: (key, value) => Effect.sync(() => void store.set(key, value)),
        remove: (key) => Effect.sync(() => void store.delete(key)),
        scan: () => Effect.succeed({ entries: [] }),
      }
      const userMsg = (id: string, text: string) =>
        SessionMessage.User.make({
          id: SessionMessage.ID.make(id),
          type: "user",
          text,
          time: { created: DateTime.makeUnsafe(1_000) },
        })
      const created = new Map<SessionID, { archived: boolean; metadata: Record<string, unknown> }>()
      const promptedTexts: string[] = []
      const recentID = SessionID.make("ses_recent_retry")
      let shouldFail = true
      let seq = 0
      const session = {
        list: () =>
          Effect.succeed({
            data: [
              {
                id: recentID,
                title: "Recent chat",
                location: { directory: "/project" },
                time: { updated: DateTime.makeUnsafe(Date.now() - 1_000) },
              },
              // Include every previously created maintenance session as unarchived & recently updated
              // to prove metadata tagging alone excludes them from future transcripts.
              ...[...created.entries()].map(([id, info]) => ({
                id,
                title: "Memory maintenance",
                location: { directory: "/tmp/home" },
                metadata: info.metadata,
                time: { updated: DateTime.makeUnsafe(Date.now()) },
              })),
            ],
          }),
        context: ({ sessionID }: { readonly sessionID: SessionID }) =>
          Effect.succeed(
            sessionID === recentID
              ? [userMsg("msg_user_1", "Remember that I prefer concise replies.")]
              : [userMsg("msg_maint_sentinel", "MAINTENANCE_SENTINEL_MUST_BE_EXCLUDED")],
          ),
        get: ({ sessionID }: { readonly sessionID: SessionID }) =>
          Effect.sync(() => {
            const info = created.get(sessionID)
            if (!info) throw new Error("not found")
            return { id: sessionID, time: { archived: info.archived ? DateTime.makeUnsafe(1_000) : undefined } }
          }),
        create: (input: { readonly metadata?: Record<string, unknown> }) =>
          Effect.sync(() => {
            const id = SessionID.make(`ses_maint_${++seq}`)
            created.set(id, { archived: false, metadata: input.metadata ?? {} })
            return { id }
          }),
        update: ({ sessionID, archived }: { readonly sessionID: SessionID; readonly archived?: boolean }) =>
          Effect.sync(() => {
            const info = created.get(sessionID)
            if (info && archived !== undefined) info.archived = archived
          }),
        prompt: ({ text }: { readonly text: string }) =>
          Effect.suspend(() => {
            if (shouldFail) return Effect.fail(new Error("prompt failed"))
            promptedTexts.push(text)
            return Effect.void
          }),
      } as unknown as HomeMemoryPlugin.MaintenanceSession

      const tick = HomeMemoryPlugin.runMaintenance({
        storage,
        session,
        directory: "/tmp/memory",
        skills: "/tmp/skills",
        home: AbsolutePath.make("/tmp/home"),
      })

      // First failure keeps last at 0 and records pending session; second failure reuses it (no orphan).
      expect((yield* Effect.exit(tick))._tag).toBe("Failure")
      expect((yield* Effect.exit(tick))._tag).toBe("Failure")
      expect(store.get("state/global")).toEqual({ last: 0, pending: "ses_maint_1" })
      expect(created.size).toBe(1)

      // Retry succeeds using pending session, advances last, clears pending; immediate next tick is a no-op.
      shouldFail = false
      yield* tick
      const committed = store.get("state/global") as { session?: string; pending?: string; last: number }
      expect(committed.last).toBeGreaterThan(0)
      expect(committed.session).toBe("ses_maint_1")
      expect(committed.pending).toBeUndefined()
      expect(promptedTexts).toHaveLength(1)
      yield* tick
      expect(promptedTexts).toHaveLength(1)

      // Next cycle (>= DAY later) creates a distinct session and excludes Run 1 solely via metadata.
      store.set("state/global", { session: SessionID.make("ses_unrelated_old"), last: 0 })
      yield* tick
      expect(created.size).toBe(2)
      expect((store.get("state/global") as { session?: string }).session).toBe("ses_maint_2")
      expect(promptedTexts[1]).toContain("Remember that I prefer concise replies.")
      expect(promptedTexts[1]).not.toContain("MAINTENANCE_SENTINEL_MUST_BE_EXCLUDED")
    }),
  )

  it.live("activates cold global.home from a project location without deadlocking and queues a tagged archived session", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const locations = yield* LocationServiceMap.Service
      const kv = yield* KV.Service
      const sessionStore = yield* SessionStore.Service
      const project = yield* tmpdirScoped()
      const storage = PluginHost.storage(kv, "opencode.home-memory")
      const twoDaysAgo = Date.now() - 2 * 24 * 60 * 60 * 1000
      yield* storage.set("state/global", { last: twoDaysAgo })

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
      const { id: _id, type, ...data } = Schema.encodeSync(SessionMessage.Info)(
        SessionMessage.User.make({
          id: SessionMessage.ID.make("msg_hm_user_1"),
          type: "user",
          text: "Please remember my preferred test command.",
          time: { created: DateTime.makeUnsafe(now - 1_000) },
        }),
      )
      yield* database.db
        .insert(SessionMessageTable)
        .values({ id: SessionMessage.ID.make("msg_hm_user_1"), session_id: recentID, type, seq: 1, time_created: now - 1_000, data })
        .run()
        .pipe(Effect.orDie)

      const waitForCommit: Effect.Effect<SessionID> = Effect.gen(function* () {
        const current = (yield* storage.get("state/global")) as { session?: SessionID; last?: number } | undefined
        if (current?.session && typeof current.last === "number" && current.last > twoDaysAgo) return current.session
        yield* Effect.sleep("25 millis")
        return yield* waitForCommit
      })

      // Activating only the project while global.home is cold triggers HomeMemoryPlugin init in global.home
      // while the project tick holds maintenanceLock.
      const maintenanceID = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* waitForCommit.pipe(
          Effect.timeoutOrElse({
            duration: "5 seconds",
            orElse: () => Effect.die(new Error("HomeMemoryPlugin tick deadlocked or timed out")),
          }),
        )
      }).pipe(
        Effect.scoped,
        Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(project.path) }))),
      )

      const session = yield* sessionStore.get(maintenanceID)
      expect(session?.time.archived).toBeDefined()
      expect(HomeMemoryPlugin.isMaintenanceSession(session?.metadata)).toBe(true)
      const inbox = yield* SessionInbox.list(database.db, maintenanceID)
      expect(JSON.stringify(inbox)).toContain("Please remember my preferred test command.")
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )
})

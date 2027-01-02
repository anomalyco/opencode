import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { DateTime, Deferred, Duration, Effect, Fiber, Layer, Option, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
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
import { HomeMemoryTriage } from "@opencode/core/plugin/home-memory-triage"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionStore } from "@opencode/core/session/store"
import { ProjectTable } from "@opencode/core/project/sql"
import { Project } from "@opencode/core/project"
import { Generate } from "@opencode/schema/generate"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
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
  it.live("gives sessions across projects the same personal workspace", () =>
    Effect.gen(function* () {
      const project = yield* tmpdirScoped()
      const homeResult = yield* references(Global.Path.home)
      const projectResult = yield* references(project.path)
      const homeMemory = homeResult.list.find((reference) => reference.name === "files")
      const projectMemory = projectResult.list.find((reference) => reference.name === "files")
      const directory = homeMemory?.path ?? ""

      expect(directory.endsWith(path.join("data", "files"))).toBe(true)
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

  it.live("stays off when the flag is off", () =>
    Effect.gen(function* () {
      const project = yield* tmpdirScoped()
      const homeResult = yield* references(Global.Path.home)
      const projectResult = yield* references(project.path)
      expect(homeResult.list.map((reference) => reference.name)).not.toContain("files")
      expect(projectResult.list.map((reference) => reference.name)).not.toContain("files")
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
      // while the project tick holds the maintenance lock.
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

const triageIt = testEffect(Layer.empty)
const TWO_DAYS = 2 * 24 * 60 * 60 * 1000

const decisionModel = (providerID: string, id: string): Model.Info => ({
  ...Model.Info.default(Provider.ID.make(providerID), Model.ID.make(id)),
  type: "decision",
})

const decisionAnswers = (input: {
  readonly pref: number
  readonly fact: number
  readonly workflow: number
  readonly score: number
}): readonly Generate.DecisionAnswer[] => [
  { type: "predicate", name: "has_preference_or_correction", probability: input.pref },
  { type: "predicate", name: "has_durable_fact_or_decision", probability: input.fact },
  { type: "predicate", name: "has_recurring_workflow", probability: input.workflow },
  {
    type: "score",
    name: "memory_value",
    score: input.score,
    probabilities: [
      { value: 0, label: "none", probability: 0.25 },
      { value: 1, label: "low", probability: 0.25 },
      { value: 2, label: "medium", probability: 0.25 },
      { value: 3, label: "high", probability: 0.25 },
    ],
    confidence: 0.9,
  },
]

const makeUserMessages = (prefix: string, count: number, chunkSize: number, tag: string) =>
  Array.from({ length: count }, (_, idx) =>
    SessionMessage.User.make({
      id: SessionMessage.ID.make(`msg_${prefix}_${idx}`),
      type: "user",
      text: `${tag}_${idx}_${"x".repeat(chunkSize)}`,
      time: { created: DateTime.makeUnsafe(1_000 + idx) },
    }),
  )

const extractConversations = (prompt: string) => {
  const start = prompt.indexOf("<conversations>\n")
  const end = prompt.lastIndexOf("\n</conversations>")
  return start === -1 || end === -1 ? "" : prompt.slice(start + "<conversations>\n".length, end)
}

function makeMaintenanceHarness(
  sessions: readonly {
    readonly id: SessionID
    readonly title: string
    readonly directory: string
    readonly updated: number
    readonly messages: readonly SessionMessage.Info[]
  }[],
) {
  const store = new Map<string, unknown>([["state/global", { last: 0 }]])
  const storage: HomeMemoryPlugin.MaintenanceStorage = {
    get: (key) => Effect.sync(() => store.get(key) as never),
    set: (key, value) => Effect.sync(() => void store.set(key, value)),
  }
  const byId = new Map(sessions.map((entry) => [entry.id, entry]))
  const created: SessionID[] = []
  const promptedTexts: string[] = []
  const session = {
    list: () =>
      Effect.succeed({
        data: sessions.map((entry) => ({
          id: entry.id,
          title: entry.title,
          location: { directory: entry.directory },
          time: { updated: DateTime.makeUnsafe(entry.updated) },
        })),
      }),
    context: ({ sessionID }: { readonly sessionID: SessionID }) =>
      Effect.succeed(byId.get(sessionID)?.messages ?? []),
    get: ({ sessionID }: { readonly sessionID: SessionID }) =>
      Effect.succeed({ id: sessionID, time: { archived: DateTime.makeUnsafe(1_000) } }),
    create: () =>
      Effect.sync(() => {
        const id = SessionID.make(`ses_maint_${created.length + 1}`)
        created.push(id)
        return { id }
      }),
    update: () => Effect.void,
    prompt: ({ text }: { readonly text: string }) =>
      Effect.sync(() => {
        promptedTexts.push(text)
      }),
  } as unknown as HomeMemoryPlugin.MaintenanceSession

  return { store, storage, session, created, promptedTexts }
}

describe("HomeMemoryTriage", () => {
  triageIt.effect("defines a schema-valid decision question set", () =>
    Effect.sync(() => {
      const request = Schema.decodeUnknownSync(Generate.DecisionRequest)({
        model: Model.Ref.make({ providerID: "opencode", id: "jev-1.16.0" }),
        input: [{ type: "text", text: "<conversation title=\"chat\" directory=\"/project\">\nuser: hi\n</conversation>" }],
        questions: HomeMemoryTriage.QUESTIONS,
      })
      expect(request.questions.map((question) => [question.name, question.type])).toEqual([
        ["has_preference_or_correction", "predicate"],
        ["has_durable_fact_or_decision", "predicate"],
        ["has_recurring_workflow", "predicate"],
        ["memory_value", "score"],
      ])
      const scoreQuestion = request.questions[3]
      expect(scoreQuestion?.type).toBe("score")
      if (scoreQuestion?.type === "score") {
        expect(scoreQuestion.levels.map((level) => level.label)).toEqual(["none", "low", "medium", "high"])
      }
    }),
  )

  triageIt.effect("evaluates recall-biased keep thresholds and fails open on error or incomplete answers", () =>
    Effect.sync(() => {
      const noise = HomeMemoryTriage.evaluate(decisionAnswers({ pref: 0.1, fact: 0.2, workflow: 0.05, score: 0.3 }))
      expect(noise).toEqual({ keep: false, priority: 0.3 + 0.2 * 1.5, degraded: false })

      const keptByScore = HomeMemoryTriage.evaluate(
        decisionAnswers({ pref: 0.1, fact: 0.1, workflow: 0.05, score: 1.1 }),
      )
      expect(keptByScore).toEqual({ keep: true, priority: 1.1 + 0.1 * 1.5, degraded: false })

      const keptBySignal = HomeMemoryTriage.evaluate(
        decisionAnswers({ pref: 0.35, fact: 0.05, workflow: 0.02, score: 0.4 }),
      )
      expect(keptBySignal).toEqual({ keep: true, priority: 0.4 + 0.35 * 1.5, degraded: false })

      const strongPreference = HomeMemoryTriage.evaluate(
        decisionAnswers({ pref: 0.95, fact: 0.4, workflow: 0.1, score: 2.8 }),
      )
      expect(strongPreference.keep).toBe(true)
      expect(strongPreference.degraded).toBe(false)
      expect(strongPreference.priority).toBeCloseTo(2.8 + 0.95 * 1.5, 6)

      const withError = HomeMemoryTriage.evaluate([
        { type: "predicate", name: "has_preference_or_correction", probability: 0.05 },
        { type: "predicate", name: "has_durable_fact_or_decision", probability: 0.05 },
        { type: "predicate", name: "has_recurring_workflow", probability: 0.05 },
        { type: "error", name: "memory_value", reason: "refusal", message: "blocked" },
      ])
      expect(withError).toEqual({ keep: true, priority: 1.5, degraded: true })

      const incomplete = HomeMemoryTriage.evaluate([
        { type: "predicate", name: "has_preference_or_correction", probability: 0.01 },
      ])
      expect(incomplete).toEqual({ keep: true, priority: 1.5, degraded: true })
    }),
  )

  triageIt.effect("packs kept sections by priority desc, recency asc, and fits within totalLimit", () =>
    Effect.sync(() => {
      const packed = HomeMemoryTriage.packSections(
        [
          { index: 0, section: "DROP_ME", keep: false, priority: 9.9 },
          { index: 1, section: "TIE_OLDER", keep: true, priority: 2.0 },
          { index: 0, section: "TIE_NEWER", keep: true, priority: 2.0 },
          { index: 2, section: "TOP_PREF", keep: true, priority: 4.1 },
          { index: 3, section: "TOO_BIG_" + "z".repeat(40), keep: true, priority: 3.5 },
          { index: 4, section: "SMALL", keep: true, priority: 1.2 },
        ],
        36,
      )
      // "TOP_PREF" (8) + "\n\n" (2) + "TIE_NEWER" (9) + "\n\n" (2) + "TIE_OLDER" (9) + "\n\n" (2) + "SMALL" (5) = 37 > 36
      // so SMALL does not fit; TOO_BIG is skipped cleanly.
      expect(packed).toBe("TOP_PREF\n\nTIE_NEWER\n\nTIE_OLDER")
      expect(packed.length).toBeLessThanOrEqual(36)
    }),
  )

  triageIt.effect("resolves opencode decision model first, falls back to any decision model, or returns none", () =>
    Effect.gen(function* () {
      const usedRefs: Model.Ref[] = []
      const makeCtx = (models: readonly Model.Info[]): HomeMemoryTriage.TriageContext => ({
        model: {
          list: () => Effect.succeed({ data: models }) as never,
        },
        experimental: {
          generate: {
            decisions: (input) => {
              usedRefs.push(input.model)
              return Effect.succeed({
                answers: decisionAnswers({ pref: 0.9, fact: 0.1, workflow: 0.1, score: 2.5 }),
              })
            },
          },
        },
      })

      const sample: HomeMemoryTriage.Candidate = {
        index: 0,
        title: "chat",
        directory: "/project",
        section: "<conversation title=\"chat\" directory=\"/project\">\nuser: hi\n</conversation>",
      }

      const preferred = yield* HomeMemoryTriage.make(
        makeCtx([decisionModel("openrouter", "typesafe/jev-1.13"), decisionModel("opencode", "jev-1.16.0")]),
      )()
      expect(Option.isSome(preferred)).toBe(true)
      if (Option.isSome(preferred)) yield* preferred.value(sample)
      expect(usedRefs[0]).toEqual(Model.Ref.make({ providerID: "opencode", id: "jev-1.16.0" }))

      const fallback = yield* HomeMemoryTriage.make(
        makeCtx([decisionModel("openrouter", "typesafe/jev-1.13")]),
      )()
      expect(Option.isSome(fallback)).toBe(true)
      if (Option.isSome(fallback)) yield* fallback.value(sample)
      expect(usedRefs[1]).toEqual(Model.Ref.make({ providerID: "openrouter", id: "typesafe/jev-1.13" }))

      const none = yield* HomeMemoryTriage.make(makeCtx([]))()
      expect(Option.isNone(none)).toBe(true)

      // Free zero-cost decision models are skipped so private transcripts are not sent to free data-retaining tiers.
      const freeOnly: Model.Info = {
        ...decisionModel("opencode", "jev-1.13-free"),
        cost: [{ input: 0, output: 0, cache: { read: 0, write: 0 } } as never],
      }
      const skippedFree = yield* HomeMemoryTriage.make(makeCtx([freeOnly]))()
      expect(Option.isNone(skippedFree)).toBe(true)

      const skipsFreeForPaid = yield* HomeMemoryTriage.make(
        makeCtx([freeOnly, decisionModel("openrouter", "typesafe/jev-1.16")]),
      )()
      expect(Option.isSome(skipsFreeForPaid)).toBe(true)
      if (Option.isSome(skipsFreeForPaid)) yield* skipsFreeForPaid.value(sample)
      expect(usedRefs[2]).toEqual(Model.Ref.make({ providerID: "openrouter", id: "typesafe/jev-1.16" }))

      const failedList = yield* HomeMemoryTriage.make({
        model: {
          list: () => Effect.fail(new Error("catalog unavailable")) as never,
        },
        experimental: {
          generate: {
            decisions: () => Effect.die(new Error("decisions must not run when model listing fails")),
          },
        },
      })()
      expect(Option.isNone(failedList)).toBe(true)
    }),
  )

  triageIt.effect(
    "rescues an older preference session when newer debug dumps exceed TOTAL_LIMIT and preserves reverse-chronological fallback without a decision model",
    () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(TWO_DAYS)
        // 5 sessions of ~39,830 chars pack to ~199,158 chars (< 200,000), leaving < 900 chars of budget,
        // so a ~2,000-char older preference session is pushed past TOTAL_LIMIT without triage.
        const sessions = [
          {
            id: SessionID.make("ses_dump_0"),
            title: "Throwaway stacktrace dump 0",
            directory: "/project",
            updated: TWO_DAYS - 1_000,
            messages: makeUserMessages("d0", 10, 3_955, "THROWAWAY_DUMP_0"),
          },
          ...Array.from({ length: 5 }, (_, idx) => ({
            id: SessionID.make(`ses_low_${idx + 1}`),
            title: `Noisy debug session ${idx + 1}`,
            directory: "/project",
            updated: TWO_DAYS - (idx + 2) * 1_000,
            messages: makeUserMessages(`low${idx + 1}`, 10, 3_955, `LOW_DEBUG_${idx + 1}`),
          })),
          {
            id: SessionID.make("ses_older_pref"),
            title: "Personal preferences",
            directory: "/project",
            updated: TWO_DAYS - 100_000,
            messages: makeUserMessages("pref", 1, 2_000, "OLDER_USER_PREFERENCE_SENTINEL"),
          },
        ]

        // 1. With a decision model, priority packing drops the throwaway dump and rescues the older preference first.
        const withTriage = makeMaintenanceHarness(sessions)
        const decisionCtx: HomeMemoryTriage.TriageContext = {
          model: {
            list: () => Effect.succeed({ data: [decisionModel("opencode", "jev-1.16.0")] }) as never,
          },
          experimental: {
            generate: {
              decisions: (input) => {
                const first = input.input[0]
                const text =
                  first?.type === "text"
                    ? first.text
                    : first?.type === "json" && typeof first.value === "object" && first.value !== null && !Array.isArray(first.value) && typeof first.value.transcript === "string"
                      ? first.value.transcript
                      : ""
                if (text.includes("THROWAWAY_DUMP_0")) {
                  return Effect.succeed({
                    answers: decisionAnswers({ pref: 0.02, fact: 0.05, workflow: 0.01, score: 0.1 }),
                  })
                }
                if (text.includes("OLDER_USER_PREFERENCE_SENTINEL")) {
                  return Effect.succeed({
                    answers: decisionAnswers({ pref: 0.96, fact: 0.6, workflow: 0.2, score: 2.9 }),
                  })
                }
                return Effect.succeed({
                  answers: decisionAnswers({ pref: 0.15, fact: 0.2, workflow: 0.05, score: 1.2 }),
                })
              },
            },
          },
        }

        yield* HomeMemoryPlugin.runMaintenance({
          storage: withTriage.storage,
          session: withTriage.session,
          directory: "/tmp/memory",
          skills: "/tmp/skills",
          home: AbsolutePath.make("/tmp/home"),
          triage: HomeMemoryTriage.make(decisionCtx),
        })

        expect(withTriage.promptedTexts).toHaveLength(1)
        const triagedBody = extractConversations(withTriage.promptedTexts[0] ?? "")
        expect(triagedBody.length).toBeLessThanOrEqual(HomeMemoryPlugin.TOTAL_LIMIT)
        expect(triagedBody).toContain("OLDER_USER_PREFERENCE_SENTINEL")
        expect(triagedBody).not.toContain("THROWAWAY_DUMP_0")
        expect(triagedBody.indexOf("OLDER_USER_PREFERENCE_SENTINEL")).toBeLessThan(triagedBody.indexOf("LOW_DEBUG_1"))
        expect(triagedBody.indexOf("LOW_DEBUG_1")).toBeLessThan(triagedBody.indexOf("LOW_DEBUG_2"))

        // 2. With no decision model configured, fallback keeps exact reverse-chronological packing and never calls decisions.
        const noModel = makeMaintenanceHarness(sessions)
        const noModelCtx: HomeMemoryTriage.TriageContext = {
          model: {
            list: () => Effect.succeed({ data: [] }) as never,
          },
          experimental: {
            generate: {
              decisions: () => Effect.die(new Error("decisions must not be called when no decision model is configured")),
            },
          },
        }

        yield* HomeMemoryPlugin.runMaintenance({
          storage: noModel.storage,
          session: noModel.session,
          directory: "/tmp/memory",
          skills: "/tmp/skills",
          home: AbsolutePath.make("/tmp/home"),
          triage: HomeMemoryTriage.make(noModelCtx),
        })

        expect(noModel.promptedTexts).toHaveLength(1)
        const fallbackBody = extractConversations(noModel.promptedTexts[0] ?? "")
        expect(fallbackBody.length).toBeLessThanOrEqual(HomeMemoryPlugin.TOTAL_LIMIT)
        expect(fallbackBody).toContain("THROWAWAY_DUMP_0")
        expect(fallbackBody).not.toContain("OLDER_USER_PREFERENCE_SENTINEL")

        // 3. Omitting triage completely produces the identical reverse-chronological output.
        const withoutTriage = makeMaintenanceHarness(sessions)
        yield* HomeMemoryPlugin.runMaintenance({
          storage: withoutTriage.storage,
          session: withoutTriage.session,
          directory: "/tmp/memory",
          skills: "/tmp/skills",
          home: AbsolutePath.make("/tmp/home"),
        })
        expect(extractConversations(withoutTriage.promptedTexts[0] ?? "")).toBe(fallbackBody)
      }),
  )

  triageIt.effect("skips maintenance session creation and advances state.last on a zero-signal day", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(TWO_DAYS)
      const harness = makeMaintenanceHarness([
        {
          id: SessionID.make("ses_ephemeral_1"),
          title: "Quick grep",
          directory: "/project",
          updated: TWO_DAYS - 1_000,
          messages: makeUserMessages("eph1", 1, 40, "GREP_CHECK"),
        },
        {
          id: SessionID.make("ses_ephemeral_2"),
          title: "Temp build error",
          directory: "/project",
          updated: TWO_DAYS - 2_000,
          messages: makeUserMessages("eph2", 1, 40, "TEMP_ERROR"),
        },
      ])
      const ctx: HomeMemoryTriage.TriageContext = {
        model: {
          list: () => Effect.succeed({ data: [decisionModel("opencode", "jev-1.16.0")] }) as never,
        },
        experimental: {
          generate: {
            decisions: () =>
              Effect.succeed({
                answers: decisionAnswers({ pref: 0.05, fact: 0.1, workflow: 0.02, score: 0.2 }),
              }),
          },
        },
      }

      yield* HomeMemoryPlugin.runMaintenance({
        storage: harness.storage,
        session: harness.session,
        directory: "/tmp/memory",
        skills: "/tmp/skills",
        home: AbsolutePath.make("/tmp/home"),
        triage: HomeMemoryTriage.make(ctx),
      })

      expect(harness.created).toHaveLength(0)
      expect(harness.promptedTexts).toHaveLength(0)
      expect(harness.store.get("state/global")).toEqual({ last: TWO_DAYS })
    }),
  )

  triageIt.effect("fails open and retains sessions on triage timeout, API error, and DecisionErrorAnswer", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(TWO_DAYS)
      const timeoutStarted = yield* Deferred.make<void>()
      const harness = makeMaintenanceHarness([
        {
          id: SessionID.make("ses_timeout"),
          title: "Timeout session",
          directory: "/project",
          updated: TWO_DAYS - 1_000,
          messages: makeUserMessages("to", 1, 40, "TIMEOUT_SESSION_SENTINEL"),
        },
        {
          id: SessionID.make("ses_api_error"),
          title: "API error session",
          directory: "/project",
          updated: TWO_DAYS - 2_000,
          messages: makeUserMessages("err", 1, 40, "API_ERROR_SESSION_SENTINEL"),
        },
        {
          id: SessionID.make("ses_error_answer"),
          title: "Error answer session",
          directory: "/project",
          updated: TWO_DAYS - 3_000,
          messages: makeUserMessages("ans", 1, 40, "ERROR_ANSWER_SESSION_SENTINEL"),
        },
        {
          id: SessionID.make("ses_high_pref"),
          title: "High preference session",
          directory: "/project",
          updated: TWO_DAYS - 4_000,
          messages: makeUserMessages("hi", 1, 40, "HIGH_PREF_SESSION_SENTINEL"),
        },
      ])

      const ctx: HomeMemoryTriage.TriageContext = {
        model: {
          list: () => Effect.succeed({ data: [decisionModel("opencode", "jev-1.16.0")] }) as never,
        },
        experimental: {
          generate: {
            decisions: (input) => {
              const first = input.input[0]
              const text =
                first?.type === "text"
                  ? first.text
                  : first?.type === "json" && typeof first.value === "object" && first.value !== null && !Array.isArray(first.value) && typeof first.value.transcript === "string"
                    ? first.value.transcript
                    : ""
              if (text.includes("TIMEOUT_SESSION_SENTINEL")) {
                return Deferred.succeed(timeoutStarted, undefined).pipe(Effect.andThen(Effect.never))
              }
              if (text.includes("API_ERROR_SESSION_SENTINEL")) return Effect.fail(new Error("upstream 503"))
              if (text.includes("ERROR_ANSWER_SESSION_SENTINEL")) {
                return Effect.succeed({
                  answers: [
                    { type: "predicate", name: "has_preference_or_correction", probability: 0.01 },
                    { type: "predicate", name: "has_durable_fact_or_decision", probability: 0.01 },
                    { type: "predicate", name: "has_recurring_workflow", probability: 0.01 },
                    { type: "error", name: "memory_value", reason: "refusal" },
                  ],
                })
              }
              return Effect.succeed({
                answers: decisionAnswers({ pref: 0.95, fact: 0.4, workflow: 0.1, score: 2.8 }),
              })
            },
          },
        },
      }

      const tick = HomeMemoryPlugin.runMaintenance({
        storage: harness.storage,
        session: harness.session,
        directory: "/tmp/memory",
        skills: "/tmp/skills",
        home: AbsolutePath.make("/tmp/home"),
        triage: HomeMemoryTriage.make(ctx),
      })

      const fiber = yield* Effect.forkChild(tick, { startImmediately: true })
      yield* Deferred.await(timeoutStarted)
      yield* Effect.yieldNow
      yield* TestClock.adjust("10 seconds")
      yield* Fiber.join(fiber)

      expect(harness.created).toHaveLength(1)
      expect(harness.promptedTexts).toHaveLength(1)
      const body = extractConversations(harness.promptedTexts[0] ?? "")
      expect(body).toContain("HIGH_PREF_SESSION_SENTINEL")
      expect(body).toContain("TIMEOUT_SESSION_SENTINEL")
      expect(body).toContain("API_ERROR_SESSION_SENTINEL")
      expect(body).toContain("ERROR_ANSWER_SESSION_SENTINEL")
      // High-priority preference ranks above degraded fallback sessions (priority 1.5),
      // while degraded sessions keep recency order (timeout -> api_error -> error_answer).
      expect(body.indexOf("HIGH_PREF_SESSION_SENTINEL")).toBeLessThan(body.indexOf("TIMEOUT_SESSION_SENTINEL"))
      expect(body.indexOf("TIMEOUT_SESSION_SENTINEL")).toBeLessThan(body.indexOf("API_ERROR_SESSION_SENTINEL"))
      expect(body.indexOf("API_ERROR_SESSION_SENTINEL")).toBeLessThan(body.indexOf("ERROR_ANSWER_SESSION_SENTINEL"))
      expect((harness.store.get("state/global") as { last: number }).last).toBe(TWO_DAYS)

      // Also verify direct scorer returns the degraded neutral fallback verdict on timeout and API failure.
      const directStarted = yield* Deferred.make<void>()
      const directScorer = yield* HomeMemoryTriage.make({
        model: ctx.model,
        experimental: {
          generate: {
            decisions: (input) => {
              const first = input.input[0]
              const text =
                first?.type === "text"
                  ? first.text
                  : first?.type === "json" && typeof first.value === "object" && first.value !== null && !Array.isArray(first.value) && typeof first.value.transcript === "string"
                    ? first.value.transcript
                    : ""
              if (text.includes("HANG")) {
                return Deferred.succeed(directStarted, undefined).pipe(Effect.andThen(Effect.never))
              }
              return Effect.fail(new Error("network down"))
            },
          },
        },
      })()
      expect(Option.isSome(directScorer)).toBe(true)
      if (Option.isSome(directScorer)) {
        const apiVerdict = yield* directScorer.value({
          index: 0,
          title: "err",
          directory: "/project",
          section: "API_ERR",
        })
        expect(apiVerdict).toEqual({ keep: true, priority: 1.5, degraded: true })

        const timeoutFiber = yield* Effect.forkChild(
          directScorer.value({ index: 1, title: "hang", directory: "/project", section: "HANG" }),
          { startImmediately: true },
        )
        yield* Deferred.await(directStarted)
        yield* Effect.yieldNow
        yield* TestClock.adjust("10 seconds")
        expect(yield* Fiber.join(timeoutFiber)).toEqual({ keep: true, priority: 1.5, degraded: true })
      }
    }),
  )
})

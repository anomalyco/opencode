import { describe, expect } from "bun:test"
import { FileSystem } from "@opencode/core/filesystem"
import {
  Clock,
  DateTime,
  Deferred,
  Effect,
  Fiber,
  Latch,
  Layer,
  Option,
  Queue,
  Result,
  Schedule,
  Schema,
  Stream,
} from "effect"
import { TestClock } from "effect/testing"
import { eq, sql } from "drizzle-orm"
import { Agent } from "@opencode/core/agent"
import { App } from "@opencode/core/app"
import { Automation } from "@opencode/core/automation"
import { AutomationTable } from "@opencode/core/automation/sql"
import { AutomationTime } from "@opencode/core/automation/time"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { Flag } from "@opencode/core/flag"
import { Image } from "@opencode/core/image"
import { Instance } from "@opencode/core/instance/service"
import { KVTable } from "@opencode/core/kv/sql"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { filesystem } from "@opencode/util/effect/app-node-platform"
import { FSUtil } from "@opencode/util/fs-util"
import { Bus } from "@opencode/core/bus"
import { Location } from "@opencode/core/location"
import { Machines } from "@opencode/core/machine/machines"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { Permission } from "@opencode/core/permission"
import { PermissionPolicy } from "@opencode/core/permission/policy"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionInboxTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Tool } from "@opencode/core/tool"
import { McpTool } from "@opencode/core/tool/mcp"
import { AutomationTools } from "@opencode/core/tool/plugin/automation"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import type { LocationServices } from "@opencode/core/location-services"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Skill } from "@opencode/core/skill"
import { Config } from "@opencode/core/config"
import { Workspace } from "@opencode/core/workspace"
import path from "node:path"
import { Document, Info } from "@opencode/schema/config"
import type { ConfigPolicy } from "@opencode/schema/config/policy"
import { testEffect } from "./lib/effect"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { imagePassthrough } from "./lib/image"
import { registerToolPlugin } from "./lib/tool"

const enabledDirectory = "/enabled"
const disabledDirectory = "/disabled"
const toggleDirectory = "/toggle"
const missingDirectory = "/missing"

const wakes: Session.ID[] = []
/** Sessions whose doorbell was rung, rather than only poked. */
const rings: Session.ID[] = []
/** Runs inside the next wake, which happens while an automation is running. */
let duringWake: Effect.Effect<void> = Effect.void
const execution = Layer.succeed(
  SessionExecution.Service,
  SessionExecution.Service.of({
    active: Effect.sync(() => new Set()),
    isActive: () => Effect.succeed(false),
    resume: () => Effect.void,
    interrupt: () => Effect.succeed(false),
    wake: (sessionID) =>
      Effect.suspend(() => {
        rings.push(sessionID)
        wakes.push(sessionID)
        const effect = duringWake
        duringWake = Effect.void
        return effect
      }),
    poke: (sessionID) =>
      Effect.suspend(() => {
        wakes.push(sessionID)
        const effect = duringWake
        duringWake = Effect.void
        return effect
      }),
    awaitIdle: () => Effect.void,
  }),
)
const enabledEntries = [
  new Document({
    type: "document",
    info: new Info({
      timezone: "America/New_York",
    }),
  }),
]
const disabledEntries = [
  new Document({
    type: "document",
    info: new Info({
      automations: false,
    }),
  }),
]
let extraPolicies: ConfigPolicy.Info[] = []
const enabled = Layer.succeed(
  Config.Service,
  Config.Service.of({
    entries: () =>
      Effect.sync(() =>
        extraPolicies.length
          ? [...enabledEntries, new Document({ type: "document", info: new Info({ policies: extraPolicies }) })]
          : enabledEntries,
      ),
    compatibility: () => Effect.succeed({ claude: [], agents: [] }),
    changes: () => Stream.empty,
  }),
)
const disabled = Config.testLayer(disabledEntries)
/** A location whose config the test changes, counting every config read. */
const toggle = { on: false, reads: 0 }
const toggled = Layer.succeed(
  Config.Service,
  Config.Service.of({
    entries: () =>
      Effect.sync(() => {
        toggle.reads++
        return toggle.on ? enabledEntries : disabledEntries
      }),
    changes: () => Stream.empty,
  }),
)
const virtualDirectories = new Set([enabledDirectory, disabledDirectory, toggleDirectory, missingDirectory])
const remoteDisabledWorkspace = Workspace.ID.make("wrk_remote_disabled")
const folders = { missingNow: false, missingLookups: 0, privateOnlyMissing: false, remoteLookups: 0 }
const slack = { replies: 0, reads: 0, posts: [] as string[], failing: false, messageIDs: [] as SessionMessage.ID[] }
let agentRules: Permission.Ruleset = [{ action: "*", resource: "*", effect: "allow" }]
let availableModels: Model.Info[] = []
let activationGate: Effect.Effect<void> = Effect.void
let readGate: Effect.Effect<void> = Effect.void
let helperGone = false
let helperModel: Model.Ref | undefined = undefined
let threadGone = false

const configureAgent = Layer.effectDiscard(
  Effect.gen(function* () {
    const agents = yield* Agent.Service
    const tools = yield* Tool.Service
    const permission = yield* Permission.Service
    yield* agents.transform((editor) => {
      editor.update(Agent.defaultID, (agent) => {
        agent.permissions = [...agentRules]
      })
      editor.update(Agent.ID.make("helper"), (agent) => {
        agent.mode = "subagent"
        agent.model = helperModel
      })
      editor.update(Agent.ID.make("internal"), (agent) => {
        agent.mode = "subagent"
        agent.hidden = true
      })
      if (helperGone) editor.remove(Agent.ID.make("helper"))
    })
    yield* tools.transform((editor) => {
      editor.add({
        name: "read_thread",
        description: "Read the thread",
        input: Schema.Struct({}),
        output: Schema.Struct({ replies: Schema.Number }),
        options: { namespace: "slack" },
        execute: (_input, context) =>
          permission
            .assert({
              action: "slack_read_thread",
              resources: ["*"],
              sessionID: context.sessionID,
              agent: context.agent,
            })
            .pipe(
              Effect.orDie,
              Effect.andThen(Effect.suspend(() => readGate)),
              Effect.flatMap(() => {
                if (slack.failing) return Effect.fail(new Tool.Error({ message: "Slack is down" }))
                slack.reads++
                slack.messageIDs.push(context.messageID)
                return Effect.succeed({ output: { replies: slack.replies } })
              }),
            ),
      })
      if (threadGone) editor.remove("slack_read_thread")
      editor.add({
        name: "automation",
        description: "The automation making the call, if any",
        input: Schema.Struct({}),
        output: Schema.NullOr(Schema.String),
        options: { namespace: "probe" },
        execute: (_input, context) => Effect.succeed({ output: context.automation?.id ?? null }),
      })
      editor.add({
        name: "read",
        description: "Read a file path through the read permission",
        input: Schema.Struct({ path: Schema.String }),
        options: { namespace: "probe", permission: "read" },
        execute: (input, context) =>
          permission
            .assert({
              action: "read",
              resources: [input.path],
              sessionID: context.sessionID,
              agent: context.agent,
            })
            .pipe(Effect.orDie, Effect.as({ content: "ok" })),
      })
      editor.add({
        name: "post",
        description: "Post a message",
        input: Schema.Struct({ text: Schema.String, channel: Schema.optional(Schema.String) }),
        options: { namespace: "slack" },
        execute: (input, context) =>
          permission
            .assert({
              action: "slack_post",
              resources: [input.channel ?? "general"],
              sessionID: context.sessionID,
              agent: context.agent,
            })
            .pipe(
              Effect.orDie,
              Effect.map(() => {
                slack.posts.push(input.text)
                return { content: "posted" }
              }),
            ),
      })
    })
  }),
)

/** The server's own environment, which the location layers here do not expose directly. */
const localEnvironment = Layer.succeed(
  Environment.Service,
  Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true }),
)

const locations = makeGlobalNode({
  service: LocationServiceMap.Service,
  layer: Layer.effect(
    LocationServiceMap.Service,
    Effect.gen(function* () {
      const app = yield* App.Service
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const saved = yield* PermissionSaved.Service
      const projects = yield* Project.Service
      // Resolve our virtual directories before the scheduler starts: real filesystem I/O during a TestClock step
      // can outlive the step while a tick is still acquiring the Location.
      const places = new Map(
        yield* Effect.forEach([enabledDirectory, disabledDirectory, toggleDirectory, missingDirectory], (dir) =>
          projects
            .resolve(AbsolutePath.make(dir), { persist: false })
            .pipe(Effect.map((project) => [dir, project] as const)),
        ),
      )
      const map = yield* makeLocationServiceMap(
        (ref: Location.Ref): Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError> => {
          const project = places.get(ref.directory)
          if (!project) throw new Error(`Unknown test location: ${ref.directory}`)
          if (ref.workspaceID === remoteDisabledWorkspace) folders.remoteLookups++
          if (ref.directory === missingDirectory && ref.workspaceID === undefined && folders.missingNow) {
            folders.missingLookups++
            return Layer.effectDiscard(
              Effect.fail(
                new FileSystem.DirectoryNotFoundError({ directory: ref.directory, cause: new Error("missing") }),
              ),
            ) as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>
          }
          // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
          return Layer.mergeAll(
            configureAgent.pipe(
              Layer.provideMerge(
                LayerNode.compile(
                  LayerNode.group([
                    App.node,
                    Config.node,
                    Flag.node,
                    Location.node,
                    PluginHooks.node,
                    Skill.node,
                    Tool.node,
                    Agent.node,
                    Permission.node,
                  ]),
                  {
                    replacements: [
                      App.node.replace(Layer.succeed(App.Service, app)),
                      Bus.node.replace(Layer.succeed(Bus.Service, bus)),
                      Config.node.replace(
                        ref.workspaceID === remoteDisabledWorkspace
                          ? disabled
                          : ref.directory === enabledDirectory || ref.directory === missingDirectory
                            ? enabled
                            : ref.directory === toggleDirectory
                              ? toggled
                              : disabled,
                      ),
                      Environment.node.replace(
                        ref.workspaceID
                          ? Layer.succeed(
                              Environment.Service,
                              Environment.workspace(ref.workspaceID, Environment.makeMemoryDriver()),
                            )
                          : localEnvironment,
                      ),
                      Machines.node.mock({
                        caseInsensitive: () => undefined,
                        runningProcesses: () => 0,
                        configureRelays: () => {},
                        transferPolicy: () => ({
                          relayed: () => false,
                          chunkBytes: () => Machines.relayPolicy(false, "public").chunkBytes,
                          gateRead: (effect) => effect,
                          gateWrite: (effect) => effect,
                        }),
                      }),
                      SessionStore.node.replace(Layer.succeed(SessionStore.Service, store)),
                      PermissionSaved.node.replace(Layer.succeed(PermissionSaved.Service, saved)),
                      Location.node.replace(Layer.succeed(Location.Service, { ...ref, project })),
                      Image.node.replace(imagePassthrough),
                      CodeModeSnapshotFile.node.replace(CodeModeSnapshots.memoryLayer),
                    ],
                  },
                ),
              ),
            ),
            Layer.mock(Model.Service, {
              available: () => Effect.sync(() => availableModels),
            }),
            Layer.mock(McpTool.Service, { flush: Effect.void }),
            Layer.mock(Plugin.Service, {
              awaitActivation: Effect.suspend(() => activationGate),
            }),
          ).pipe(Layer.fresh) as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>
        },
      )
      return {
        ...map,
        has: (ref) =>
          folders.privateOnlyMissing && ref.directory === missingDirectory && ref.workspaceID === undefined
            ? Effect.succeed(true)
            : map.has(ref),
      }
    }),
  ),
  deps: [App.node, Bus.node, SessionStore.node, PermissionSaved.node, Project.node],
})
const automationLayer = AppNodeBuilder.build(
  LayerNode.group([
    Database.node,
    Bus.node,
    SessionProjector.node,
    SessionStore.node,
    SessionInbox.node,
    Session.node,
    Automation.node,
    Instance.node,
    LocationServiceMap.node,
  ]),
  [
    Bus.node.replace(Bus.configured({ persist: true })),
    SessionExecution.node.replace(execution),
    LocationServiceMap.node.replace(locations),
    // Virtual directories have nothing to check on disk.
    FSUtil.node.replace(
      makeGlobalNode({
        service: FSUtil.Service,
        layer: Layer.effect(
          FSUtil.Service,
          Effect.map(FSUtil.Service, (real) =>
            FSUtil.Service.of({
              ...real,
              isDir: (target) =>
                virtualDirectories.has(target)
                  ? Effect.sync(() => target !== missingDirectory || !folders.missingNow)
                  : real.isDir(target),
            }),
          ),
        ).pipe(Layer.provide(FSUtil.layer)),
        deps: [filesystem],
      }),
    ),
    Environments.node.replace(
      Layer.mock(Environments.Service, { availability: () => Effect.succeed({ _tag: "Cold" }) }),
    ),
  ],
)
const it = testEffect(automationLayer)
// Input blocks are a full Code Mode feature.

const sessionID = Session.ID.make("ses_automation_test")
const otherID = Session.ID.make("ses_automation_other")
const invocation = Permission.invocation({
  sessionID,
  agent: Agent.defaultID,
  messageID: SessionMessage.ID.make("msg_author"),
  id: Tool.CallID.make("create_automation"),
})

const insertSession = (id: Session.ID, directory: string) =>
  Session.Service.use((sessions) => sessions.create({ id, location: { directory: AbsolutePath.make(directory) } }))

const creator = Session.Service.use((sessions) => sessions.get(sessionID))

const setup = (directory = enabledDirectory) =>
  Effect.gen(function* () {
    yield* insertSession(sessionID, directory)
    wakes.length = 0
    rings.length = 0
    duringWake = Effect.void
    toggle.on = false
    toggle.reads = 0
    folders.missingNow = false
    folders.missingLookups = 0
    folders.privateOnlyMissing = false
    folders.remoteLookups = 0
    slack.replies = 0
    slack.reads = 0
    slack.messageIDs = []
    slack.posts = []
    slack.failing = false
    extraPolicies = []
    agentRules = [{ action: "*", resource: "*", effect: "allow" }]
    availableModels = []
    activationGate = Effect.void
    readGate = Effect.void
    helperGone = false
    helperModel = undefined
    threadGone = false
    return yield* Automation.Service
  })

const setTime = (iso: string) => TestClock.setTime(Date.parse(iso))
const failures = (id: Automation.ID) =>
  Database.Service.use(({ db }) =>
    db
      .select({ failures: AutomationTable.failures })
      .from(AutomationTable)
      .where(eq(AutomationTable.id, id))
      .get()
      .pipe(
        Effect.orDie,
        Effect.map((row) => row?.failures),
      ),
  )
const pending = Database.Service.use(({ db }) =>
  db
    .select({ id: SessionInboxTable.id, sessionID: SessionInboxTable.session_id })
    .from(SessionInboxTable)
    // Run IDs distinguish handoffs from pause notices, which are also synthetic.
    .where(sql`${SessionInboxTable.id} glob 'msg_aut_*'`)
    .all()
    .pipe(Effect.orDie),
)
const pendingIDs = pending.pipe(Effect.map((rows) => rows.map((row) => row.id)))
/** Moves pending prompts into the transcript, as a running Session would. */
const deliver = Effect.gen(function* () {
  const { db } = yield* Database.Service
  yield* SessionInbox.promote(db, yield* Bus.Service, sessionID, "steer")
})
const messageID = (automation: Automation.Info, run: number) =>
  SessionMessage.ID.make(`msg_${automation.id}_${run}${automation.action.type === "code" ? "_send" : ""}`)
const iso = (time: DateTime.Utc | undefined) => time && DateTime.formatIso(time)
const nextDue = (info: Automation.Info) =>
  info.schedule.type === "timer" && info.schedule.state.type !== "done" ? info.schedule.state.nextDue : undefined
const lastOutput = (info: Automation.Info) => (info.last && "output" in info.last ? info.last.output : undefined)
const prompt = (text: string) => ({ type: "prompt" as const, prompt: text })
const code = (text: string, args?: Schema.Json) => ({ type: "code" as const, code: text, args })
const every = (value: string) => ({ type: "every" as const, every: AutomationTime.millis(value)! })
const inMs = (value: string) =>
  Clock.currentTimeMillis.pipe(Effect.map((now) => DateTime.makeUnsafe(now + AutomationTime.millis(value)!)))
const atIn = (value: string) => inMs(value).pipe(Effect.map((at) => ({ type: "at" as const, at })))

describe("Automation", () => {
  it.effect("runs an at automation once, into the creating Session by default", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "build",
        trigger: yield* atIn("5 minutes"),
        action: prompt("check the build"),
      })
      expect(automation).toMatchObject({
        directory: enabledDirectory,
        projectID: (yield* creator).projectID,
        sessionID,
        schedule: {
          type: "timer",
          trigger: { type: "at", at: DateTime.makeUnsafe(5 * 60_000) },
          state: { type: "active", nextDue: DateTime.makeUnsafe(5 * 60_000) },
        },
        action: { type: "prompt", prompt: "check the build", to: { type: "session", sessionID } },
        running: false,
      })

      yield* TestClock.adjust("4 minutes")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([])

      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([messageID(automation, 1)])
      expect(wakes).toEqual([sessionID])
      const { db } = yield* Database.Service
      expect(yield* SessionInbox.find(db, messageID(automation, 1))).toMatchObject({
        type: "synthetic",
        delivery: "steer",
        payload: {
          description: 'Automation "build"',
          text: "check the build",
          metadata: {
            source: "automation",
            automation: { trigger: "schedule", id: automation.id, name: "build", run: 1, dueAt: 300_000, late: false },
          },
        },
      })
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "done", reason: "finished" } },
        runCount: 1,
        last: { type: "fired", output: `Prompted ${sessionID}` },
      })

      yield* TestClock.adjust("10 minutes")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([messageID(automation, 1)])
    }),
  )

  it.effect("parses at times with offsets or in the automation's zone", () =>
    Effect.gen(function* () {
      yield* setTime("2026-11-01T12:00:00Z")
      const automations = yield* setup()
      const now = yield* Clock.currentTimeMillis
      const parse = (value: string, tz = "America/New_York") => {
        const zone = Result.getOrThrow(AutomationTime.zone(tz))
        return AutomationTime.parse(value, zone, now)
      }
      const at = (value: string, tz?: string) => {
        const ms = Option.getOrThrow(parse(value, tz))
        return automations
          .create({ sessionID, name: "at", trigger: { type: "at", at: DateTime.makeUnsafe(ms) }, action: prompt("at") })
          .pipe(Effect.map((automation) => iso(nextDue(automation))))
      }
      expect(yield* at("2026-11-02T14:30:00Z")).toBe("2026-11-02T14:30:00.000Z")
      expect(yield* at("2026-11-02T14:30:00.123Z")).toBe("2026-11-02T14:30:00.123Z")
      expect(yield* at("2026-11-02T14:30:00.123456Z")).toBe("2026-11-02T14:30:00.123Z")
      expect(yield* at("2026-11-02T09:30:00-05:00")).toBe("2026-11-02T14:30:00.000Z")
      expect(yield* at("2026-11-02T09:30:00-0500")).toBe("2026-11-02T14:30:00.000Z")
      expect(yield* at("2026-11-02T09:30-05:00")).toBe("2026-11-02T14:30:00.000Z")
      expect(yield* at("2026-11-02T09:30")).toBe("2026-11-02T14:30:00.000Z")
      expect(yield* at("2026-11-02 09:30:15.5")).toBe("2026-11-02T14:30:15.500Z")
      expect(yield* at("2026-11-02 14:30:00Z")).toBe("2026-11-02T14:30:00.000Z")
      expect(yield* at("2026-11-02T09:30", "Europe/Paris")).toBe("2026-11-02T08:30:00.000Z")
      expect(yield* at("2028-02-29T09:00")).toBe("2028-02-29T14:00:00.000Z")
      expect(yield* at("in 10 minutes")).toBe("2026-11-01T12:10:00.000Z")
      expect(yield* Effect.flip(at("2026-11-01T11:00:00Z"))).toMatchObject({
        _tag: "Automation.InvalidError",
        reason: "Time is in the past: 2026-11-01T11:00:00.000Z",
      })
      expect(Option.isNone(parse("in 0 seconds"))).toBe(true)
    }),
  )

  it.effect("rejects non-ISO and invalid calendar times instead of shifting them", () =>
    Effect.gen(function* () {
      yield* setTime("2026-11-01T12:00:00Z")
      const now = yield* Clock.currentTimeMillis
      const zone = Result.getOrThrow(AutomationTime.zone("America/New_York"))
      const invalid = [
        "Mon, 02 Nov 2026 14:30:00 GMT",
        "Mon Nov 02 2026 15:30:00 GMT+0100 (CET)",
        "2026-11-02 14:30:00 Z",
        "2026-11-02 14:30:00 +02:00",
        "2026-11-02 14:30:00 EST",
        "2026-11-02 14:30:00 UTC",
        "Nov 2, 2026 9:30 AM",
        "next tuesday",
        "2026-11-02",
        "2026-11-02T09:30:00[America/New_York]",
        "2026-11-02T09:30:00-05:00[America/New_York]",
        "2027-02-29T09:00",
        "2027-02-30T09:00",
        "2026-13-01T09:00",
        "2026-11-02T24:00",
        "2026-11-02T09:60",
        "2026-11-02T09:30:60",
        "2026-11-02T09:30:00+24:00",
        "2026-11-02T09:30:00+05:60",
      ]
      for (const value of invalid) {
        expect(Option.isNone(AutomationTime.parse(value, zone, now))).toBe(true)
        expect(AutomationTime.invalid(value)).toBe(
          `Invalid time: ${value}. Use "in 10 minutes", an ISO 8601 timestamp with offset (2026-10-27T14:00:00Z), or a wall-clock time (2026-10-27T09:00).`,
        )
      }
    }),
  )

  it.effect("rejects schedule times outside the DateTime range", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const now = yield* Clock.currentTimeMillis
      const zone = Result.getOrThrow(AutomationTime.zone("UTC"))
      expect(Option.isNone(AutomationTime.parse("in Infinity", zone, now))).toBe(true)
      expect(AutomationTime.invalid("in Infinity")).toBe(
        'Invalid time: in Infinity. Use "in 10 minutes", an ISO 8601 timestamp with offset (2026-10-27T14:00:00Z), or a wall-clock time (2026-10-27T09:00).',
      )
      expect(AutomationTime.parseDuration("Infinity")).toEqual(Result.fail("Invalid duration: Infinity"))
      expect(AutomationTime.parseDuration("1000000000000000 hours")).toEqual(
        Result.fail("Invalid duration: 1000000000000000 hours"),
      )
      for (const ms of [Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER])
        expect(
          yield* Effect.flip(
            automations.create({
              sessionID,
              name: "out of range",
              action: prompt("out of range"),
              trigger: { type: "every", every: ms },
            }),
          ),
        ).toMatchObject({ _tag: "Automation.InvalidError", reason: `Invalid duration: ${ms}` })
    }),
  )

  it.effect("creates, lists, pauses, resumes and deletes", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      expect((yield* automations.list({ projectID: (yield* creator).projectID })).data.map((item) => item.id)).toEqual([
        automation.id,
      ])
      expect(yield* Effect.flip(automations.list({ sessionID: otherID }))).toMatchObject({
        _tag: "Session.NotFoundError",
      })

      expect((yield* automations.pause(automation.id)).schedule.state.type).toBe("paused")
      yield* TestClock.adjust("150 seconds")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([])
      expect(wakes).toEqual([])

      const resumed = yield* automations.resume(automation.id)
      expect(resumed.schedule.state.type).toBe("active")
      expect(iso(nextDue(resumed))).toBe(new Date(180_000).toISOString())
      yield* automations.remove(automation.id)
      expect(yield* Effect.flip(automations.get(automation.id))).toMatchObject({ _tag: "Automation.NotFoundError" })
    }),
  )

  it.effect("runs an active automation now without moving its schedule", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 hour"),
        action: prompt("poll"),
      })

      const ran = yield* automations.runNow(automation.id)
      expect(ran).toMatchObject({ schedule: { state: { type: "active" } }, runCount: 1, last: { type: "fired" } })
      expect(iso(nextDue(ran))).toBe(iso(nextDue(automation)))
      const { db } = yield* Database.Service
      expect(yield* SessionInbox.find(db, messageID(automation, 1))).toMatchObject({
        payload: { metadata: { automation: { trigger: "manual" } } },
      })
      expect(yield* pendingIDs).toEqual([messageID(automation, 1)])

      yield* automations.pause(automation.id)
      expect(yield* Effect.flip(automations.runNow(automation.id))).toMatchObject({ _tag: "Automation.ConflictError" })

      // Updates are validated like create, and a failed one changes nothing.
      for (const [changes, reason] of [
        [{ trigger: every("30 seconds") }, "every must be at least 1 minute"],
        [{ trigger: { type: "cron" as const, cron: "0 * * * *", tz: "Mars/Olympus" } }, "Unknown time zone: Mars/Olympus"],
        [{ expires: yield* inMs("30 minutes") }, "The automation expires before it first runs"],
      ] as const)
        expect(yield* Effect.flip(automations.update(automation.id, changes))).toMatchObject({
          _tag: "Automation.InvalidError",
          reason,
        })
      expect(
        yield* Effect.flip(automations.update(automation.id, { action: code("tools.automation.update({})") })),
      ).toMatchObject({ _tag: "Automation.ConflictError" })
      expect(
        yield* Effect.flip(automations.update(Automation.ID.make("aut_missing"), { name: "x" })),
      ).toMatchObject({ _tag: "Automation.NotFoundError" })
      // A paused automation stays paused, keeping its run count while its schedule moves.
      const renamed = yield* automations.update(automation.id, { name: "poll daily", trigger: every("1 day") })
      expect(renamed).toMatchObject({
        id: automation.id,
        name: "poll daily",
        schedule: { state: { type: "paused" } },
        runCount: 1,
      })
      expect(iso(nextDue(renamed))).toBe(new Date(24 * 60 * 60_000).toISOString())
      // null removes an expiry.
      expect((yield* automations.update(automation.id, { expires: yield* inMs("2 days") })).time.expires).toBeDefined()
      expect((yield* automations.update(automation.id, { expires: null })).time.expires).toBeUndefined()
    }),
  )

  it.effect("rejects tool-created code and child actions if the session switched agents during the model request", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const helper = Agent.ID.make("helper")
      yield* sessions.setPermissions({ sessionID, permissions: [{ action: "*", resource: "*", effect: "allow" }] })
      yield* sessions.switchAgent({ sessionID, agent: helper })
      for (const action of [code("return"), { ...prompt("triage"), to: { type: "subagent" as const, agent: helper } }]) {
        const stale = automations.create({ sessionID, name: "stale", trigger: every("1 minute"), action }, invocation)
        expect(yield* Effect.flip(stale)).toMatchObject({
          _tag: "Automation.InvalidError",
          reason: expect.stringContaining("current agent"),
        })
      }
      expect((yield* automations.list()).data).toEqual([])
    }),
  )

  it.effect("rejects tool updates to a kept action after the session switched agents", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const automation = yield* automations.create(
        { sessionID, name: "code", trigger: every("1 minute"), action: code("return") },
        invocation,
      )
      yield* sessions.switchAgent({ sessionID, agent: Agent.ID.make("helper") })
      expect(
        yield* Effect.flip(
          automations.update(automation.id, { action: { type: "code", state: { step: 1 } } }, invocation),
        ),
      ).toMatchObject({
        _tag: "Automation.InvalidError",
        reason: "Use the session's current agent for the automation",
      })
      expect(
        yield* automations.update(automation.id, { action: { type: "code", state: { step: 1 } } }),
      ).toMatchObject({
        action: { state: { step: 1 } },
      })
    }),
  )

  it.effect("sends a prompt to another existing Session", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      yield* insertSession(otherID, enabledDirectory)
      const automation = yield* automations.create({
        sessionID,
        name: "nudge",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "nudge", to: { type: "session", sessionID: otherID } },
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* pending).toEqual([{ id: messageID(automation, 1), sessionID: otherID }])
      expect(wakes).toEqual([otherID])

      const { db } = yield* Database.Service
      yield* db
        .insert(ProjectTable)
        .values({ id: Project.ID.make("prj_elsewhere"), worktree: AbsolutePath.make("/elsewhere"), sandboxes: [] })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .update(SessionTable)
        .set({ project_id: Project.ID.make("prj_elsewhere") })
        .where(eq(SessionTable.id, otherID))
        .run()
        .pipe(Effect.orDie)
      expect(
        yield* Effect.flip(
          automations.create({
            sessionID,
            name: "reach",
            trigger: every("1 hour"),
            action: { type: "prompt", prompt: "x", to: { type: "session", sessionID: otherID } },
          }),
        ),
      ).toMatchObject({ reason: `Session ${otherID} is in another project` })
      // An unchanged prompt still validates its target.
      expect(yield* Effect.flip(automations.update(automation.id, { name: "nudge again" }))).toMatchObject({
        reason: `Session ${otherID} is in another project`,
      })

      // A target that moves away after creation pauses the automation rather than prompting outside the project.
      const reason = `Target session ${otherID} moved to another project`
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 1,
        last: { output: reason },
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      const sessions = yield* Session.Service
      expect(yield* sessions.inbox(sessionID)).toMatchObject([
        {
          type: "synthetic",
          payload: {
            text: `Automation "nudge" (${automation.id}) paused: ${reason}`,
          },
        },
      ])
      expect(wakes).toEqual([otherID, sessionID])
    }),
  )

  it.effect("starts a child of the creating Session with the agent on each run, without waking the parent", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const helper = Agent.ID.make("helper")
      const automation = yield* automations.create({
        sessionID,
        name: "triage",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "triage the inbox", to: { type: "subagent", agent: helper } },
      })
      expect(automation.action).toEqual({
        type: "prompt",
        prompt: "triage the inbox",
        to: { type: "subagent", agent: helper },
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      yield* TestClock.adjust("1 minute")
      yield* automations.tick

      const rows = yield* pending
      expect(rows.map((row) => row.id)).toEqual([messageID(automation, 1), messageID(automation, 2)])
      const children = rows.map((row) => row.sessionID)
      // One child per run, with an id derived from the run so a retry adopts it rather than starting another.
      expect(children).toEqual([Session.ID.make(`ses_${automation.id}_1`), Session.ID.make(`ses_${automation.id}_2`)])
      // Only the children are woken; the parent hears nothing.
      expect(wakes).toEqual(children)
      const sessions = yield* Session.Service
      expect(yield* sessions.get(children[0]!)).toMatchObject({
        parentID: sessionID,
        agent: helper,
        title: "triage",
        location: { directory: enabledDirectory },
      })
      expect(yield* automations.get(automation.id)).toMatchObject({
        runCount: 2,
        last: { output: `Started subagent ${children[1]}` },
      })
    }),
  )

  it.effect("validates a retained subagent prompt without asking for its permission again", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const helper = Agent.ID.make("helper")
      const automation = yield* automations.create({
        sessionID,
        name: "triage",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "triage the inbox", to: { type: "subagent", agent: helper } },
      })
      const map = yield* LocationServiceMap.Service
      const ref = Location.Ref.make({ directory: AbsolutePath.make(enabledDirectory) })

      // A new ask rule does not prompt again for the unchanged subagent target.
      agentRules = [
        { action: "*", resource: "*", effect: "allow" },
        { action: "subagent", resource: helper, effect: "ask" },
      ]
      yield* map.invalidate(ref)
      expect(yield* automations.update(automation.id, { name: "renamed" })).toMatchObject({ name: "renamed" })

      // The subagent is still validated.
      helperGone = true
      yield* map.invalidate(ref)
      expect(yield* Effect.flip(automations.update(automation.id, { name: "still checking" }))).toMatchObject({
        _tag: "Automation.InvalidError",
        reason: `Unknown subagent: ${helper}`,
      })
    }),
  )

  it.effect("starts a prompt subagent on the model the automation names", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const helper = Agent.ID.make("helper")
      helperModel = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("agent-default") })
      yield* sessions.switchModel({
        sessionID,
        model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("parent") }),
      })
      availableModels = [
        {
          ...Model.Info.default(Provider.ID.make("test"), Model.ID.make("subagent")),
          variants: [{ id: Model.VariantID.make("low") }],
        },
      ]
      const model = Model.Ref.parse("test/subagent#low")
      const automation = yield* automations.create({
        sessionID,
        name: "triage",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "triage the inbox", to: { type: "subagent", agent: helper, model } },
      })
      const inherited = yield* automations.create({
        sessionID,
        name: "triage without a model",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "triage the inbox", to: { type: "subagent", agent: helper } },
      })
      expect(automation.action).toEqual({
        type: "prompt",
        prompt: "triage the inbox",
        to: { type: "subagent", agent: helper, model },
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      // to.model wins over both the agent's model and the creating Session's.
      expect(yield* sessions.get(Session.ID.make(`ses_${automation.id}_1`))).toMatchObject({
        agent: helper,
        model: { providerID: "test", id: "subagent", variant: "low" },
      })
      // Without to.model the agent's model wins over the creating Session's.
      expect(yield* sessions.get(Session.ID.make(`ses_${inherited.id}_1`))).toMatchObject({
        agent: helper,
        model: { providerID: "test", id: "agent-default" },
      })

      // A model that goes away before the next run pauses the automation without starting another child.
      yield* automations.pause(inherited.id)
      availableModels = []
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 1,
        last: { type: "failed", output: expect.stringContaining('Model "test/subagent" is not available') },
      })
      const children = (yield* sessions.list({ parentID: sessionID })).data.map((session) => session.id)
      expect(children).toHaveLength(2)
      expect(children).not.toContain(Session.ID.make(`ses_${automation.id}_2`))
    }),
  )

  it.effect("starts a code handoff's child on the model it names", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      helperModel = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("agent-default") })
      yield* sessions.switchModel({
        sessionID,
        model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("parent") }),
      })
      availableModels = [Model.Info.default(Provider.ID.make("test"), Model.ID.make("subagent"))]
      const automation = yield* automations.create({
        sessionID,
        name: "triage",
        trigger: every("1 minute"),
        action: code(
          `return { done: true, send: { to: { subagent: "helper", model: "test/subagent" }, prompt: "triage" } }`,
        ),
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      const child = Session.ID.make(`ses_${automation.id}_1`)
      expect(yield* sessions.get(child)).toMatchObject({
        agent: "helper",
        model: { providerID: "test", id: "subagent" },
      })
      expect(yield* automations.get(automation.id)).toMatchObject({ last: { output: `Started subagent ${child}` } })
    }),
  )

  it.effect("keeps inheriting the creating Session's model when a subagent target names none", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const inherited = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("parent") })
      yield* sessions.switchModel({ sessionID, model: inherited })
      const automation = yield* automations.create({
        sessionID,
        name: "triage",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "triage the inbox", to: { type: "subagent", agent: Agent.ID.make("helper") } },
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* sessions.get(Session.ID.make(`ses_${automation.id}_1`))).toMatchObject({ model: inherited })
    }),
  )

  it.effect("rejects an unavailable model when the automation is created", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      expect(
        yield* Effect.flip(
          automations.create({
            sessionID,
            name: "triage",
            trigger: every("1 minute"),
            action: {
              type: "prompt",
              prompt: "triage",
              to: { type: "subagent", agent: Agent.ID.make("helper"), model: Model.Ref.parse("missing/model") },
            },
          }),
        ),
      ).toMatchObject({
        _tag: "Automation.InvalidError",
        reason: expect.stringContaining('Model "missing/model" is not available'),
      })
    }),
  )

  it.effect("adopts the child a crashed run already started", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const model = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("subagent") })
      availableModels = [Model.Info.default(model.providerID, model.id)]
      const automation = yield* automations.create({
        sessionID,
        name: "triage",
        trigger: yield* atIn("1 minute"),
        action: {
          type: "prompt",
          prompt: "once",
          to: { type: "subagent", agent: Agent.ID.make("helper"), model: Model.Ref.parse("test/subagent") },
        },
      })
      yield* TestClock.adjust("1 minute")
      // The previous process started run 1's child on the same model, admitted its prompt, and died before advancing
      // the row. The child's stored model variant defaults, which must match a target without one.
      const child = Session.ID.make(`ses_${automation.id}_1`)
      yield* sessions.create({
        id: child,
        parentID: sessionID,
        agent: Agent.ID.make("helper"),
        model,
        title: "triage",
      })
      yield* sessions.synthetic({ sessionID: child, id: messageID(automation, 1), text: "once", resume: false })

      yield* automations.tick
      expect(yield* pending).toEqual([{ id: messageID(automation, 1), sessionID: child }])
      expect((yield* sessions.list({ parentID: sessionID })).data.map((session) => session.id)).toEqual([child])
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 1,
      })
    }),
  )

  it.effect("refuses to adopt a crashed run's child that is on another model", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      availableModels = [Model.Info.default(Provider.ID.make("test"), Model.ID.make("subagent"))]
      const automation = yield* automations.create({
        sessionID,
        name: "triage",
        trigger: yield* atIn("1 minute"),
        action: {
          type: "prompt",
          prompt: "once",
          to: { type: "subagent", agent: Agent.ID.make("helper"), model: Model.Ref.parse("test/subagent") },
        },
      })
      yield* TestClock.adjust("1 minute")
      // The child a crashed run left behind is on a different model, so the retry must not prompt it.
      yield* sessions.create({
        id: Session.ID.make(`ses_${automation.id}_1`),
        parentID: sessionID,
        agent: Agent.ID.make("helper"),
        model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("other") }),
        title: "triage",
      })

      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        last: { type: "failed", output: expect.stringContaining("has a different parent, agent, model or project") },
      })
      expect(yield* pending).toEqual([])
    }),
  )

  it.effect("allows any agent that can run as a subagent, and rejects hidden and primary-only agents", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const create = (agent: string) =>
        automations.create(
          {
            sessionID,
            name: "x",
            trigger: every("1 hour"),
            action: { ...prompt("x"), to: { type: "subagent", agent: Agent.ID.make(agent) } },
          },
          invocation,
        )
      const automation = yield* create("helper")
      expect(automation.schedule.state.type).toBe("active")
      expect(yield* Effect.flip(create("nobody"))).toMatchObject({ reason: "Unknown subagent: nobody" })
      expect(yield* Effect.flip(create("internal"))).toMatchObject({ reason: "Subagent internal is hidden" })
      expect(yield* Effect.flip(create(Agent.defaultID))).toMatchObject({
        reason: `Agent ${Agent.defaultID} is primary-only`,
      })

      // An agent the creating Session's `subagent` permission denies is out too.
      agentRules = [
        { action: "*", resource: "*", effect: "allow" },
        { action: "subagent", resource: "helper", effect: "deny" },
      ]
      const map = yield* LocationServiceMap.Service
      const ref = Location.Ref.make({ directory: AbsolutePath.make(enabledDirectory) })
      yield* map.invalidate(ref)
      expect(yield* Effect.flip(create("helper"))).toMatchObject({
        _tag: "Permission.BlockedError",
        message: "Permission denied: subagent",
      })

      agentRules = [{ action: "subagent", resource: "helper", effect: "ask" }]
      yield* map.invalidate(ref)
      expect(yield* Effect.flip(create("helper"))).toMatchObject({
        _tag: "Permission.BlockedError",
        message: expect.stringContaining("Permission subagent needs approval"),
      })

      // An agent that is gone by the time a run comes up pauses the automation.
      agentRules = [{ action: "*", resource: "*", effect: "allow" }]
      helperGone = true
      yield* map.invalidate(ref)
      yield* TestClock.adjust("1 hour")
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 0,
        last: { output: "Unknown subagent: helper" },
      })
      expect(yield* pending).toEqual([])
    }),
  )

  it.effect("runs without a Session in the given directory, and needs a target for a prompt", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      // Created in the directory's own project, which a sessionless automation there resolves to.
      const target = (yield* sessions.create({ location: { directory: AbsolutePath.make(enabledDirectory) } })).id
      const automation = yield* automations.create({
        name: "standalone",
        directory: enabledDirectory,
        trigger: yield* atIn("1 minute"),
        action: { type: "prompt", prompt: "hello", to: { type: "session", sessionID: target } },
      })
      expect(automation).toMatchObject({ sessionID: undefined, directory: enabledDirectory })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* pending).toEqual([{ id: messageID(automation, 1), sessionID: target }])

      expect(
        yield* Effect.flip(
          automations.create({ name: "x", directory: enabledDirectory, trigger: every("1 hour"), action: prompt("x") }),
        ),
      ).toMatchObject({ reason: "A prompt action needs `to` when there is no session" })
      expect(
        yield* Effect.flip(
          automations.create({
            name: "x",
            directory: enabledDirectory,
            trigger: every("1 hour"),
            action: { type: "prompt", prompt: "x", to: { type: "subagent", agent: Agent.ID.make("helper") } },
          }),
        ),
      ).toMatchObject({ reason: "A prompt to a subagent needs a session to be its parent" })
      expect(
        yield* Effect.flip(
          automations.create({ name: "x", directory: enabledDirectory, trigger: every("1 hour"), action: code("") }),
        ),
      ).toMatchObject({ reason: "A code action needs a session" })
      expect(
        yield* Effect.flip(
          automations.create({
            name: "x",
            directory: enabledDirectory,
            trigger: every("1 hour"),
            action: { type: "shell", command: "echo x" },
          }),
        ),
      ).toMatchObject({ reason: "A shell action needs a session" })
      expect(
        yield* Effect.flip(
          automations.create({
            name: "x",
            directory: "relative",
            trigger: every("1 hour"),
            action: { type: "prompt", prompt: "x", to: { type: "session", sessionID: target } },
          }),
        ),
      ).toMatchObject({ reason: "Directory must be an absolute path: relative" })
    }),
  )

  it.effect("refuses every action from a session confined to a workspace environment", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const sandboxed = yield* sessions.create({
        location: {
          directory: AbsolutePath.make(enabledDirectory),
          workspaceID: Workspace.ID.make("wrk_automation_create"),
        },
      })
      for (const action of [prompt("ping"), { type: "shell" as const, command: "echo x" }, code("return")])
        expect(
          yield* Effect.flip(
            automations.create({
              sessionID: sandboxed.id,
              name: "sandboxed",
              trigger: yield* atIn("5 minutes"),
              action,
            }),
          ),
        ).toMatchObject({
          reason: "Create or update an automation from a local session, not one in a workspace environment",
        })
      expect((yield* automations.list()).data).toEqual([])
    }),
  )

  it.effect("pauses a code action whose session becomes confined to a workspace environment", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "read",
        trigger: every("1 minute"),
        action: code("await tools.slack.read_thread({})"),
      })
      const session = yield* creator
      const bus = yield* Bus.Service
      yield* bus.publish(SessionEvent.Moved, {
        sessionID,
        location: {
          directory: AbsolutePath.make(enabledDirectory),
          workspaceID: Workspace.ID.make("wrk_automation_run"),
        },
        projectID: session.projectID,
      })

      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(slack.reads).toBe(0)
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 0,
        last: { output: "The session that authorized this automation's tools runs in a workspace environment" },
      })
    }),
  )

  it.effect("stops at expires", () =>
    Effect.gen(function* () {
      yield* setTime("2026-10-26T12:00:00Z")
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("10 minutes"),
        expires: DateTime.makeUnsafe("2026-10-26T12:25:00Z"),
        action: prompt("poll"),
      })
      expect(iso(automation.time.expires)).toBe("2026-10-26T12:25:00.000Z")
      for (const _ of [1, 2, 3]) {
        yield* TestClock.adjust("10 minutes")
        yield* automations.tick
        yield* deliver
      }
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 2,
      })
      expect(
        yield* Effect.flip(
          automations.create({
            sessionID,
            name: "late",
            trigger: yield* atIn("2 hours"),
            expires: yield* inMs("1 hour"),
            action: prompt("x"),
          }),
        ),
      ).toMatchObject({ reason: "The automation expires before it first runs" })
    }),
  )

  it.effect("runs a slot once when its state, action or expiry changes during the run", () =>
    Effect.gen(function* () {
      yield* setTime("2026-10-26T12:00:00Z")
      const automations = yield* setup()
      const poll = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("10 minutes"),
        action: code('return { send: { prompt: "poll" } }'),
      })
      yield* TestClock.adjust("10 minutes")
      duringWake = automations
        .update(poll.id, { action: { type: "code", state: { updated: true } } })
        .pipe(Effect.orDie, Effect.asVoid)
      yield* automations.tick
      yield* deliver
      // The same tick time finds nothing due: the run advanced the schedule and kept the new state.
      yield* automations.tick
      const updated = yield* automations.get(poll.id)
      expect(updated).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 1,
        action: { state: { updated: true } },
      })
      expect(iso(nextDue(updated))).toBe("2026-10-26T12:20:00.000Z")
      yield* automations.remove(poll.id)

      const once = yield* automations.create({
        sessionID,
        name: "once",
        trigger: yield* atIn("10 minutes"),
        action: prompt("once"),
      })
      yield* TestClock.adjust("10 minutes")
      duringWake = automations.update(once.id, { action: prompt("once more") }).pipe(Effect.orDie, Effect.asVoid)
      yield* automations.tick
      yield* deliver
      yield* automations.tick
      expect(yield* automations.get(once.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 1,
        action: { prompt: "once more" },
      })
      yield* automations.remove(once.id)

      // The last slot before the old expiry goes on to the next one under the new expiry.
      const last = yield* automations.create({
        sessionID,
        name: "last",
        trigger: every("10 minutes"),
        expires: yield* inMs("15 minutes"),
        action: prompt("last"),
      })
      yield* TestClock.adjust("10 minutes")
      duringWake = inMs("1 hour").pipe(
        Effect.flatMap((expires) => automations.update(last.id, { expires })),
        Effect.orDie,
        Effect.asVoid,
      )
      yield* automations.tick
      yield* deliver
      yield* automations.tick
      const extended = yield* automations.get(last.id)
      expect(extended).toMatchObject({ schedule: { state: { type: "active" } }, runCount: 1 })
      expect(iso(nextDue(extended))).toBe("2026-10-26T12:40:00.000Z")

      // An expiry shortened during a run ends the automation when its next slot comes after it.
      yield* TestClock.adjust("10 minutes")
      duringWake = inMs("5 minutes").pipe(
        Effect.flatMap((expires) => automations.update(last.id, { expires })),
        Effect.orDie,
        Effect.asVoid,
      )
      yield* automations.tick
      yield* deliver
      yield* TestClock.adjust("10 minutes")
      yield* automations.tick
      expect(yield* automations.get(last.id)).toMatchObject({ schedule: { state: { type: "done" } }, runCount: 2 })
    }),
  )

  it.effect("restarts a finished repeating automation when its expiry is removed", () =>
    Effect.gen(function* () {
      yield* setTime("2026-10-26T12:00:00Z")
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("10 minutes"),
        expires: DateTime.makeUnsafe("2026-10-26T12:15:00Z"),
        action: prompt("poll"),
      })
      yield* TestClock.adjust("10 minutes")
      yield* automations.tick
      yield* deliver
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 1,
      })

      const restarted = yield* automations.update(automation.id, { expires: null })
      expect(restarted).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 1,
        time: { expires: undefined },
      })
      expect(iso(nextDue(restarted))).toBe("2026-10-26T12:20:00.000Z")
      yield* TestClock.adjust("10 minutes")
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 2,
      })
    }),
  )

  it.effect("keeps what a run or pause recorded while an update waited for approval", () =>
    Effect.gen(function* () {
      yield* setTime("2026-10-26T12:00:00Z")
      const automations = yield* setup()
      // The update's subagent check waits here, as it would on a permission ask, until the test lets it go on.
      const blocked = Effect.fnUntraced(function* (id: Automation.ID, update: Automation.ServiceUpdateInput) {
        const waiting = yield* Deferred.make<void>()
        const approved = yield* Deferred.make<void>()
        activationGate = Effect.suspend(() => {
          activationGate = Effect.void
          return Deferred.succeed(waiting, undefined).pipe(Effect.andThen(Deferred.await(approved)))
        })
        const fiber = yield* automations.update(id, update).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(waiting)
        return Deferred.succeed(approved, undefined).pipe(Effect.andThen(Fiber.join(fiber)))
      })
      const helper = {
        type: "prompt" as const,
        prompt: "poll",
        to: { type: "subagent" as const, agent: Agent.ID.make("helper") },
      }

      const poll = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("10 minutes"),
        action: prompt("poll"),
      })
      yield* TestClock.adjust("10 minutes")
      const approve = yield* blocked(poll.id, { action: helper })
      yield* automations.tick
      yield* deliver
      yield* approve
      // The same tick time finds nothing due: the update kept the slot the run moved on from.
      yield* automations.tick
      const updated = yield* automations.get(poll.id)
      expect(updated).toMatchObject({ schedule: { state: { type: "active" } }, runCount: 1, action: helper })
      expect(iso(nextDue(updated))).toBe("2026-10-26T12:20:00.000Z")
      yield* automations.remove(poll.id)

      const once = yield* automations.create({
        sessionID,
        name: "once",
        trigger: yield* atIn("10 minutes"),
        action: prompt("once"),
      })
      yield* TestClock.adjust("10 minutes")
      const finish = yield* blocked(once.id, { action: helper })
      yield* automations.tick
      yield* deliver
      yield* finish
      yield* automations.tick
      expect(yield* automations.get(once.id)).toMatchObject({ schedule: { state: { type: "done" } }, runCount: 1 })
      yield* automations.remove(once.id)

      const paused = yield* automations.create({
        sessionID,
        name: "paused",
        trigger: every("10 minutes"),
        action: prompt("paused"),
      })
      const resume = yield* blocked(paused.id, { action: helper })
      yield* automations.pause(paused.id)
      yield* resume
      expect(yield* automations.get(paused.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        action: helper,
      })
    }),
  )

  it.effect("reads rows as older builds wrote them", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const { db } = yield* Database.Service
      const now = yield* Clock.currentTimeMillis
      const projectID = (yield* creator).projectID
      const agent = Agent.ID.make("build")
      const watch = { type: "event" as const, server: "ci", event: "build.changed" }
      const row = (id: string, values: Partial<typeof AutomationTable.$inferInsert>) => ({
        id: Automation.ID.make(id),
        project_id: projectID,
        session_id: sessionID,
        directory: enabledDirectory,
        name: id,
        trigger: { type: "every" as const, every: "1 hour" },
        tz: "UTC",
        action: { type: "prompt" as const, prompt: "Run", to: { session: sessionID } },
        time_created: now,
        time_updated: now,
        ...values,
      })
      yield* db
        .insert(AutomationTable)
        .values([
          row("aut_timer", { next_due_at: now + 1 }),
          row("aut_done", { status: "done" }),
          // A watch before its first open, and one from the first build, whose position also had an `id`.
          row("aut_watch", { trigger: watch, status: "paused", event_position: { agent } }),
          row("aut_first_watch", {
            trigger: watch,
            status: "done",
            event_position: { agent, cursor: null, id: "evt" } as { agent: Agent.ID },
          }),
        ])
        .run()
        .pipe(Effect.orDie)
      expect((yield* automations.list()).data.map((item) => `${item.id} ${item.schedule.state.type}`)).toEqual([
        "aut_done done",
        "aut_first_watch done",
        "aut_timer active",
        "aut_watch paused",
      ])
    }),
  )

  it.effect("a run in flight leaves alone a trigger an older build replaced", () =>
    Effect.gen(function* () {
      yield* setTime("2026-10-26T12:00:00Z")
      const automations = yield* setup()
      const { db } = yield* Database.Service
      const poll = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("10 minutes"),
        action: prompt("poll"),
      })
      yield* TestClock.adjust("10 minutes")
      const later = Date.parse("2026-10-26T14:00:00Z")
      // An older build's update writes the new trigger and its first slot.
      duringWake = db
        .update(AutomationTable)
        .set({ trigger: { type: "at", at: new Date(later).toISOString() }, next_due_at: later })
        .where(eq(AutomationTable.id, poll.id))
        .run()
        .pipe(Effect.orDie, Effect.asVoid)
      yield* automations.tick
      const updated = yield* automations.get(poll.id)
      expect(updated).toMatchObject({ schedule: { state: { type: "active" } }, runCount: 1 })
      expect(iso(nextDue(updated))).toBe("2026-10-26T14:00:00.000Z")
    }),
  )
  it.effect("never runs a slot that only comes up after expires, after downtime or on resume", () =>
    Effect.gen(function* () {
      yield* setTime("2026-10-26T12:00:00Z")
      const automations = yield* setup()
      const poll = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("10 minutes"),
        expires: DateTime.makeUnsafe("2026-10-26T12:25:00Z"),
        action: prompt("poll"),
      })
      const once = yield* automations.create({
        sessionID,
        name: "once",
        trigger: yield* atIn("10 minutes"),
        expires: yield* inMs("20 minutes"),
        action: prompt("once"),
      })
      yield* automations.pause(once.id)
      yield* TestClock.adjust("30 minutes")
      yield* automations.tick
      expect(yield* automations.get(poll.id)).toMatchObject({
        schedule: { state: { type: "done", reason: "expired" } },
        runCount: 0,
        last: { type: "expired" },
      })
      expect(yield* automations.resume(once.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 0,
      })
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([])
    }),
  )

  it.effect("drops a run's result when another process recorded a run meanwhile", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      yield* TestClock.adjust("1 minute")
      // Another leader records this run while ours is still admitting it.
      const { db } = yield* Database.Service
      duringWake = db
        .update(AutomationTable)
        .set({ run_count: 1, last_outcome: "fired", last_output: "other" })
        .where(eq(AutomationTable.id, automation.id))
        .run()
        .pipe(Effect.orDie, Effect.asVoid)
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({ runCount: 1, last: { output: "other" } })
    }),
  )

  it.effect("runs once after downtime, marked late, and keeps the phase", () =>
    Effect.gen(function* () {
      yield* setTime("2026-10-26T12:00:00Z")
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("10 minutes"),
        action: prompt("poll"),
      })

      yield* setTime("2026-10-26T13:05:00Z")
      yield* automations.tick
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([messageID(automation, 1)])
      expect(yield* automations.get(automation.id)).toMatchObject({ runCount: 1, last: { type: "late" } })
      expect(iso(nextDue(yield* automations.get(automation.id)))).toBe("2026-10-26T13:10:00.000Z")
    }),
  )

  it.effect("skips a run while the previous prompt is unconsumed", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([messageID(automation, 1)])
      expect(yield* automations.get(automation.id)).toMatchObject({ runCount: 1, last: { type: "skipped" } })
      // The skip wakes the Session again in case the wake after admission was lost.
      expect(wakes).toEqual([sessionID, sessionID])

      yield* deliver
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([messageID(automation, 2)])
    }),
  )

  it.effect("does not admit a timer into a worker closed after scheduling", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const timer = yield* automations.create({
        sessionID,
        name: "check",
        trigger: every("1 minute"),
        action: prompt("check"),
      })
      yield* sessions.setMetadata({ sessionID, metadata: CodeModeAgents.closedMetadata(sessionID, undefined) })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* sessions.inbox(sessionID)).toEqual([])
      expect(wakes).toEqual([])
      expect(yield* automations.get(timer.id)).toMatchObject({
        runCount: 0,
        last: { type: "failed", output: expect.stringContaining("closed and read-only") },
      })
    }),
  )

  it.effect("keeps a timer notice behind a staged revert, including on coalesce and leader takeover", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const bus = yield* Bus.Service
      const boundary = yield* sessions.prompt({ sessionID, text: "boundary", resume: false })
      yield* deliver
      yield* bus.publish(SessionEvent.RevertEvent.Staged, {
        sessionID,
        revert: { messageID: boundary.id, files: [] },
      })
      const timer = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* automations.get(timer.id)).toMatchObject({ runCount: 1, last: { type: "skipped" } })
      const runner = yield* Effect.forkChild(automations.run, { startImmediately: true })
      yield* TestClock.adjust("1 second")
      yield* Fiber.interrupt(runner)
      expect(wakes).toEqual([])
      expect((yield* sessions.get(sessionID)).revert?.messageID).toBe(boundary.id)
      expect(yield* pendingIDs).toEqual([messageID(timer, 1)])
    }),
  )

  it.effect("does not duplicate a prompt admitted before a crash", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      const automation = yield* automations.create({
        sessionID,
        name: "once",
        trigger: yield* atIn("1 minute"),
        action: prompt("once"),
      })
      yield* TestClock.adjust("1 minute")
      // The previous process admitted run 1 and died before advancing the row.
      yield* sessions.synthetic({ sessionID, id: messageID(automation, 1), text: "once", resume: false })

      yield* automations.tick
      expect(yield* pendingIDs).toEqual([messageID(automation, 1)])
      expect(wakes).toEqual([sessionID])
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 1,
      })
    }),
  )

  it.effect("keeps automations when their creating Session is deleted, and pauses when a target is gone", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      yield* insertSession(otherID, enabledDirectory)
      const elsewhere = yield* automations.create({
        sessionID: otherID,
        name: "elsewhere",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "go", to: { type: "session", sessionID: otherID } },
      })
      const child = yield* automations.create({
        sessionID,
        name: "child",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "go", to: { type: "subagent", agent: Agent.ID.make("helper") } },
      })
      const targeted = yield* automations.create({
        sessionID: otherID,
        name: "targeted",
        trigger: every("1 minute"),
        action: { type: "prompt", prompt: "go", to: { type: "session", sessionID } },
      })
      const coded = yield* automations.create({
        sessionID,
        name: "coded",
        trigger: every("1 minute"),
        action: code("return"),
      })
      const { db } = yield* Database.Service
      yield* db.delete(SessionTable).where(eq(SessionTable.id, sessionID)).run().pipe(Effect.orDie)
      expect((yield* automations.list()).data.map((item) => item.id)).toEqual([
        elsewhere.id,
        child.id,
        targeted.id,
        coded.id,
      ])

      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* automations.get(elsewhere.id)).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 1,
      })
      expect(yield* automations.get(child.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 0,
        last: { output: "The session that created this automation no longer exists" },
      })
      expect(yield* automations.get(targeted.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 0,
        last: { output: `Target session ${sessionID} no longer exists` },
      })
      expect(yield* automations.get(coded.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 0,
        last: { output: "The session that authorized this automation's tools no longer exists" },
      })
      const sessions = yield* Session.Service
      const notices = yield* sessions.inbox(otherID)
      expect(notices.find((item) => item.id === messageID(elsewhere, 1))).toMatchObject({
        type: "synthetic",
        payload: { text: "go", description: 'Automation "elsewhere"' },
      })
      expect(notices.filter((item) => item.id !== messageID(elsewhere, 1))).toMatchObject([
        {
          type: "synthetic",
          payload: {
            text: `Automation "targeted" (${targeted.id}) paused: Target session ${sessionID} no longer exists`,
          },
        },
      ])
    }),
  )

  it.effect("rejects creation when automations is false", () =>
    Effect.gen(function* () {
      const automations = yield* setup(disabledDirectory)
      expect(
        yield* Effect.flip(
          automations.create({ sessionID, name: "x", trigger: yield* atIn("1 minute"), action: prompt("x") }),
        ),
      ).toMatchObject({ _tag: "Automation.DisabledError" })

      expect((yield* automations.list()).data).toEqual([])
    }),
  )

  it.effect("hides and refuses automations while their location has automations off", () =>
    Effect.gen(function* () {
      const automations = yield* setup(toggleDirectory)
      toggle.on = true
      const { id, projectID } = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      expect((yield* automations.list({ projectID })).data.map((item) => item.id)).toEqual([id])

      toggle.on = false
      expect((yield* automations.list()).data).toEqual([])
      expect((yield* automations.list({ projectID })).data).toEqual([])
      expect(yield* Effect.flip(automations.get(id))).toMatchObject({ _tag: "Automation.DisabledError" })
      expect(yield* Effect.flip(automations.list({ sessionID }))).toMatchObject({ _tag: "Automation.DisabledError" })
      expect(yield* Effect.flip(automations.pause(id))).toMatchObject({ _tag: "Automation.DisabledError" })
      expect(yield* Effect.flip(automations.remove(id))).toMatchObject({ _tag: "Automation.DisabledError" })

      toggle.on = true
      yield* automations.remove(id)
      expect((yield* automations.list()).data).toEqual([])
    }),
  )

  it.effect("tools treat another project's automation as missing even while its location has automations off", () =>
    Effect.gen(function* () {
      const automations = yield* setup(toggleDirectory)
      toggle.on = true
      const { id } = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 hour"),
        action: prompt("x"),
      })
      toggle.on = false

      // The caller lives in another project whose location has automations on.
      yield* insertSession(otherID, enabledDirectory)
      const { db } = yield* Database.Service
      yield* db
        .insert(ProjectTable)
        .values({ id: Project.ID.make("prj_elsewhere"), worktree: AbsolutePath.make("/elsewhere"), sandboxes: [] })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .update(SessionTable)
        .set({ project_id: Project.ID.make("prj_elsewhere") })
        .where(eq(SessionTable.id, otherID))
        .run()
        .pipe(Effect.orDie)

      const map = yield* LocationServiceMap.Service
      const errors = yield* Effect.gen(function* () {
        yield* registerToolPlugin(AutomationTools.Plugin, {
          event: { subscribe: () => Stream.never },
          command: {
            list: () => Effect.die("unused command.list"),
            reload: () => Effect.void,
            transform: () => Effect.succeed({ dispose: Effect.void }),
          },
        })
        const registry = yield* Tool.Service
        const tools = yield* registry.snapshot(
          PermissionPolicy.fromRules([{ action: "execute", resource: "*", effect: "deny" }]),
        )
        return yield* Effect.forEach(["automation_pause", "automation_resume", "automation_delete"], (name) =>
          tools
            .execute({
              sessionID: otherID,
              agent: Agent.defaultID,
              messageID: SessionMessage.ID.make("msg_other"),
              call: { type: "tool-call", id: `call-${name}`, name, input: { id } },
            })
            .pipe(
              Effect.flip,
              Effect.map((error) => error.message),
            ),
        )
      }).pipe(
        Effect.provide(map.get(Location.Ref.make({ directory: AbsolutePath.make(enabledDirectory) }))),
        Effect.provide(localEnvironment),
      )

      expect(errors).toEqual([0, 1, 2].map(() => `Automation not found: ${id}`))
    }),
  )

  it.effect("rechecks hourly while automations are disabled in its location, then catches up when enabled", () =>
    Effect.gen(function* () {
      const automations = yield* setup(toggleDirectory)
      toggle.on = true
      const { id } = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      toggle.on = false
      const before = toggle.reads
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      // Callers can't read an automation while its location has automations off, so read the row.
      const { db } = yield* Database.Service
      expect(
        yield* db.select().from(AutomationTable).where(eq(AutomationTable.id, id)).get().pipe(Effect.orDie),
      ).toMatchObject({ status: "active", run_count: 0, last_outcome: "disabled" })
      expect(yield* Effect.flip(automations.get(id))).toMatchObject({ _tag: "Automation.DisabledError" })
      expect((yield* automations.list()).data).toEqual([])
      expect(yield* pendingIDs).toEqual([])

      // A process with automations off leaves the lease free for one that has them on.
      const runner = yield* Effect.forkChild(automations.run)
      yield* Effect.repeat(Effect.yieldNow, { times: 5 })
      expect(
        yield* db.select().from(KVTable).where(eq(KVTable.key, "automation:leader")).get().pipe(Effect.orDie),
      ).toBeUndefined()
      yield* Fiber.interrupt(runner)

      const reads = toggle.reads
      expect(reads).toBeGreaterThan(before)

      // Within the hour the location is not booted to read config again.
      yield* TestClock.adjust("59 minutes")
      yield* automations.tick
      expect(toggle.reads).toBe(reads)

      // Once automations are enabled and the hour has passed, the missed slot runs once, late, and keeps the phase.
      toggle.on = true
      yield* TestClock.adjust("2 minutes")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([SessionMessage.ID.make(`msg_${id}_1`)])
      expect(yield* automations.get(id)).toMatchObject({
        schedule: { state: { type: "active", nextDue: DateTime.makeUnsafe(63 * 60_000) } },
        runCount: 1,
        last: { type: "late" },
      })
    }),
  )

  it.effect("keeps the run count when paused or updated while a prompt is being admitted", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      yield* TestClock.adjust("1 minute")
      duringWake = automations.pause(automation.id).pipe(Effect.orDie, Effect.asVoid)
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        runCount: 1,
      })
      yield* deliver

      yield* automations.resume(automation.id)
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* pendingIDs).toEqual([messageID(automation, 2)])
      yield* deliver

      // The run in progress finishes as it was; the next one follows the new trigger and prompt.
      yield* TestClock.adjust("1 minute")
      duringWake = automations
        .update(automation.id, { trigger: every("1 hour"), action: prompt("poll hourly") })
        .pipe(Effect.orDie, Effect.asVoid)
      yield* automations.tick
      const updated = yield* automations.get(automation.id)
      expect(updated).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 3,
        action: { prompt: "poll hourly" },
      })
      expect(iso(nextDue(updated))).toBe(new Date(3 * 60_000 + 60 * 60_000).toISOString())
      const { db } = yield* Database.Service
      expect(yield* SessionInbox.find(db, messageID(automation, 3))).toMatchObject({ payload: { text: "poll" } })
    }),
  )

  it.effect("does not start queued timers that were paused, deleted or rescheduled", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      // Four earlier actions occupy the workers after the tick has selected every due timer.
      const firstTrigger = yield* atIn("1 second")
      const first = yield* Effect.forEach([1, 2, 3, 4], (n) =>
        automations.create({
          sessionID,
          name: `first ${n}`,
          trigger: firstTrigger,
          action: code("return"),
        }),
      )
      const [paused, deleted, rescheduled] = yield* Effect.forEach(["paused", "deleted", "rescheduled"], (name) =>
        automations.create({
          sessionID,
          name,
          trigger: every("1 minute"),
          action: code(`await tools.slack.post({ text: "${name}" })`),
        }),
      )
      const entered = yield* Latch.make()
      const release = yield* Latch.make()
      activationGate = entered.open.pipe(Effect.andThen(release.await))
      yield* TestClock.adjust("1 minute")
      const ticking = yield* Effect.forkChild(automations.tick, { startImmediately: true })
      yield* entered.await.pipe(Effect.timeout("5 seconds"), TestClock.withLive)
      yield* automations.pause(paused.id)
      yield* automations.remove(deleted.id)
      yield* automations.pause(rescheduled.id)
      yield* automations.resume(rescheduled.id)
      yield* release.open
      yield* Fiber.join(ticking)

      expect(slack.posts).toEqual([])
      expect((yield* automations.get(paused.id)).runCount).toBe(0)
      expect((yield* automations.get(rescheduled.id)).runCount).toBe(0)
      for (const timer of first) expect((yield* automations.get(timer.id)).runCount).toBe(1)
    }),
  )

  it.effect("pauses with a reason when its directory disappears", () =>
    Effect.gen(function* () {
      const automations = yield* setup(missingDirectory)
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      folders.missingNow = true
      const map = yield* LocationServiceMap.Service
      yield* map.invalidate(Location.Ref.make({ directory: AbsolutePath.make(missingDirectory) }))

      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "paused" } },
        last: { type: "failed", output: `Directory no longer exists: ${missingDirectory}` },
      })
      expect(
        yield* Effect.flip(automations.create({ sessionID, name: "x", trigger: every("1 hour"), action: prompt("x") })),
      ).toMatchObject({ reason: `Directory does not exist: ${missingDirectory}` })
    }),
  )

  it.effect("lists and inspects automations for a missing directory without booting its location", () =>
    Effect.gen(function* () {
      const automations = yield* setup(missingDirectory)
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      folders.missingNow = true
      const map = yield* LocationServiceMap.Service
      yield* map.invalidate(Location.Ref.make({ directory: AbsolutePath.make(missingDirectory) }))
      folders.missingLookups = 0

      expect((yield* automations.list()).data.map((item) => item.id)).toEqual([automation.id])
      expect((yield* automations.get(automation.id)).id).toBe(automation.id)
      expect(folders.missingLookups).toBe(0)
    }),
  )

  it.effect("does not boot the missing default location when only a private instance is cached", () =>
    Effect.gen(function* () {
      const automations = yield* setup(missingDirectory)
      const automation = yield* automations.create({
        sessionID,
        name: "poll",
        trigger: every("1 minute"),
        action: prompt("poll"),
      })
      const ref = Location.Ref.make({ directory: AbsolutePath.make(missingDirectory) })
      const map = yield* LocationServiceMap.Service
      folders.missingNow = true
      yield* map.invalidate(ref)
      folders.privateOnlyMissing = true
      folders.missingLookups = 0

      expect(yield* map.has(ref)).toBe(true)
      expect(Option.isNone(yield* Effect.scoped(map.contextEffectOption(ref)))).toBe(true)
      expect((yield* automations.list()).data.map((item) => item.id)).toEqual([automation.id])
      expect((yield* automations.get(automation.id)).id).toBe(automation.id)
      expect(folders.missingLookups).toBe(0)
    }),
  )

  it.effect("does not skip visibility lookup for a remote workspace session whose path is absent on the host", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const sessions = yield* Session.Service
      folders.missingNow = true
      const remote = yield* sessions.create({
        location: {
          directory: AbsolutePath.make(missingDirectory),
          workspaceID: remoteDisabledWorkspace,
        },
      })
      expect(yield* Effect.flip(automations.list({ sessionID: remote.id }))).toMatchObject({
        _tag: "Automation.DisabledError",
      })
      expect(folders.remoteLookups).toBeGreaterThan(0)
      expect(folders.missingLookups).toBe(0)
    }),
  )

  it.effect("run sleeps until the next automation is due", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const fiber = yield* Effect.forkChild(automations.run)
      const automation = yield* automations.create({
        sessionID,
        name: "soon",
        trigger: yield* atIn("10 seconds"),
        action: prompt("soon"),
      })
      yield* TestClock.adjust("9 seconds")
      expect(yield* pendingIDs).toEqual([])
      yield* TestClock.adjust("1 second")
      yield* Effect.yieldNow
      expect(yield* pendingIDs).toEqual([messageID(automation, 1)])
      yield* Fiber.interrupt(fiber)
    }),
  )

  it.effect("wakes a Session on start when its automation prompt was never claimed", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      yield* automations.create({
        sessionID,
        name: "once",
        trigger: yield* atIn("1 minute"),
        action: prompt("once"),
      })
      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      // The process died before the Session claimed the prompt, so that wake was lost.
      wakes.length = 0
      const fiber = yield* Effect.forkChild(automations.run)
      yield* Effect.yieldNow
      expect(wakes).toEqual([sessionID])
      yield* Fiber.interrupt(fiber)
    }),
  )

  it.effect("backs off for five minutes when a prompt fails, then runs once", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const automation = yield* automations.create({
        sessionID,
        name: "flaky",
        trigger: yield* atIn("1 minute"),
        action: prompt("flaky"),
      })
      yield* TestClock.adjust("1 minute")
      duringWake = Effect.die("wake failed")
      yield* automations.tick
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 0,
        last: { type: "failed" },
      })

      // Not retried on every tick.
      wakes.length = 0
      yield* TestClock.adjust("4 minutes")
      yield* automations.tick
      expect(wakes).toEqual([])

      yield* TestClock.adjust("1 minute")
      yield* automations.tick
      expect(wakes).toEqual([sessionID])
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 1,
        last: { type: "late" },
      })

      // A run that never ends holds only its own automation: the loop keeps leading and running the others.
      const stuck = yield* automations.create({
        sessionID,
        name: "stuck",
        trigger: yield* atIn("1 minute"),
        action: code("return"),
      })
      const other = yield* automations.create({
        sessionID,
        name: "other",
        trigger: yield* atIn("2 minutes"),
        action: prompt("other"),
      })
      const entered = yield* Latch.make()
      activationGate = entered.open.pipe(Effect.andThen(Effect.never))
      const runner = yield* Effect.forkChild(automations.run)
      yield* TestClock.adjust("1 minute")
      yield* entered.await.pipe(Effect.timeout("5 seconds"), TestClock.withLive)
      // Startup re-wakes the earlier run's pending prompt.
      wakes.length = 0
      activationGate = Effect.void
      expect(yield* Effect.flip(automations.runNow(stuck.id))).toMatchObject({
        _tag: "Automation.ConflictError",
        reason: "The automation is already running",
      })

      yield* TestClock.adjust("2 minutes")
      yield* automations
        .get(other.id)
        .pipe(
          Effect.repeat({ until: (row) => row.schedule.state.type === "done", schedule: Schedule.spaced("10 millis") }),
          Effect.timeout("5 seconds"),
          TestClock.withLive,
        )
      expect(wakes).toEqual([sessionID])
      expect(yield* automations.get(stuck.id)).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 0,
        running: true,
      })
      const { db } = yield* Database.Service
      const lease = yield* db
        .select()
        .from(KVTable)
        .where(eq(KVTable.key, "automation:leader"))
        .get()
        .pipe(Effect.orDie)
      expect((lease?.value as { until: number } | undefined)?.until).toBeGreaterThan(yield* Clock.currentTimeMillis)

      // Deleting the stuck automation stops its run, so nothing is left running here.
      yield* automations.remove(stuck.id)
      expect((yield* automations.list()).data).toSatisfy((rows) => rows.every((row) => row.running === false))
      yield* Fiber.interrupt(runner)
    }),
  )

  // On 2026-11-01 New York falls back at 06:00Z, so 1:00-1:59 runs twice: 05:00Z EDT, then 06:00Z EST.
  const cron = (automations: Automation.Interface, expression: string) =>
    automations.create({
      sessionID,
      name: expression,
      trigger: { type: "cron", cron: expression, tz: "America/New_York" },
      action: prompt(expression),
    })

  it.effect("keeps cron at the same wall-clock time across DST changes", () =>
    Effect.gen(function* () {
      yield* setTime("2026-11-01T05:50:00Z")
      const automations = yield* setup()
      // 1:50 EDT ran the last 1:xx slot; the next is 2:00 EST, an hour and ten minutes later.
      expect(iso(nextDue(yield* cron(automations, "*/10 * * * *")))).toBe("2026-11-01T07:00:00.000Z")
      yield* setTime("2026-11-01T05:00:00Z")
      const fixed = yield* cron(automations, "30 1 * * *")
      yield* setTime("2026-11-01T05:30:00Z")
      yield* automations.tick
      const sessions = yield* Session.Service
      expect(yield* sessions.inbox(sessionID)).toMatchObject([
        {
          id: messageID(fixed, 1),
          type: "synthetic",
          delivery: "steer",
          payload: {
            text: "30 1 * * *",
            description: 'Automation "30 1 * * *"',
            metadata: { automation: { trigger: "schedule" } },
          },
        },
      ])
      expect(wakes).toEqual([sessionID])
      expect(iso(nextDue(yield* automations.get(fixed.id)))).toBe("2026-11-02T06:30:00.000Z")
      expect(yield* Effect.flip(cron(automations, "0 0 31 2 *"))).toMatchObject({ _tag: "Automation.InvalidError" })
    }),
  )

  it.effect("does not call a tool while another server holds the lease, then takes over when it expires", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const { db } = yield* Database.Service
      const now = yield* Clock.currentTimeMillis
      yield* db
        .insert(KVTable)
        .values({ key: "automation:leader", value: { owner: "other-server", until: now + 60_000 } })
        .run()
      yield* automations.create({
        sessionID,
        name: "one post",
        trigger: yield* atIn("30 seconds"),
        action: code('await tools.slack.post({ text: "ready" })'),
      })

      yield* TestClock.adjust("30 seconds")
      yield* automations.tick
      expect(slack.posts).toEqual([])
      yield* TestClock.adjust("30 seconds")
      yield* automations.tick
      expect(slack.posts).toEqual(["ready"])
    }),
  )

  it.effect("picks up an automation created by another process sharing the DB while idle", () =>
    Effect.gen(function* () {
      const primary = yield* setup()
      const { db } = yield* Database.Service
      const runner = yield* Effect.forkChild(primary.run)
      yield* Effect.repeat(Effect.yieldNow, { times: 5 })

      // Insert directly into SQLite, so primary's in-memory doorbell is never opened.
      const now = yield* Clock.currentTimeMillis
      const externalID = Automation.ID.create()
      yield* db
        .insert(AutomationTable)
        .values({
          id: externalID,
          project_id: (yield* creator).projectID,
          session_id: sessionID,
          directory: enabledDirectory,
          name: "external",
          action: { type: "prompt", prompt: "Cross-process wake.", to: { session: sessionID } },
          trigger: { type: "at", at: new Date(now + 10_000).toISOString() },
          tz: "UTC",
          next_due_at: now + 10_000,
          time_created: now,
          time_updated: now,
        })
        .run()
        .pipe(Effect.orDie)

      // Bounded MAX_SLEEP (30s) wakes the idle loop, claims leadership, and runs the row.
      yield* TestClock.adjust("30 seconds")
      yield* Effect.repeat(Effect.yieldNow, { times: 5 })
      yield* Fiber.interrupt(runner)
      expect(yield* primary.get(externalID)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 1,
        last: { type: "fired" },
      })
    }),
  )

  it.effect("keeps scheduling after a storage failure in the loop's own queries", () =>
    Effect.gen(function* () {
      const automations = yield* setup()
      const { db } = yield* Database.Service
      // Fail the lease claim, as a full disk or a lock held past busy_timeout would.
      yield* db
        .run(
          "CREATE TRIGGER fail_lease BEFORE INSERT ON kv WHEN NEW.key = 'automation:leader' BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END",
        )
        .pipe(Effect.orDie)
      const automation = yield* automations.create({
        sessionID,
        name: "after the failure",
        trigger: yield* atIn("10 seconds"),
        action: prompt("still scheduled"),
      })
      const runner = yield* Effect.forkChild(automations.run)
      yield* Effect.repeat(Effect.yieldNow, { times: 5 })
      expect(runner.pollUnsafe()).toBeUndefined()

      // The database recovers, but the loop waits out its MAX_SLEEP backoff instead of retrying at once.
      yield* db.run("DROP TRIGGER fail_lease").pipe(Effect.orDie)
      yield* TestClock.adjust("10 seconds")
      yield* Effect.repeat(Effect.yieldNow, { times: 5 })
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "active" } },
        runCount: 0,
      })

      yield* TestClock.adjust("20 seconds")
      yield* Effect.repeat(Effect.yieldNow, { times: 5 })
      yield* Fiber.interrupt(runner)
      expect(yield* automations.get(automation.id)).toMatchObject({
        schedule: { state: { type: "done" } },
        runCount: 1,
      })
    }),
  )

  describe("code actions", () => {
    /** Approves every permission ask "once", as a person at the creating Session would, and records them. */
    const answerAsks = Effect.gen(function* () {
      const bus = yield* Bus.Service
      const instances = yield* Instance.Service
      const session = yield* Session.Service.use((sessions) => sessions.get(sessionID))
      const asks = yield* Queue.unbounded<Permission.Request>()
      const unsubscribe = yield* bus.listen((event) =>
        event.type === Permission.Event.Asked.type
          ? Queue.offer(asks, event.data as Permission.Request).pipe(Effect.asVoid)
          : Effect.void,
      )
      yield* Effect.addFinalizer(() => unsubscribe)
      const asked: Permission.Request[] = []
      const answerLoop = yield* Queue.take(asks).pipe(
        Effect.tap((request) => Effect.sync(() => asked.push(request))),
        Effect.flatMap((request) =>
          Permission.Service.use((permission) => permission.reply({ requestID: request.id, reply: "once" })).pipe(
            instances.provide(session),
          ),
        ),
        Effect.forever,
        Effect.forkChild,
      )
      return { asked, answerLoop }
    })
    const watchThread = `
      const thread = await tools.slack.read_thread({})
      console.log("replies: " + thread.replies)
      if (state !== null && thread.replies > state.replies) await tools.slack.post({ text: args.channel + ": " + thread.replies })
      if (thread.replies >= 10) return { done: true }
      return { state: { replies: thread.replies, runs } }
    `

    it.effect("keeps state across runs, stays quiet without a return, stops when done, and restarts on update", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        slack.replies = 3
        const automation = yield* automations.create({
          sessionID,
          name: "thread",
          trigger: every("1 minute"),
          action: { ...code(watchThread, { channel: "#ops" }), state: { replies: 2 } },
        })
        // Nothing runs at creation.
        expect(slack.reads).toBe(0)

        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 1,
          last: { type: "fired", output: "replies: 3" },
          action: { state: { replies: 3, runs: 0 } },
        })
        expect(slack.posts).toEqual(["#ops: 3"])

        slack.replies = 4
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(slack.posts).toEqual(["#ops: 3", "#ops: 4"])
        expect(yield* automations.get(automation.id)).toMatchObject({
          runCount: 2,
          action: { state: { replies: 4, runs: 1 } },
        })
        // No send was returned.
        expect(yield* pendingIDs).toEqual([])

        slack.replies = 10
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        // `done` without `state` keeps the previous state.
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "done" } },
          runCount: 3,
          action: { state: { replies: 4, runs: 1 } },
        })

        // A new trigger restarts a finished automation, keeping its id and run count, with the state it is given.
        const updated = yield* automations.update(automation.id, {
          trigger: every("2 minutes"),
          action: { type: "code", state: { replies: 9 }, timeout: 60_000 },
        })
        expect(updated).toMatchObject({
          id: automation.id,
          name: "thread",
          schedule: { state: { type: "active" } },
          runCount: 3,
          action: { args: { channel: "#ops" }, state: { replies: 9 }, timeout: 60_000 },
        })
        expect(iso(nextDue(updated))).toBe(new Date(5 * 60_000).toISOString())
        yield* TestClock.adjust("2 minutes")
        yield* automations.tick
        expect(slack.posts).toEqual(["#ops: 3", "#ops: 4", "#ops: 10", "#ops: 10"])
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "done" } },
          runCount: 4,
        })
        // Switching action.type is rejected; clearing timeout uses null.
        expect(yield* Effect.flip(automations.update(automation.id, { action: prompt("check") }))).toMatchObject({
          _tag: "Automation.ConflictError",
          reason: "Cannot change automation action from code to prompt; remove and recreate it instead",
        })
        const cleared = yield* automations.update(automation.id, { action: { type: "code", timeout: null } })
        expect(cleared).toMatchObject({ action: { type: "code" }, runCount: 4 })
        expect(cleared.action.type === "code" ? cleared.action.timeout : undefined).toBeUndefined()
      }),
    )

    // Tools rely on this to know no model is waiting, e.g. the shell tool stops a timed-out command instead of
    // moving it to the background.
    it.effect("names the automation on each of its program's tool calls", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "probe",
          trigger: every("1 minute"),
          action: code(`return { state: await tools.probe.automation({}) }`),
        })
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(yield* automations.get(automation.id)).toMatchObject({
          last: { type: "fired" },
          action: { state: automation.id },
        })
      }),
    )

    it.effect("a program that returns nothing leaves state unchanged", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "quiet",
          trigger: every("1 minute"),
          action: code(`if (state === null) return { state: { seen: input.runs } }`),
        })
        for (const _ of [1, 2, 3]) {
          yield* TestClock.adjust("1 minute")
          yield* automations.tick
        }
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 3,
          action: { state: { seen: 0 } },
          last: { output: undefined },
        })
      }),
    )

    // Creation and every run see the same program, so a block body is never approved or run as code.
    it.effect("reads input blocks, and rejects broken ones at creation", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const bad = (text: string) =>
          Effect.flip(automations.create({ sessionID, name: "bad", trigger: every("1 minute"), action: code(text) }))
        expect(yield* bad("// @input: x <<'EOF'\nunterminated")).toMatchObject({
          reason: 'SyntaxError: input block "x" has no closing EOF line\n    at <program>:1:1',
        })
        expect(yield* bad("// @input: x <<'EOF'\ncat <<EOF\nEOF\necho done\nEOF\nreturn")).toMatchObject({
          reason:
            "SyntaxError: Unexpected identifier 'done'. Code must be plain JavaScript written as a program body. Line 5 equals the tag of the input block opened at line 1; if the block ended early before line 5, pick a tag the text doesn't contain.\n    at <program>:4:6\n\n  3 | \n> 4 | echo done\n    |      ^",
        })
        // A tool call that would need approval, as text in a block: only running the program is asked for, once, and
        // the body never runs.
        agentRules = [{ action: "*", resource: "*", effect: "ask" }]
        const { asked, answerLoop } = yield* answerAsks
        const body = "await tools.slack.post({ text: `${state}` })"
        const automation = yield* automations.create(
          {
            sessionID,
            name: "note",
            trigger: every("1 minute"),
            action: code(
              ["// @input: note <<'EOF'", body, "EOF", "return { state: { sessionID, note: inputs.note } }"].join("\n"),
            ),
          },
          invocation,
        )
        yield* Fiber.interrupt(answerLoop)
        expect(asked.map((request) => request.action)).toEqual(["execute"])
        expect(asked[0]).toMatchObject({ metadata: { tools: [] } })
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(asked).toHaveLength(1)
        expect(yield* automations.get(automation.id)).toMatchObject({
          last: { type: "fired" },
          action: { state: { sessionID, note: body } },
        })
        expect(slack.posts).toEqual([])
      }),
    )

    it.effect("keeps state and its schedule on failed runs, never pauses, and runs again once it works", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "thread",
          trigger: every("1 minute"),
          action: code(`const t = await tools.slack.read_thread({}); return { state: { replies: t.replies } }`),
        })
        slack.replies = 2
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(yield* automations.get(automation.id)).toMatchObject({ action: { state: { replies: 2 } } })

        slack.failing = true
        slack.replies = 5
        for (const minute of [3, 4, 5, 6]) {
          yield* TestClock.adjust("1 minute")
          yield* automations.tick
          const failed = yield* automations.get(automation.id)
          expect(failed).toMatchObject({
            schedule: { state: { type: "active" } },
            runCount: 1,
            last: { type: "failed", output: "Error: Slack is down\n    at <program>:1:17" },
            action: { state: { replies: 2 } },
          })
          expect(iso(nextDue(failed))).toBe(new Date(minute * 60_000).toISOString())
          expect(yield* failures(automation.id)).toBe(minute - 2)
        }

        slack.failing = false
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 2,
          last: { type: "fired" },
          action: { state: { replies: 5 } },
        })
        expect(yield* failures(automation.id)).toBe(0)
      }),
    )

    it.effect("records an invalid result as a failed run and keeps its schedule", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "bad",
          trigger: every("1 minute"),
          action: code(
            `const t = await tools.slack.read_thread({}); return t.replies > 0 ? { state: t.replies } : "not-a-result"`,
          ),
        })
        const oversized = yield* automations.create({
          sessionID,
          name: "oversized",
          trigger: every("1 minute"),
          action: code(`return { state: "x".repeat(40_000) }`),
        })
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        const failed = yield* automations.get(automation.id)
        expect(failed).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 0,
          last: { type: "failed", output: expect.stringContaining("must return nothing or { state?, done?, send? }") },
        })
        expect(yield* automations.get(oversized.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 0,
          last: {
            type: "failed",
            output: expect.stringContaining("return value exceeded the 32768-byte output limit"),
          },
        })
        expect(iso(nextDue(failed))).toBe(new Date(2 * 60_000).toISOString())

        slack.replies = 1
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 1,
          last: { type: "fired" },
          action: { state: 1 },
        })
      }),
    )

    it.effect("skips runs while a tool its program names is unavailable, then runs once it is back", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "thread",
          trigger: every("1 minute"),
          action: code(`const t = await tools.slack.read_thread({}); return { state: { replies: t.replies } }`),
        })
        const map = yield* LocationServiceMap.Service
        const ref = Location.Ref.make({ directory: AbsolutePath.make(enabledDirectory) })
        threadGone = true
        yield* map.invalidate(ref)
        // More skips than the failures that would pause it.
        for (const minute of [2, 3, 4]) {
          yield* TestClock.adjust("1 minute")
          yield* automations.tick
          const skipped = yield* automations.get(automation.id)
          expect(skipped).toMatchObject({
            schedule: { state: { type: "active" } },
            runCount: 0,
            last: { type: "skipped", output: "skipped: slack.read_thread unavailable" },
          })
          expect(iso(nextDue(skipped))).toBe(new Date(minute * 60_000).toISOString())
          expect(yield* failures(automation.id)).toBe(0)
        }
        expect(slack.reads).toBe(0)

        threadGone = false
        yield* map.invalidate(ref)
        slack.replies = 2
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 1,
          last: { type: "fired" },
          action: { state: { replies: 2 } },
        })
        expect(slack.reads).toBe(1)
      }),
    )

    const tick = (automations: Automation.Interface) =>
      TestClock.adjust("1 minute").pipe(Effect.andThen(automations.tick))

    it.effect("stays quiet while pending, then admits both a progress and a terminal send to the creator", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "checks",
          trigger: every("1 minute"),
          action: code(`
          const t = await tools.slack.read_thread({})
          if (!t.replies) return
          if (t.replies === 1) return { state: "in progress", send: { prompt: "First reply" } }
          console.log("checks complete")
          return { done: true, send: { prompt: "All checks passed" } }
        `),
        })
        yield* tick(automations)
        expect(wakes).toEqual([])
        expect(yield* pending).toEqual([])
        expect(lastOutput(yield* automations.get(automation.id))).toBeUndefined()
        slack.replies = 1
        yield* tick(automations)
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 2,
          action: { state: "in progress" },
          last: { output: `Prompted ${sessionID}` },
        })
        slack.replies = 2
        yield* tick(automations)
        expect(yield* pending).toEqual([2, 3].map((run) => ({ id: messageID(automation, run), sessionID })))
        expect(wakes).toEqual([sessionID, sessionID])
        const { db } = yield* Database.Service
        expect(yield* SessionInbox.find(db, messageID(automation, 3))).toMatchObject({
          type: "synthetic",
          delivery: "steer",
          payload: {
            text: "All checks passed",
            description: 'Automation "checks"',
            metadata: { source: "automation", automation: { trigger: "schedule", id: automation.id, run: 3 } },
          },
        })
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "done" } },
          runCount: 3,
          action: { state: "in progress" },
          last: { output: `Prompted ${sessionID}\nchecks complete` },
        })
      }),
    )

    it.effect("hands a failed check to one quiet child with the creator's permissions", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const sessions = yield* Session.Service
        const permissions: Permission.Ruleset = [{ action: "edit", resource: "*", effect: "deny" }]
        yield* sessions.setPermissions({ sessionID, permissions })
        const automation = yield* automations.create({
          sessionID,
          name: "triage",
          trigger: every("1 minute"),
          action: code(`
          const t = await tools.slack.read_thread({})
          if (t.replies < 0) return { send: { to: { subagent: "helper" }, prompt: "Investigate the failed check" } }
        `),
        })
        slack.replies = -1
        yield* tick(automations)
        const child = Session.ID.make(`ses_${automation.id}_1`)
        expect(wakes).toEqual([child])
        expect(yield* pending).toEqual([{ id: messageID(automation, 1), sessionID: child }])
        expect(slack.messageIDs).toEqual([SessionMessage.ID.make(`msg_${automation.id}_1`)])
        expect(slack.messageIDs).not.toContain(messageID(automation, 1))
        expect(yield* sessions.get(child)).toMatchObject({ agent: "helper", parentID: sessionID, permissions })
        expect((yield* automations.list({ sessionID })).data).toMatchObject([
          {
            id: automation.id,
            schedule: { state: { type: "active" } },
            runCount: 1,
            last: { output: `Started subagent ${child}` },
          },
        ])
      }),
    )

    it.effect("keeps the handoff visible and logs within the UTF-8 output budget", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const owner = yield* insertSession(Session.ID.make(`ses_${"x".repeat(128)}`), enabledDirectory)
        const automation = yield* automations.create({
          sessionID: owner.id,
          name: "verbose",
          trigger: every("1 minute"),
          action: code(`console.log("界".repeat(10900)); return { send: { prompt: "ready" } }`),
        })
        yield* tick(automations)
        const output = lastOutput(yield* automations.get(automation.id)) ?? ""
        expect(output.startsWith(`Prompted ${owner.id}\n界`)).toBe(true)
        expect(output.endsWith("界…")).toBe(true)
        expect(Buffer.byteLength(output)).toBeLessThanOrEqual(32 * 1024)
      }),
    )

    it.effect("bounds failed code output in UTF-8 bytes", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "verbose failure",
          trigger: every("1 minute"),
          action: code(`console.log("starting check"); throw new Error("check failed: " + "🧪".repeat(20000))`),
        })
        yield* tick(automations)
        const row = yield* automations.get(automation.id)
        const output = lastOutput(row) ?? ""
        expect(Buffer.byteLength(output)).toBeLessThanOrEqual(32 * 1024)
        expect(row.schedule.state.type).toBe("active")
        expect(output).toContain("check failed: ")
        expect(output.endsWith("🧪…")).toBe(true)
      }),
    )

    it.effect("bad targets and session or agent policy never deliver or commit the rest of the result", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const sessions = yield* Session.Service
        agentRules = [...agentRules, { action: "subagent", resource: "helper", effect: "ask" }]
        const middle = yield* sessions.create({ parentID: sessionID })
        const nested = yield* sessions.create({ parentID: middle.id })
        const targets: Schema.Json[] = [
          { session: otherID },
          { subagent: "internal" },
          { subagent: Agent.defaultID },
          { subagent: "missing" },
          { subagent: "helper" },
          { subagent: "helper", model: "not-a-ref" },
          { subagent: "helper", model: "missing/model" },
        ]
        const create = (id: Session.ID, to: Schema.Json) =>
          automations.create({
            sessionID: id,
            name: "invalid",
            trigger: every("1 minute"),
            action: code(
              `if (runs === 0) return { state: "before" }; return { state: "after", done: true, send: { prompt: "act", to: args } }`,
              to,
            ),
          })
        const rows = yield* Effect.forEach(targets, (to) => create(sessionID, to))
        // Explicitly allow this child on the nested session: depth alone must still block it.
        yield* sessions.setPermissions({
          sessionID: nested.id,
          permissions: [{ action: "subagent", resource: "helper", effect: "allow" }],
        })
        const deep = yield* create(nested.id, { subagent: "helper" })
        const denied = yield* sessions.create({
          location: { directory: AbsolutePath.make(enabledDirectory) },
          permissions: [{ action: "subagent", resource: "helper", effect: "deny" }],
        })
        const blocked = yield* create(denied.id, { subagent: "helper" })
        yield* tick(automations)
        yield* tick(automations)
        // A result that doesn't decode is a failed run; a target that can't be reached is a setup problem.
        expect(yield* automations.get(rows[0]!.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          last: { type: "failed", output: expect.stringContaining("must return nothing or") },
          runCount: 1,
          action: { state: "before" },
        })
        // A malformed send model fails to decode, which is a failed run, not a bad target.
        expect(yield* automations.get(rows[5]!.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          last: { type: "failed", output: expect.stringContaining("must return nothing or") },
          runCount: 1,
          action: { state: "before" },
        })
        for (const row of [...rows.slice(1, 5), rows[6]!, deep, blocked])
          expect(yield* automations.get(row.id)).toMatchObject({
            schedule: { state: { type: "paused" } },
            last: { type: "failed" },
            runCount: 1,
            action: { state: "before" },
          })
        expect(lastOutput(yield* automations.get(deep.id))).toBe("Subagent depth limit reached (2)")
        expect(lastOutput(yield* automations.get(blocked.id))).toBe(
          "Cannot start subagent helper: Permission denied: subagent",
        )
        expect(
          (yield* Effect.forEach(rows.slice(1, 5), (row) => automations.get(row.id))).map((row) => lastOutput(row)),
        ).toEqual([
          "Subagent internal is hidden",
          `Agent ${Agent.defaultID} is primary-only`,
          "Unknown subagent: missing",
          expect.stringContaining("subagent helper: Permission subagent needs approval"),
        ])
        expect(lastOutput(yield* automations.get(rows[6]!.id))).toContain('Model "missing/model" is not available')
        expect(yield* pending).toEqual([])
        expect(wakes.toSorted()).toEqual(
          [sessionID, sessionID, sessionID, sessionID, sessionID, nested.id, denied.id].toSorted(),
        )
        expect((yield* sessions.list({ parentID: sessionID })).data.map((session) => session.id)).toEqual([middle.id])
        expect((yield* sessions.list({ parentID: nested.id })).data).toEqual([])
        expect((yield* sessions.list({ parentID: denied.id })).data).toEqual([])
      }),
    )

    it.effect("retries failed admission without committing state or done, then settles the handoff once", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const sessions = yield* Session.Service
        yield* insertSession(otherID, enabledDirectory)
        const automation = yield* automations.create({
          sessionID,
          name: "retry",
          trigger: every("1 minute"),
          action: code(`return { state: 42, done: true, send: { prompt: "ready" } }`),
        })
        const id = messageID(automation, 1)
        // A cross-session conflict rejects the admission, before any wake. Remove the conflicting item to retry.
        yield* sessions.prompt({ sessionID: otherID, id, text: "other", resume: false })
        yield* tick(automations)
        expect(yield* pending).toEqual([{ id, sessionID: otherID }])
        expect(wakes).toEqual([])
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 0,
          action: { state: null },
          last: { type: "failed" },
        })
        yield* sessions.cancelInbox({ sessionID: otherID, inboxID: id })
        yield* TestClock.adjust("59 seconds")
        yield* automations.tick
        expect(yield* pending).toEqual([])
        yield* TestClock.adjust("1 second")
        yield* automations.tick
        expect(yield* pending).toEqual([{ id, sessionID }])
        expect(wakes).toEqual([sessionID])
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "done" } },
          runCount: 1,
          action: { state: 42 },
        })
      }),
    )

    it.effect("pauses on a missing handoff directory without rerunning the check", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const { db } = yield* Database.Service
        const automation = yield* automations.create({
          sessionID,
          name: "gone",
          trigger: every("1 minute"),
          action: code(
            `await tools.slack.post({ text: "checked" }); return { state: 1, done: true, send: { prompt: "ready" } }`,
          ),
        })
        // The code's authorized location remains, but its creating session now points at a missing worktree.
        yield* db
          .update(SessionTable)
          .set({ directory: missingDirectory })
          .where(eq(SessionTable.id, sessionID))
          .run()
          .pipe(Effect.orDie)
        folders.missingNow = true
        yield* tick(automations)
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "paused" } },
          runCount: 0,
          action: { state: null },
          last: { output: expect.stringContaining(missingDirectory) },
        })
        yield* tick(automations)
        expect(slack.posts).toEqual(["checked"])
        expect(yield* pending).toEqual([])
        expect(wakes).toEqual([sessionID])
      }),
    )

    it.effect("keeps distinct child handoffs pending and rewakes the recorded child on restart", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "checks",
          trigger: every("1 minute"),
          action: code(`return { done: runs === 1, send: { prompt: "Check " + runs, to: { subagent: "helper" } } }`),
        })
        yield* tick(automations)
        yield* tick(automations)
        const children = [1, 2].map((run) => Session.ID.make(`ses_${automation.id}_${run}`))
        expect(wakes).toEqual(children)
        wakes.length = 0
        const fiber = yield* Effect.forkChild(automations.run)
        yield* Effect.yieldNow
        expect(wakes).toContain(children[1])
        expect(yield* pendingIDs).toEqual([1, 2].map((run) => messageID(automation, run)))
        yield* Fiber.interrupt(fiber)
      }),
    )

    it.effect("rewakes a recorded child on restart without ringing over a user stop", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const automation = yield* automations.create({
          sessionID,
          name: "checks",
          trigger: every("1 minute"),
          action: code(`return { done: true, send: { prompt: "Check", to: { subagent: "helper" } } }`),
        })
        yield* tick(automations)
        const child = Session.ID.make(`ses_${automation.id}_1`)
        expect(wakes).toEqual([child])
        wakes.length = 0
        rings.length = 0
        // Admission already rang the durable doorbell; a user stop since silenced it. The restart only pokes, so
        // the silenced doorbell keeps the child stopped.
        const fiber = yield* Effect.forkChild(automations.run)
        yield* Effect.yieldNow
        expect(wakes).toContain(child)
        expect(rings).toEqual([])
        yield* Fiber.interrupt(fiber)
      }),
    )

    it.effect("does not use an inbox ID to override changed authority when retrying an admitted child prompt", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const sessions = yield* Session.Service
        const automation = yield* automations.create({
          sessionID,
          name: "triage",
          trigger: every("1 minute"),
          action: code(`return { state: 1, done: true, send: { to: { subagent: "helper" }, prompt: "triage" } }`),
        })
        // The real admission succeeded, but the wake failed before the automation could record it.
        duringWake = Effect.die("lost wake")
        yield* tick(automations)
        const child = Session.ID.make(`ses_${automation.id}_1`)
        const item = [{ id: messageID(automation, 1), sessionID: child }]
        expect(yield* pending).toEqual(item)
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 0,
        })
        yield* sessions.setPermissions({ sessionID, permissions: [{ action: "edit", resource: "*", effect: "deny" }] })
        wakes.length = 0
        yield* TestClock.adjust("5 minutes")
        yield* automations.tick
        expect(wakes).toEqual([sessionID])
        expect(yield* pending).toEqual(item)
        expect(yield* automations.get(automation.id)).toMatchObject({
          schedule: { state: { type: "paused" } },
          runCount: 0,
          action: { state: null },
          last: { output: expect.stringContaining("no longer matches the creator's permissions") },
        })
      }),
    )

    it.effect("reconciles a child handoff already delivered before settlement", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const sessions = yield* Session.Service
        const { db } = yield* Database.Service
        const bus = yield* Bus.Service
        const automation = yield* automations.create({
          sessionID,
          name: "triage",
          trigger: every("1 minute"),
          action: code(`return { done: true, send: { to: { subagent: "helper" }, prompt: "Triage the failure" } }`),
        })
        const child = Session.ID.make(`ses_${automation.id}_1`)
        // The first admission was consumed but the scheduler never recorded the run.
        yield* sessions.create({ id: child, parentID: sessionID, agent: Agent.ID.make("helper") })
        yield* sessions.synthetic({
          sessionID: child,
          id: messageID(automation, 1),
          text: "Triage the failure",
          resume: false,
        })
        yield* SessionInbox.promote(db, bus, child, "steer")
        yield* tick(automations)
        expect(yield* pending).toEqual([])
        expect(wakes).toEqual([child])
        expect((yield* sessions.list({ parentID: sessionID })).data.map((item) => item.id)).toEqual([child])
        expect(yield* automations.get(automation.id)).toMatchObject({
          runCount: 1,
          schedule: { state: { type: "done" } },
        })
      }),
    )

    it.effect("authorizes changed actions and triggers, not updates that keep them", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        agentRules = [
          { action: "*", resource: "*", effect: "allow" },
          { action: "read", resource: "*", effect: "ask" },
        ]
        const read = code(`const file = Bun.file("generated.png"); return { state: { size: file.size } }`, {
          kind: "png",
        })
        const { asked, answerLoop } = yield* answerAsks
        const automation = yield* automations.create(
          { sessionID, name: "png", trigger: every("1 minute"), action: { ...read, state: { step: 0 } } },
          invocation,
        )
        expect(asked.map((request) => request.action)).toEqual(["read"])
        expect(asked[0]).toMatchObject({ resources: ["*"] })

        // State, name and limits do not change the approved definition, so nobody is asked again.
        const updated = yield* automations
          .update(automation.id, {
            name: "png renamed",
            expires: yield* inMs("2 days"),
            action: { type: "code", state: { step: 1 }, timeout: 60_000 },
          })
          .pipe(Effect.provideService(Permission.Unattended, []))
        expect(updated).toMatchObject({
          name: "png renamed",
          action: { state: { step: 1 }, timeout: 60_000 },
        })
        expect(updated.time.expires).toBeDefined()
        expect(updated.action).toEqual({ ...read, state: { step: 1 }, timeout: 60_000 })
        expect(updated.schedule.trigger).toStrictEqual(automation.schedule.trigger)

        // Resubmitting the same action and trigger with changed metadata also needs no reapproval.
        const resubmitted = yield* automations.update(
          automation.id,
          {
            name: "png again",
            trigger: every("1 minute"),
            action: { ...read, state: { step: 2 } },
          },
          invocation,
        )
        expect(asked).toHaveLength(1)
        expect(resubmitted.name).toBe("png again")
        expect(resubmitted.action).toMatchObject({ state: { step: 2 } })
        expect(resubmitted.schedule.trigger).toStrictEqual(automation.schedule.trigger)
        expect(iso(nextDue(resubmitted))).toBe(iso(nextDue(automation)))

        // Changing the action still authorizes it, as create did.
        const next = code(`const file = Bun.file("generated.png"); return { state: { size: file.size, step: 3 } }`, {
          kind: "png",
        })
        yield* automations.update(automation.id, { action: next }, invocation)
        expect(asked).toHaveLength(2)
        expect(asked[1]?.action).toBe("read")
        expect(yield* automations.get(automation.id)).toMatchObject({
          name: "png again",
          action: { type: "code", code: next.code, state: { step: 2 } },
        })

        // Changing only the trigger still authorizes the definition again.
        yield* automations.update(automation.id, { trigger: every("2 minutes") }, invocation)
        expect(asked).toHaveLength(3)
        expect(asked[2]?.action).toBe("read")
        yield* Fiber.interrupt(answerLoop)
      }),
    )

    it.effect("skips scoped read asks at creation, keeps `*` verbatim, and denies .env at run time", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const root = path.resolve(enabledDirectory).replaceAll("\\", "/")
        const read = code(`const file = Bun.file("/outside/generated.png"); return { state: { size: file.size } }`, {
          kind: "png",
        })

        // Default `*.env` / `*.env.*` ask rules do not prompt, and a Location-scoped tool.use deny does not match `*`.
        agentRules = [
          { action: "*", resource: "*", effect: "allow" },
          { action: "read", resource: "*.env", effect: "ask" },
          { action: "read", resource: "*.env.*", effect: "ask" },
          { action: "read", resource: "*.env.example", effect: "allow" },
        ]
        extraPolicies = [{ action: "tool.use", resource: `read:${root}/*`, effect: "deny" }]
        const firstLoop = yield* answerAsks
        const created = yield* automations
          .create({ sessionID, name: "read-deny", trigger: every("1 minute"), action: { ...read, state: { step: 0 } } })
          .pipe(Effect.provideService(Permission.Unattended, []))
        yield* automations
          .update(created.id, {
            action: code(`const file = Bun.file("generated.png"); return { state: { size: file.size } }`),
          })
          .pipe(Effect.provideService(Permission.Unattended, []))
        expect(firstLoop.asked).toEqual([])
        yield* automations.pause(created.id)

        // Reading `.env` at run time is still denied unattended without prompting.
        extraPolicies = []
        const envRead = yield* automations
          .create({
            sessionID,
            name: "read-env",
            trigger: every("1 minute"),
            action: code(`await tools.probe.read({ path: ".env" })`),
          })
          .pipe(Effect.provideService(Permission.Unattended, []))
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(firstLoop.asked).toEqual([])
        expect(yield* automations.get(envRead.id)).toMatchObject({
          runCount: 0,
          last: {
            type: "failed",
            output: expect.stringContaining("Permission read needs approval, and nobody is present to give it"),
          },
        })
        yield* Fiber.interrupt(firstLoop.answerLoop)

        // A trailing Location-scoped allow does not suppress the creation-time ask for catch-all `read: *`.
        agentRules = [
          { action: "*", resource: "*", effect: "allow" },
          { action: "read", resource: "*", effect: "ask" },
          { action: "read", resource: `${root}/*`, effect: "allow" },
        ]
        const secondLoop = yield* answerAsks
        yield* automations.create(
          { sessionID, name: "read-allow", trigger: every("1 minute"), action: { ...read, state: { step: 0 } } },
          invocation,
        )
        expect(secondLoop.asked.map((request) => [request.action, request.resources])).toEqual([["read", ["*"]]])
        yield* Fiber.interrupt(secondLoop.answerLoop)
      }),
    )

    it.effect("scans the file() global for read, edit, and external_directory permissions", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        agentRules = [
          { action: "execute", resource: "*", effect: "allow" },
          { action: "webfetch", resource: "*", effect: "allow" },
          { action: "read", resource: "*", effect: "ask" },
          { action: "edit", resource: "*", effect: "ask" },
          { action: "external_directory", resource: "*", effect: "ask" },
        ]
        const cases: ReadonlyArray<readonly [string, string, ReadonlyArray<string>]> = [
          ["read-text", `return { state: await file("a").text() }`, ["read", "external_directory"]],
          [
            "read-slice",
            `return { state: (await file("a").slice(0, 5).bytes()).length }`,
            ["read", "external_directory"],
          ],
          ["write", `await file("a").write("x")`, ["edit", "external_directory"]],
          ["append", `await file("a").append("x")`, ["edit", "external_directory"]],
          ["delete", `const f = file("a"); await f.delete()`, ["edit", "external_directory"]],
          [
            "fetch-body",
            `await fetch("https://example.com", { method: "POST", body: file("a") })`,
            ["read", "external_directory"],
          ],
          ["escaped-ref", `const f = file("a"); return f`, ["read", "external_directory"]],
          ["aliased-fn", `const fn = file; return fn`, ["read", "external_directory"]],
          ["fn-member", `return { state: await file.call(null, "a").text() }`, ["read", "external_directory"]],
          ["shadowed", `const file = { text: () => "hi" }; return { state: file.text() }`, []],
        ]
        for (const [name, source, expected] of cases) {
          const { asked, answerLoop } = yield* answerAsks
          yield* automations.create({ sessionID, name, trigger: every("1 minute"), action: code(source) }, invocation)
          yield* Fiber.interrupt(answerLoop)
          expect(asked.map((request) => request.action)).toEqual([...expected])
        }
      }),
    )

    it.effect("extracts tools at creation, asks once without save, and runs unattended after", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        agentRules = [{ action: "*", resource: "*", effect: "ask" }]
        const { asked, answerLoop } = yield* answerAsks
        const automation = yield* automations.create(
          { sessionID, name: "thread", trigger: every("1 minute"), action: code(watchThread, { channel: "#ops" }) },
          invocation,
        )
        yield* Fiber.interrupt(answerLoop)
        expect(asked.map((request) => request.action)).toEqual(["slack_read_thread", "slack_post"])
        for (const request of asked) expect(request).toMatchObject({ sessionID, source: invocation.source })
        expect(asked[0]).toMatchObject({
          metadata: {
            automation: "thread",
            trigger: { type: "every", every: "1 minute" },
            unattended: true,
            tools: ["slack.read_thread", "slack.post"],
          },
        })
        expect(asked.every((request) => request.save === undefined)).toBe(true)

        // Runs proceed without asking again.
        slack.replies = 1
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        slack.replies = 2
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(asked).toHaveLength(2)
        expect(slack.posts).toEqual(["#ops: 2"])
        expect(yield* automations.get(automation.id)).toMatchObject({ runCount: 2, last: { type: "fired" } })

        // Only the owning session can approve it again.
        const other = { ...invocation, sessionID: otherID }
        expect(yield* Effect.flip(automations.update(automation.id, { name: "renamed" }, other))).toMatchObject({
          _tag: "Automation.InvalidError",
          reason: `Update this automation from its owning session (${sessionID}) to approve the action or trigger`,
        })
        // An update is authorized again, as create was.
        const again = yield* answerAsks
        yield* automations.update(automation.id, { action: code(watchThread, { channel: "#dev" }) }, invocation)
        yield* Fiber.interrupt(again.answerLoop)
        expect(again.asked.map((request) => request.action)).toEqual(["slack_read_thread", "slack_post"])
        expect(yield* automations.get(automation.id)).toMatchObject({
          runCount: 2,
          action: { args: { channel: "#dev" } },
        })
      }),
    )

    it.effect("does not ask for resource-scoped ask rules at creation, and denies them at run time", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        agentRules = [
          { action: "*", resource: "*", effect: "allow" },
          { action: "slack_post", resource: "vault:*", effect: "ask" },
          { action: "slack_post", resource: "vault:public", effect: "allow" },
        ]
        const { asked, answerLoop } = yield* answerAsks
        const automation = yield* automations.create({
          sessionID,
          name: "post",
          trigger: every("1 minute"),
          action: code(`for (const channel of args) await tools.slack.post({ text: "hi", channel })`, [
            "general",
            "vault:public",
          ]),
        })
        expect(asked).toEqual([])

        // The catch-all allow and narrower allows still apply at run time.
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        expect(slack.posts).toEqual(["hi", "hi"])

        // A scoped ask is not settled by the unattended grant, so that call fails and the run is recorded as failed.
        const secret = yield* automations
          .create({
            sessionID,
            name: "secret",
            trigger: every("1 minute"),
            action: code(`await tools.slack.post({ text: "leak", channel: "vault:keys" })`),
          })
          .pipe(Effect.provideService(Permission.Unattended, []))
        yield* TestClock.adjust("1 minute")
        yield* automations.tick
        yield* Fiber.interrupt(answerLoop)
        expect(asked).toEqual([])
        expect(slack.posts).not.toContain("leak")
        expect(yield* automations.get(secret.id)).toMatchObject({
          runCount: 0,
          last: {
            type: "failed",
            output: expect.stringContaining("Permission slack_post needs approval, and nobody is present to give it"),
          },
        })
        expect((yield* automations.get(automation.id)).runCount).toBe(2)
      }),
    )

    it.effect("asks for execute when its tools are already allowed", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        agentRules = [
          { action: "*", resource: "*", effect: "allow" },
          { action: "execute", resource: "*", effect: "ask" },
        ]
        const { asked, answerLoop } = yield* answerAsks
        yield* automations.create(
          { sessionID, name: "read", trigger: every("1 minute"), action: code(`await tools.slack.read_thread({})`) },
          invocation,
        )
        yield* Fiber.interrupt(answerLoop)
        expect(asked).toMatchObject([{ action: "execute", sessionID, source: invocation.source }])

        // Nobody present to approve: refused rather than created.
        expect(
          yield* Effect.flip(
            automations
              .create({
                sessionID,
                name: "read",
                trigger: every("1 minute"),
                action: code(`await tools.slack.read_thread({})`),
              })
              .pipe(Effect.provideService(Permission.Unattended, [])),
          ),
        ).toMatchObject({ _tag: "Permission.BlockedError" })
      }),
    )

    it.effect("rejects dynamic tool access, unknown tools, recursive automation tools and denied permissions", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const bad = (text: string) =>
          Effect.flip(automations.create({ sessionID, name: "bad", trigger: every("1 minute"), action: code(text) }))

        expect(yield* bad("const x = {")).toMatchObject({ _tag: "Automation.InvalidError" })
        expect(yield* bad("return await tools.slack[name]({})")).toMatchObject({ _tag: "Automation.InvalidError" })
        expect(yield* bad("return await tools.slack.missing({})")).toMatchObject({
          reason: "Unknown Code Mode tool: slack.missing",
        })
        expect(yield* bad("return await tools.automation.create({})")).toMatchObject({
          reason: "Tool automation.create cannot be used inside an automation",
        })
        expect(
          yield* Effect.flip(
            automations.create({ sessionID, name: "fast", trigger: every("10 seconds"), action: code("return") }),
          ),
        ).toMatchObject({ reason: "every must be at least 15 seconds" })
        expect(AutomationTime.parseTimeout("soon")).toEqual(
          Result.fail('Invalid timeout: soon. Use a positive duration like "10 minutes", or omit for no limit.'),
        )
        expect(
          yield* Effect.flip(
            automations.create({
              sessionID,
              name: "limit",
              trigger: every("1 minute"),
              action: { ...code("return"), timeout: 0 },
            }),
          ),
        ).toMatchObject({
          _tag: "Automation.InvalidError",
          reason: "Invalid timeout: 0. Use a positive number of milliseconds, or omit for no limit.",
        })
        expect(
          yield* Effect.flip(
            automations.create({
              sessionID,
              name: "limit",
              trigger: every("1 minute"),
              action: { ...code("return"), timeout: false as never },
            }),
          ),
        ).toMatchObject({ _tag: "Automation.InvalidError" })

        agentRules = [{ action: "slack_post", resource: "*", effect: "deny" }]
        const map = yield* LocationServiceMap.Service
        yield* map.invalidate(Location.Ref.make({ directory: AbsolutePath.make(enabledDirectory) }))
        expect(yield* bad("await tools.slack.post({ text: 'x' })")).toMatchObject({ _tag: "Permission.BlockedError" })
        expect((yield* automations.list()).data).toEqual([])
      }),
    )

    it.effect("waits for plugins when authorizing and runs, limiting only the program's own time", () =>
      Effect.gen(function* () {
        const automations = yield* setup()
        const gate = yield* Latch.make()
        activationGate = gate.await
        const creating = yield* Effect.forkChild(
          automations.create({
            sessionID,
            name: "thread",
            trigger: every("1 minute"),
            action: code(`await tools.slack.read_thread({}); return`),
          }),
        )
        yield* Effect.repeat(Effect.yieldNow, { times: 5 })
        expect((yield* automations.list()).data).toEqual([])
        yield* gate.open
        const automation = yield* Fiber.join(creating)
        expect(automation.schedule.state.type).toBe("active")

        const limited = yield* automations.create({
          sessionID,
          name: "limited",
          trigger: every("1 minute"),
          action: { ...code(`await tools.slack.read_thread({}); return`), timeout: 3_000 },
        })
        expect(limited.action.type === "code" ? limited.action.timeout : undefined).toBe(3_000)

        // Plugin activation doesn't count toward the limit, however long it takes.
        yield* gate.close
        const reading = yield* Latch.make()
        readGate = reading.await
        yield* TestClock.adjust("1 minute")
        const running = yield* Effect.forkChild(automations.tick, { startImmediately: true })
        yield* TestClock.adjust("1 hour")
        for (const id of [automation.id, limited.id])
          expect(yield* automations.get(id)).toMatchObject({ runCount: 0, running: true })
        yield* gate.open

        // The program itself stops at its timeout; without one it runs as long as it takes.
        yield* Effect.repeat(Effect.yieldNow, { times: 20 })
        yield* TestClock.adjust("3 seconds")
        expect(yield* automations.get(limited.id)).toMatchObject({
          schedule: { state: { type: "active" } },
          runCount: 0,
          last: { type: "failed", output: "Timed out after 3 seconds" },
        })
        expect((yield* automations.get(limited.id)).running).toBe(false)
        yield* TestClock.adjust("1 hour")
        expect(yield* automations.get(automation.id)).toMatchObject({ runCount: 0, running: true })
        yield* reading.open
        yield* Fiber.join(running)
        expect(yield* automations.get(automation.id)).toMatchObject({ runCount: 1, last: { type: "fired" } })
      }),
    )
  })
})

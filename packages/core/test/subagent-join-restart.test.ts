import type { FileSystem } from "@opencode/core/filesystem"
import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { Instance } from "@opencode/core/instance/service"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { KV } from "@opencode/core/kv"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import { daemonShells } from "./fixture/shell-daemon"
import type { LocationServices } from "@opencode/core/location-services"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Shell } from "@opencode/core/shell"
import { Tool } from "@opencode/core/tool"
import { ToolOutput } from "@opencode/core/tool-output"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Context, DateTime, Deferred, Effect, Exit, Layer, Option, Schema, Scope } from "effect"
import { eq } from "drizzle-orm"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionStore.node,
      SessionInbox.node,
      Job.node,
      KV.node,
      CodeModeRepl.node,
      CodeModeSnapshotFile.node,
      Session.node,
    ]),
  ),
)

type SessionID = SessionSchema.ID

const sessionID = (value: string) => SessionSchema.ID.make(value)
const encodeMessage = Schema.encodeSync(SessionMessage.Info)

describe("subagent_join held subagent restart recovery", () => {
  const buildRestart = (
    scope: Scope.Closeable,
    drain: (input: Parameters<SessionRunner.Interface["drain"]>[0]) => Effect.Effect<void>,
    drains: SessionID[] = [],
    flagOverrides = "subagent_join",
    resumeScript?: Effect.Effect<Tool.NormalizedResult, Tool.Error>,
    restartOptions?: Parameters<typeof SessionRestart.layer>[0],
    shell?: Shell.Interface,
  ) =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const inbox = yield* SessionInbox.Service
      const sessionLayer = Layer.effect(
        Session.Service,
        Effect.gen(function* () {
          const execution = yield* SessionExecution.Service
          return Session.Service.of({
            ...sessions,
            synthetic: (input) =>
              sessions
                .synthetic({ ...input, resume: false })
                .pipe(Effect.tap(() => (input.resume === false ? Effect.void : execution.wake(input.sessionID)))),
          })
        }),
      )
      const runner = Layer.succeed(
        SessionRunner.Service,
        SessionRunner.Service.of({
          drain: (input) =>
            Effect.gen(function* () {
              drains.push(input.sessionID)
              // Promote pending inbox rows like the real runner boundary does, so restart wake
              // tests consume notices instead of re-holding the child on its own inbox row.
              yield* inbox.promote(input.sessionID, "input").pipe(Effect.asVoid)
              yield* drain(input)
              return SessionRunner.DrainResult.Complete()
            }).pipe(Effect.provideService(SessionInbox.Service, inbox)),
        }),
      )
      // Minimal Location services so a seeded Code Mode call can resume in restart tests.
      const resumeStub =
        resumeScript === undefined ? undefined : () => Effect.succeed(Option.some(resumeScript))
      const plugin = Layer.succeed(
        Plugin.Service,
        Plugin.Service.of({
          activate: () => Effect.void,
          list: () => Effect.succeed([]),
          gui: () => Effect.succeed(undefined),
          close: () => Effect.void,
          awaitActivation: Effect.void,
          hold: () => Effect.succeed(Effect.void),
        }),
      )
      const sessionContext = Layer.succeed(
        SessionContext.Service,
        SessionContext.Service.of({
          select: (id) =>
            Effect.gen(function* () {
              const session = yield* store.get(id)
              if (session === undefined) return yield* Effect.die(new Error("missing session"))
              // The restart test only reads the agent id and the resume callback from a selection.
              // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
              return {
                session,
                agent: { id: session.agent ?? Agent.ID.make("build") },
                instructions: [],
                tools: {
                  definitions: [],
                  execute: () => Effect.die(new Error("unused")),
                  ...(resumeStub === undefined ? {} : { resume: resumeStub }),
                },
              } as unknown as SessionContext.Selection
            }),
          load: () => Effect.die(new Error("unused")),
          replay: () => Effect.die(new Error("unused")),
          attachmentPaths: () => Effect.succeed(undefined),
          resolveModel: () => Effect.die(new Error("unused")),
          selectTitle: () => Effect.succeed(undefined),
          // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
          request: undefined as never,
        }),
      )
      const output = Layer.succeed(
        ToolOutput.Service,
        ToolOutput.Service.of({
          transform: () => Effect.succeed({ dispose: Effect.void }),
          reload: () => Effect.void,
          truncate: (result) => Effect.succeed(result),
          save: () => Effect.succeed("/tmp/unused"),
          cleanup: () => Effect.void,
        }),
      )
      const locations = Layer.effect(
        LocationServiceMap.Service,
        makeLocationServiceMap(
          () =>
            // The restart test only needs the Session runner, flag, and Code Mode resume stubs from the Location graph.
            // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
            Layer.mergeAll(
              runner,
              Flag.testLayer([], { overrides: flagOverrides }),
              plugin,
              sessionContext,
              output,
              ...(shell ? [Layer.succeed(Shell.Service, shell)] : []),
            ) as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>,
        ),
      )
      return yield* Layer.buildWithScope(
        SessionRestart.layer(restartOptions).pipe(
          Layer.provideMerge(sessionLayer),
          Layer.provideMerge(Layer.fresh(SessionExecution.layer)),
          Layer.provide(Layer.succeed(Database.Service, database)),
          Layer.provide(Layer.succeed(Bus.Service, bus)),
          Layer.provide(Layer.succeed(SessionStore.Service, store)),
          Layer.provide(Layer.succeed(Job.Service, jobs)),
          Layer.provide(
            Layer.succeed(
              SessionInbox.Service,
              inbox,
            ),
          ),
          Layer.provide(
            AppNodeBuilder.build(Instance.node, [LocationServiceMap.node.replace(locations)]).pipe(Layer.fresh),
          ),
        ),
        scope,
      )
    })

  it.effect("rehydrates an unclaimed held subagent with its notificationID and reports once", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = sessionID("ses_restart_join_parent")
      const child = sessionID("ses_restart_join_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Held restart" })
      yield* seedAssistant(database, child, 2, "Held answer")
      const notificationID = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID,
        status: "running",
        description: "Held restart",
        timeCreated: 2,
      })

      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(scope, () => Effect.void, drains)
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      const store = yield* SessionStore.Service
      yield* restart.resumeSuspendedSessions
      yield* execution.awaitIdle(parent)

      expect(drains).not.toContain(child)
      // The rehydrated report wakes the parent and its drain promotes the notice into a message.
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      const messages = (yield* store.messages({ sessionID: parent, order: "asc" })).filter(
        (message) => message.type === "synthetic",
      )
      expect(messages).toHaveLength(1)
      expect(messages[0]?.id).toBe(notificationID)
      expect(messages[0]?.type).toBe("synthetic")
      const body = messageText(messages[0])
      expect(body).toContain('state="completed"')
      expect(body).toContain("Held answer")
      expect(body).not.toContain("Background work still running:")
      expect(body).not.toContain('state="running"')
      expect(yield* jobRows(database, child)).toEqual([])
      expect(yield* claimValue(database, child)).toBeNull()
    }),
  )

  it.effect("wakes a held subagent when its inbox already has pending work instead of reporting", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_restart_wake_parent")
      const child = sessionID("ses_restart_wake_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Held wake" })
      yield* seedAssistant(database, child, 2, "Held answer")
      const notificationID = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID,
        status: "running",
        description: "Held wake",
        timeCreated: 2,
      })
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: child,
        item: { type: "user", payload: { text: "pending prompt" }, delivery: "queue" },
      })

      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(
        scope,
        ({ sessionID: id }) =>
          id === child
            ? Effect.gen(function* () {
                const seq = yield* Bus.latestSequence(database.db, child)
                yield* seedAssistant(database, child, seq + 1, "Woken answer")
              })
            : Effect.void,
        drains,
      )
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      const store = yield* SessionStore.Service
      yield* restart.resumeSuspendedSessions
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)

      expect(drains).toContain(child)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      const messages = (yield* store.messages({ sessionID: parent, order: "asc" })).filter(
        (message) => message.type === "synthetic",
      )
      expect(messages).toHaveLength(1)
      const body = messageText(messages[0])
      expect(body).toContain('state="completed"')
      expect(body).toContain("Woken answer")
      expect(body).not.toContain("Held answer")
      expect(yield* jobRows(database, child)).toEqual([])
      expect(yield* claimValue(database, child)).toBeNull()
    }),
  )

  it.effect("preserves a reused subagent's afterSeq cursor across restart so earlier rounds are not repeated", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = sessionID("ses_restart_cursor_parent")
      const child = sessionID("ses_restart_cursor_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Reused held" })
      yield* seedAssistant(database, child, 1, "First delegation answer")
      yield* seedAssistant(database, child, 3, "Second delegation answer")
      const notificationID = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID,
        status: "running",
        description: "Reused held",
        timeCreated: 2,
        afterSeq: 2,
      })

      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(scope, () => Effect.void, drains)
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      const store = yield* SessionStore.Service
      yield* restart.resumeSuspendedSessions
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)

      expect(drains).not.toContain(child)
      const messages = (yield* store.messages({ sessionID: parent, order: "asc" })).filter(
        (message) => message.type === "synthetic",
      )
      expect(messages).toHaveLength(1)
      expect(messages[0]?.id).toBe(notificationID)
      const body = messageText(messages[0])
      expect(body).toContain("Second delegation answer")
      expect(body).not.toContain("First delegation answer")
      expect(yield* jobRows(database, child)).toEqual([])
    }),
  )

  it.effect("resumes a claimed reused subagent with the saved afterSeq cursor so earlier held turns report", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_restart_resume_cursor_parent")
      const child = sessionID("ses_restart_resume_cursor_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Resumed cursor" })
      yield* store.claim(child)
      yield* seedAssistant(database, child, 1, "Round 1")
      yield* seedIdle(database, child, 2, "succeeded")
      yield* seedAssistant(database, child, 4, "Turn 1 analysis")
      yield* seedIdle(database, child, 5, "succeeded")
      const notificationID = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID,
        status: "running",
        description: "Resumed cursor",
        timeCreated: 2,
        afterSeq: 3,
      })

      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(
        scope,
        ({ sessionID: id }) =>
          Effect.gen(function* () {
            if (id !== child) return
            expect(yield* jobs.subagentAfterSeq(child)).toBe(3)
            const seq = yield* Bus.latestSequence(database.db, child)
            yield* seedAssistant(database, child, seq + 1, "Turn 2 tests passed")
            yield* seedIdle(database, child, seq + 2, "succeeded")
          }),
        drains,
      )
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      yield* restart.resumeSuspendedSessions
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)

      expect(drains).toContain(child)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      const messages = (yield* store.messages({ sessionID: parent, order: "asc" })).filter(
        (message) => message.type === "synthetic",
      )
      expect(messages).toHaveLength(1)
      expect(messages[0]?.id).toBe(notificationID)
      const body = messageText(messages[0])
      expect(body).toContain("Turn 1 analysis")
      expect(body).toContain("Turn 2 tests passed")
      expect(body.indexOf("Turn 1 analysis")).toBeLessThan(body.indexOf("Turn 2 tests passed"))
      expect(body).not.toContain("Round 1")
      expect(yield* claimValue(database, child)).toBeNull()
      expect(yield* jobRows(database, child)).toEqual([])
    }),
  )

  it.effect("keeps the saved afterSeq cursor when a resumed turn holds again before the next turn", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_restart_rehold_cursor_parent")
      const child = sessionID("ses_restart_rehold_cursor_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Reheld cursor" })
      yield* store.claim(child)
      yield* seedAssistant(database, child, 1, "Round 1")
      yield* seedIdle(database, child, 2, "succeeded")
      yield* seedAssistant(database, child, 4, "Turn 1 analysis")
      yield* seedIdle(database, child, 5, "succeeded")
      const notificationID = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID,
        status: "running",
        description: "Reheld cursor",
        timeCreated: 2,
        afterSeq: 3,
      })

      const drains: SessionID[] = []
      let turns = 0
      const secondShell = "sh_restart_rehold_second"
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(
        scope,
        ({ sessionID: id }) =>
          Effect.gen(function* () {
            if (id !== child) return
            turns++
            const seq = yield* Bus.latestSequence(database.db, child)
            if (turns === 1) {
              yield* seedAssistant(database, child, seq + 1, "Turn 2 tests passed")
              yield* seedIdle(database, child, seq + 2, "succeeded")
              yield* jobs.start({
                id: secondShell,
                type: "shell",
                recovery: { kind: "shell", sessionID: child, shellID: secondShell, command: "bun test" },
                background: true,
                run: Effect.never,
              })
              return
            }
            yield* seedAssistant(database, child, seq + 1, "Turn 3 tests passed")
            yield* seedIdle(database, child, seq + 2, "succeeded")
          }),
        drains,
      )
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      yield* restart.resumeSuspendedSessions
      yield* execution.awaitIdle(child)

      expect(turns).toBe(1)
      expect(drains).toContain(child)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobRows(database, child))[0]?.recovery).toMatchObject({ afterSeq: 3 })

      // The next turn runs while the second owned job still blocks, so the held cursor stays pinned.
      yield* execution.wake(child)
      yield* execution.awaitIdle(child)
      expect(turns).toBe(2)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobRows(database, child))[0]?.recovery).toMatchObject({ afterSeq: 3 })

      yield* jobs.cancel(secondShell, { quiet: true })
      yield* execution.awaitIdle(parent)
      const messages = (yield* store.messages({ sessionID: parent, order: "asc" })).filter(
        (message) => message.type === "synthetic",
      )
      expect(messages).toHaveLength(1)
      expect(messages[0]?.id).toBe(notificationID)
      const body = messageText(messages[0])
      expect(body).toContain("Turn 1 analysis")
      expect(body).toContain("Turn 2 tests passed")
      expect(body).toContain("Turn 3 tests passed")
      expect(body.indexOf("Turn 1 analysis")).toBeLessThan(body.indexOf("Turn 2 tests passed"))
      expect(body.indexOf("Turn 2 tests passed")).toBeLessThan(body.indexOf("Turn 3 tests passed"))
      expect(body).not.toContain("Round 1")
      expect(yield* claimValue(database, child)).toBeNull()
      expect(yield* jobRows(database, child)).toEqual([])
    }),
  )

  it.effect(
    "adopts a SubagentTool grandchild of a kept agent() child and registers its job before the resumed script waits",
    () =>
      Effect.gen(function* () {
        const database = yield* Database.Service
        const bus = yield* Bus.Service
        const jobs = yield* Job.Service
        const parent = sessionID("ses_restart_join_script_parent")
        const child = sessionID("ses_restart_join_script_child")
        const grandchild = sessionID("ses_restart_join_script_grandchild")
        const runID = "cm_restart_join_script"
        yield* seedSessions(database, [parent], { time_suspended: Date.now() })
        yield* seedSessions(database, [child], {
          parent_id: parent,
          agent: "general",
          metadata: {
            [CodeModeAgents.METADATA_KEY]: {
              childID: child,
              structured: false,
              kind: "agent",
              runID,
            },
          },
        })
        yield* seedSessions(database, [grandchild], {
          parent_id: child,
          agent: "general",
          time_suspended: Date.now(),
        })
        yield* seedRunningExecute(bus, parent, "call-execute", runID)
        const notificationID = SessionMessage.ID.create()
        yield* seedSubagentRow(database, {
          parent: child,
          child: grandchild,
          notificationID,
          status: "running",
          description: "grandchild",
          timeCreated: 2,
        })
        const scriptStarted = yield* Deferred.make<ReadonlyArray<string>>()
        const release = yield* Deferred.make<void>()
        const resumeScript: Effect.Effect<Tool.NormalizedResult> = Effect.gen(function* () {
          const pending = yield* jobs.unacknowledgedBackground
          yield* Deferred.succeed(scriptStarted, pending.map((item) => item.id))
          yield* Deferred.await(release)
          return { content: [{ type: "text" as const, text: "resumed done" }] }
        })
        const drains: SessionID[] = []
        const scope = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
        const context = yield* buildRestart(
          scope,
          ({ sessionID: id }) => (id === grandchild ? Effect.never : Effect.void),
          drains,
          "full_codemode,subagent_join",
          resumeScript,
        )
        yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
        const started = yield* Deferred.await(scriptStarted).pipe(Effect.timeoutOption("3 seconds"))
        expect(Option.isSome(started)).toBe(true)
        if (Option.isSome(started)) expect(started.value).toContain(grandchild)
        yield* Deferred.succeed(release, undefined)
      }),
  )

  it.effect("keeps a held ancestor waiting for a nested held grandchild without duplicating job rows", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = sessionID("ses_restart_nested_parent")
      const child = sessionID("ses_restart_nested_child")
      const grandchild = sessionID("ses_restart_nested_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Held ancestor" })
      yield* seedSessions(database, [grandchild], { parent_id: child, agent: "explore", title: "Held grandchild" })
      yield* seedAssistant(database, child, 2, "Ancestor answer")
      yield* seedAssistant(database, grandchild, 2, "Grandchild answer")
      const childNotification = SessionMessage.ID.create()
      const grandchildNotification = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID: childNotification,
        status: "running",
        description: "Held ancestor",
        timeCreated: 1,
      })
      yield* seedSubagentRow(database, {
        parent: child,
        child: grandchild,
        notificationID: grandchildNotification,
        status: "running",
        description: "Held grandchild",
        timeCreated: 2,
      })

      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(scope, () => Effect.void, drains)
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      const store = yield* SessionStore.Service
      yield* restart.resumeSuspendedSessions
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)

      // The grandchild reported to the child; the child consumed the notice, then unheld its
      // original row and reported once to the parent without duplicating job rows.
      expect(yield* SessionInbox.list(database.db, child)).toEqual([])
      const childMessages = yield* store.messages({ sessionID: child, order: "asc" })
      expect(childMessages.some((message) => messageText(message).includes("Grandchild answer"))).toBe(true)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      const parentMessages = (yield* store.messages({ sessionID: parent, order: "asc" })).filter(
        (message) => message.type === "synthetic",
      )
      expect(parentMessages).toHaveLength(1)
      expect(parentMessages[0]?.id).toBe(childNotification)
      expect(messageText(parentMessages[0])).toContain("Ancestor answer")
      expect(drains).toContain(child)
      expect(yield* jobRows(database, child)).toEqual([])
      expect(yield* jobRows(database, grandchild)).toEqual([])
    }),
  )

  it.effect("counts a kept agent() child's active SubagentTool grandchild once at the resume budget limit", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const store = yield* SessionStore.Service
      const parent = sessionID("ses_restart_h1_active_parent")
      const child = sessionID("ses_restart_h1_active_child")
      const grandchild = sessionID("ses_restart_h1_active_grandchild")
      const runID = "cm_restart_h1_active"
      yield* seedSessions(database, [parent], { time_suspended: Date.now() })
      yield* seedSessions(database, [child], {
        parent_id: parent,
        agent: "general",
        metadata: {
          [CodeModeAgents.METADATA_KEY]: {
            childID: child,
            structured: false,
            kind: "agent",
            runID,
          },
        },
      })
      yield* seedSessions(database, [grandchild], {
        parent_id: child,
        agent: "general",
        time_suspended: Date.now(),
      })
      yield* seedRunningExecute(bus, parent, "call-execute", runID)
      const notificationID = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent: child,
        child: grandchild,
        notificationID,
        status: "running",
        description: "grandchild",
        timeCreated: 2,
      })
      const scriptStarted = yield* Deferred.make<ReadonlyArray<string>>()
      const release = yield* Deferred.make<void>()
      const resumeScript: Effect.Effect<Tool.NormalizedResult> = Effect.gen(function* () {
        const pending = yield* jobs.unacknowledgedBackground
        yield* Deferred.succeed(
          scriptStarted,
          pending.map((item) => item.id),
        )
        yield* Deferred.await(release)
        return { content: [{ type: "text" as const, text: "resumed done" }] }
      })
      const drains: SessionID[] = []
      let attemptsAtDrain: number | undefined
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(
        scope,
        ({ sessionID: id }) =>
          Effect.gen(function* () {
            if (id !== grandchild) return
            if (attemptsAtDrain === undefined) attemptsAtDrain = yield* attempts(database, grandchild)
            const seq = yield* Bus.latestSequence(database.db, grandchild)
            yield* seedAssistant(database, grandchild, seq + 1, "Grandchild finished")
          }),
        drains,
        "full_codemode,subagent_join",
        resumeScript,
        { maxAttempts: 1 },
      )
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      yield* restart.resumeSuspendedSessions
      const started = yield* Deferred.await(scriptStarted).pipe(Effect.timeoutOption("3 seconds"))
      expect(Option.isSome(started)).toBe(true)
      if (Option.isSome(started)) expect(started.value).toContain(grandchild)
      yield* Deferred.succeed(release, undefined)
      yield* execution.awaitIdle(grandchild)
      yield* execution.awaitIdle(child)

      expect(attemptsAtDrain).toBe(1)
      const restartNotices = (yield* store.messages({ sessionID: grandchild, order: "asc" })).filter(
        (message) => message.type === "synthetic" && message.metadata?.notice === "restart",
      )
      expect(restartNotices).toHaveLength(1)
      expect(drains.filter((id) => id === grandchild)).toHaveLength(1)
      expect(yield* claimValue(database, grandchild)).toBeNull()
      expect(yield* jobRows(database, grandchild)).toEqual([])
      expect(
        (yield* store.messages({ sessionID: child, order: "asc" })).some((message) =>
          messageText(message).includes("Grandchild finished"),
        ),
      ).toBe(true)
    }),
  )

  it.effect("abandons a cancelled unsettled SubagentTool grandchild of a kept agent() child", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_restart_h1_cancel_parent")
      const child = sessionID("ses_restart_h1_cancel_child")
      const grandchild = sessionID("ses_restart_h1_cancel_grandchild")
      const runID = "cm_restart_h1_cancel"
      yield* seedSessions(database, [parent], { time_suspended: Date.now() })
      yield* seedSessions(database, [child], {
        parent_id: parent,
        agent: "general",
        metadata: {
          [CodeModeAgents.METADATA_KEY]: {
            childID: child,
            structured: false,
            kind: "agent",
            runID,
          },
        },
      })
      yield* seedSessions(database, [grandchild], {
        parent_id: child,
        agent: "general",
        time_suspended: Date.now(),
        doorbell: "steer",
      })
      yield* seedRunningExecute(bus, parent, "call-execute", runID)
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: grandchild,
        item: { type: "user", payload: { text: "should not run" }, delivery: "steer" },
      })
      yield* seedSubagentRow(database, {
        parent: child,
        child: grandchild,
        notificationID: SessionMessage.ID.create(),
        status: "cancelled",
        description: "cancelled grandchild",
        timeCreated: 2,
      })
      const release = yield* Deferred.make<void>()
      const resumeScript: Effect.Effect<Tool.NormalizedResult> = Effect.gen(function* () {
        yield* jobs.unacknowledgedBackground
        yield* Deferred.await(release)
        return { content: [{ type: "text" as const, text: "resumed done" }] }
      })
      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(scope, () => Effect.void, drains, "full_codemode,subagent_join", resumeScript)
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* execution.awaitIdle(grandchild)
      yield* Deferred.succeed(release, undefined)

      expect(drains).not.toContain(grandchild)
      expect(yield* doorbellValue(database, grandchild)).toBeNull()
      expect(yield* claimValue(database, grandchild)).toBeNull()
      expect(yield* SessionInbox.list(database.db, grandchild)).toMatchObject([
        { type: "user", payload: { text: "should not run" } },
      ])
    }),
  )

  it.effect("abandons dead agent.start() workers and unresumed agent() children under a kept agent() child", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const store = yield* SessionStore.Service
      const parent = sessionID("ses_restart_h1r_parent")
      const child = sessionID("ses_restart_h1r_child")
      const worker = sessionID("ses_restart_h1r_worker")
      const descendant = sessionID("ses_restart_h1r_descendant")
      const nested = sessionID("ses_restart_h1r_nested")
      const runID = "cm_restart_h1r_parent"
      yield* seedSessions(database, [parent], { time_suspended: Date.now() })
      yield* seedSessions(database, [child], {
        parent_id: parent,
        agent: "general",
        metadata: {
          [CodeModeAgents.METADATA_KEY]: {
            childID: child,
            structured: false,
            kind: "agent",
            runID,
          },
        },
      })
      yield* seedSessions(database, [worker], {
        parent_id: child,
        agent: "general",
        time_suspended: Date.now(),
        doorbell: "input",
        metadata: {
          [CodeModeAgents.METADATA_KEY]: {
            childID: worker,
            structured: false,
            kind: "worker",
          },
        },
      })
      yield* seedSessions(database, [descendant], {
        parent_id: worker,
        agent: "general",
        time_suspended: Date.now(),
        doorbell: "steer",
      })
      yield* seedSessions(database, [nested], {
        parent_id: child,
        agent: "general",
        doorbell: "steer",
        metadata: {
          [CodeModeAgents.METADATA_KEY]: {
            childID: nested,
            structured: false,
            kind: "agent",
            runID: "cm_restart_h1r_dead",
          },
        },
      })
      yield* seedRunningExecute(bus, parent, "call-execute", runID)
      const release = yield* Deferred.make<void>()
      const resumeScript: Effect.Effect<Tool.NormalizedResult> = Effect.gen(function* () {
        yield* jobs.unacknowledgedBackground
        yield* Deferred.await(release)
        return { content: [{ type: "text" as const, text: "resumed done" }] }
      })
      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(scope, () => Effect.void, drains, "full_codemode,subagent_join", resumeScript)
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* execution.awaitIdle(worker)
      yield* execution.awaitIdle(descendant)
      yield* execution.awaitIdle(nested)
      yield* Deferred.succeed(release, undefined)
      yield* execution.awaitIdle(parent)

      expect(drains).not.toContain(worker)
      expect(drains).not.toContain(descendant)
      expect(drains).not.toContain(nested)
      for (const id of [worker, descendant, nested]) {
        expect(yield* doorbellValue(database, id)).toBeNull()
        expect(yield* claimValue(database, id)).toBeNull()
      }
      const workerSession = yield* store.get(worker)
      expect(CodeModeAgents.isClosedWorker(worker, workerSession?.metadata)).toBe(true)
    }),
  )

  it.live("abandons a cancelled unsettled subagent without recovering its backgrounded Code Mode call", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_restart_m2_parent")
      const child = sessionID("ses_restart_m2_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], {
        parent_id: parent,
        agent: "explore",
        time_suspended: Date.now(),
        doorbell: "steer",
      })
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID: SessionMessage.ID.create(),
        status: "cancelled",
        description: "cancelled child",
        timeCreated: 1,
      })
      const runID = "cm_restart_m2_script"
      yield* seedRunningExecute(bus, child, "call-execute", runID)
      const assistantMessageID = yield* seedRunningShell(bus, child, "call-shell")
      const daemon = yield* daemonShells()
      const info = yield* daemon.withShell("/project", (shell) =>
        shell.create({
          shell: "/bin/sh",
          command: "work",
          cwd: "/tmp",
          waited: true,
          toolCall: { sessionID: child, assistantMessageID, callID: "call-shell" },
        }),
      )
      daemon.daemon.output(1, "finished output\n")
      daemon.daemon.exit(1, 0)
      let scriptResumed = false
      const resumeScript: Effect.Effect<Tool.NormalizedResult> = Effect.sync(() => {
        scriptResumed = true
        return { content: [{ type: "text" as const, text: "resumed done" }] }
      })
      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const shell = yield* daemon.openShell("/project").pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildRestart(
        scope,
        () => Effect.void,
        drains,
        "full_codemode,subagent_join",
        resumeScript,
        undefined,
        shell,
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* execution.awaitIdle(child)

      expect(scriptResumed).toBe(false)
      expect(drains).not.toContain(child)
      expect(yield* doorbellValue(database, child)).toBeNull()
      expect(yield* claimValue(database, child)).toBeNull()
      expect(yield* SessionInbox.list(database.db, child)).toEqual([])
      expect(yield* jobs.get(info.id)).toBeUndefined()
    }),
  )

  for (const scope of ["steer", "input"] as const) {
    it.effect(`keeps an unclaimed ringing durable agent() child (${scope}) alive across restart`, () =>
      Effect.gen(function* () {
        const database = yield* Database.Service
        const bus = yield* Bus.Service
        const jobs = yield* Job.Service
        const store = yield* SessionStore.Service
        const inbox = yield* SessionInbox.Service
        const parent = sessionID(`ses_restart_h2_${scope}_parent`)
        const child = sessionID(`ses_restart_h2_${scope}_child`)
        const runID = `cm_restart_h2_${scope}`
        yield* seedSessions(database, [parent], { time_suspended: Date.now() })
        yield* seedSessions(database, [child], {
          parent_id: parent,
          agent: "general",
          doorbell: scope,
          metadata: {
            [CodeModeAgents.METADATA_KEY]: {
              childID: child,
              structured: false,
              kind: "agent",
              runID,
            },
          },
        })
        yield* seedRunningExecute(bus, parent, "call-execute", runID)
        yield* inbox.admit({
          id: SessionMessage.ID.create(),
          sessionID: child,
          item: { type: "user", payload: { text: "wake child" }, delivery: scope === "steer" ? "steer" : "queue" },
        })
        const release = yield* Deferred.make<void>()
        const resumeScript: Effect.Effect<Tool.NormalizedResult> = Effect.gen(function* () {
          yield* jobs.unacknowledgedBackground
          yield* Deferred.await(release)
          return { content: [{ type: "text" as const, text: "resumed done" }] }
        })
        const drains: SessionID[] = []
        const scopeResource = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(scopeResource, Exit.void))
        const context = yield* buildRestart(
          scopeResource,
          ({ sessionID: id }) =>
            Effect.gen(function* () {
              if (id !== child) return
              const seq = yield* Bus.latestSequence(database.db, child)
              yield* seedAssistant(database, child, seq + 1, "Ringing child finished")
            }),
          drains,
          "full_codemode,subagent_join",
          resumeScript,
        )
        const execution = Context.get(context, SessionExecution.Service)
        yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
        yield* execution.awaitIdle(child)
        yield* Deferred.succeed(release, undefined)

        expect(drains).toContain(child)
        expect(yield* doorbellValue(database, child)).toBeNull()
        expect(yield* claimValue(database, child)).toBeNull()
        expect(yield* SessionInbox.list(database.db, child)).toEqual([])
        expect(
          (yield* store.messages({ sessionID: child, order: "asc" })).some(
            (message) => message.type === "user" && message.text === "wake child",
          ),
        ).toBe(true)
      }),
    )
  }

  it.effect("does not revive a stopped parent when a held subagent report races an interrupt on restart", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const parent = sessionID("ses_restart_h3_stop_parent")
      const child = sessionID("ses_restart_h3_stop_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Held report" })
      yield* seedAssistant(database, child, 2, "Held answer")
      const notificationID = SessionMessage.ID.create()
      yield* seedSubagentRow(database, {
        parent,
        child,
        notificationID,
        status: "running",
        description: "Held report",
        timeCreated: 2,
      })

      const drains: SessionID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildRestart(scope, ({ sessionID: id }) => Effect.sync(() => void drains.push(id)), drains)
      const execution = Context.get(context, SessionExecution.Service)
      let raced = false
      const unsubscribe = yield* bus.listen((event) => {
        if (event.type !== SessionEvent.InboxEnqueued.type) return Effect.void
        const data = event.data as { sessionID: SessionSchema.ID }
        if (data.sessionID !== parent || raced) return Effect.void
        raced = true
        return execution.interrupt(parent).pipe(Effect.asVoid)
      })
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* execution.awaitIdle(parent)
      yield* unsubscribe

      expect(raced).toBe(true)
      expect(drains).not.toContain(parent)
      expect(yield* doorbellValue(database, parent)).toBeNull()
      expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(1)
    }),
  )
})

function seedSessions(
  database: Database.Service["Service"],
  sessionIDs: ReadonlyArray<SessionID>,
  values: Partial<
    Pick<typeof SessionTable.$inferInsert, "parent_id" | "title" | "metadata" | "time_suspended" | "doorbell">
  > & {
    readonly agent?: string
  } = {},
) {
  const { agent, ...rest } = values
  return Effect.gen(function* () {
    yield* database.db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* database.db
      .insert(SessionTable)
      .values(
        sessionIDs.map((id) => ({
          id,
          project_id: Project.ID.global,
          slug: id,
          directory: "/project",
          title: rest.title ?? id,
          version: "test",
          ...(rest.parent_id ? { parent_id: rest.parent_id } : {}),
          ...(rest.metadata ? { metadata: rest.metadata } : {}),
          ...(rest.time_suspended === undefined ? {} : { time_suspended: rest.time_suspended }),
          ...(rest.doorbell === undefined ? {} : { doorbell: rest.doorbell }),
          ...(agent ? { agent: Agent.ID.make(agent) } : {}),
        })),
      )
      .run()
      .pipe(Effect.orDie)
  })
}

function seedAssistant(
  database: Database.Service["Service"],
  sessionID: SessionID,
  seq: number,
  text: string,
) {
  const id = SessionMessage.ID.make(`msg_seed_${sessionID}_${seq}`)
  const {
    id: _,
    type,
    ...data
  } = encodeMessage(
    SessionMessage.Assistant.make({
      id,
      type: "assistant",
      agent: Agent.ID.make("build"),
      model: { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") },
      content: [SessionMessage.AssistantText.make({ type: "text", text })],
      time: { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(1) },
    }),
  )
  return database.db
    .insert(SessionMessageTable)
    .values({ id, session_id: sessionID, type, seq, time_created: 0, data })
    .run()
    .pipe(Effect.orDie)
}

function seedRunningShell(bus: Bus.Interface, sessionID: SessionID, callID: string) {
  return Effect.gen(function* () {
    const assistantMessageID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: Model.ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: callID, name: "shell" })
    yield* bus.publish(SessionEvent.Tool.Called, {
      sessionID,
      assistantMessageID,
      id: callID,
      input: { command: "work" },
      executed: false,
    })
    return assistantMessageID
  })
}

function seedRunningExecute(bus: Bus.Interface, sessionID: SessionID, callID: string, runID: string) {
  return Effect.gen(function* () {
    const assistantMessageID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: Model.ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: callID, name: "execute" })
    yield* bus.publish(SessionEvent.Tool.Called, {
      sessionID,
      assistantMessageID,
      id: callID,
      input: { code: "return 1" },
      executed: false,
    })
    yield* bus.publish(SessionEvent.Tool.Durable, { sessionID, assistantMessageID, id: callID, data: { runID } })
  })
}

function seedIdle(
  database: Database.Service["Service"],
  sessionID: SessionID,
  seq: number,
  outcome: SessionMessage.Idle["outcome"],
) {
  const id = SessionMessage.ID.make(`msg_seed_idle_${sessionID}_${seq}`)
  const {
    id: _,
    type,
    ...data
  } = encodeMessage(SessionMessage.Idle.make({ id, type: "idle", outcome, time: { created: DateTime.makeUnsafe(0) } }))
  return database.db
    .insert(SessionMessageTable)
    .values({ id, session_id: sessionID, type, seq, time_created: 0, data })
    .run()
    .pipe(Effect.orDie)
}

function seedSubagentRow(
  database: Database.Service["Service"],
  input: {
    readonly parent: SessionID
    readonly child: SessionID
    readonly notificationID: SessionMessage.ID
    readonly status: "running" | "completed" | "error" | "cancelled"
    readonly description: string
    readonly timeCreated: number
    readonly afterSeq?: number
  },
) {
  return database.db
    .insert(JobTable)
    .values({
      notification_id: input.notificationID,
      id: input.child,
      session_id: input.parent,
      child_session_id: input.child,
      kind: "subagent",
      title: input.description,
      status: input.status,
      output: null,
      error: null,
      recovery: {
        kind: "subagent",
        parentSessionID: input.parent,
        childSessionID: input.child,
        agent: "explore",
        description: input.description,
        ...(input.afterSeq === undefined ? {} : { afterSeq: input.afterSeq }),
      },
      time_created: input.timeCreated,
      time_updated: input.timeCreated,
    })
    .run()
    .pipe(Effect.orDie)
}

function jobRows(database: Database.Service["Service"], child: SessionID) {
  return database.db.select().from(JobTable).where(eq(JobTable.id, child)).all().pipe(Effect.orDie)
}

function attempts(database: Database.Service["Service"], sessionID: SessionID) {
  return database.db
    .select({ attempts: SessionTable.resume_attempts })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row?.attempts),
    )
}

function claimValue(database: Database.Service["Service"], sessionID: SessionID) {
  return database.db
    .select({ claimed: SessionTable.time_suspended })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row?.claimed),
    )
}

function messageText(message: SessionMessage.Info | undefined) {
  return message?.type === "synthetic" ? message.text : ""
}

function doorbellValue(database: Database.Service["Service"], sessionID: SessionID) {
  return database.db
    .select({ doorbell: SessionTable.doorbell })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row?.doorbell ?? null),
    )
}

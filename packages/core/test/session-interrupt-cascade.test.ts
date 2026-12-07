import { describe, expect } from "bun:test"
import type { FileSystem } from "@opencode/core/filesystem"
import { Agent } from "@opencode/core/agent"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { KV } from "@opencode/core/kv"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import type { LocationServices } from "@opencode/core/location-services"
import { AbsolutePath } from "@opencode/core/schema"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { SessionStopping } from "@opencode/core/session/stopping"
import { Shell } from "@opencode/core/shell"
import { Context, DateTime, Deferred, Effect, Exit, Layer, Schema, Scope } from "effect"
import { testEffect } from "./lib/effect"
import { globalProjectNode } from "./lib/project"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import { offlineModels } from "./fixture/models"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, SessionStore.node, SessionInbox.node, Job.node, KV.node])),
)

function seedSessions(
  database: Database.Service["Service"],
  sessionIDs: ReadonlyArray<Session.ID>,
  values: Partial<Pick<typeof SessionTable.$inferInsert, "parent_id">> = {},
) {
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
          title: id,
          version: "test",
          ...values,
        })),
      )
      .run()
      .pipe(Effect.orDie)
  })
}

function claims(database: Database.Service["Service"]) {
  return database.db
    .select({ id: SessionTable.id, claimed: SessionTable.time_suspended })
    .from(SessionTable)
    .all()
    .pipe(
      Effect.orDie,
      Effect.map((rows) => Object.fromEntries(rows.map((row) => [row.id, row.claimed !== null]))),
    )
}

const encodeMessage = Schema.encodeSync(SessionMessage.Info)

/** Puts a finished assistant turn in `sessionID`, so a settlement of that session has something to report. */
function seedAssistant(database: Database.Service["Service"], sessionID: Session.ID, seq: number, text: string) {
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

/** Builds a Session graph with real execution over the harness services, so the durable state stays put across builds. */
function buildSessions(
  scope: Scope.Closeable,
  onDrain: (input: { readonly sessionID: Session.ID }) => Effect.Effect<void>,
) {
  return Effect.gen(function* () {
    const database = yield* Database.Service
    const bus = yield* Bus.Service
    const store = yield* SessionStore.Service
    const inbox = yield* SessionInbox.Service
    const jobs = yield* Job.Service
    const locations = Layer.effect(
      LocationServiceMap.Service,
      makeLocationServiceMap(() =>
        // The harness only needs the Session runner from the Location graph.
        // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
        Layer.succeed(
          SessionRunner.Service,
          SessionRunner.Service.of({
            drain: (input) =>
              onDrain({ sessionID: input.sessionID }).pipe(Effect.as(SessionRunner.DrainResult.Complete())),
          }),
        ) as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>,
      ),
    )
    return yield* Layer.buildWithScope(
      AppNodeBuilder.build(
        LayerNode.group([Session.node, SessionExecution.node, SessionRestart.node]),
        [
          Database.node.replace(Layer.succeed(Database.Service, database)),
          Bus.node.replace(Layer.succeed(Bus.Service, bus)),
          SessionStore.node.replace(Layer.succeed(SessionStore.Service, store)),
          SessionInbox.node.replace(Layer.succeed(SessionInbox.Service, inbox)),
          Job.node.replace(Layer.succeed(Job.Service, jobs)),
          Project.node.replace(globalProjectNode),
          SessionModelTransport.node.replace(
            Layer.succeed(
              SessionModelTransport.Service,
              SessionModelTransport.Service.of({
                bind: () => ({ execute: () => Effect.die("the harness has no model transport") }),
                close: () => Effect.void,
                closeAll: Effect.void,
              }),
            ),
          ),
          LocationServiceMap.node.replace(locations),
          offlineModels,
          Shell.daemonNode.replace(
            Layer.succeed(
              Shell.Daemon,
              Shell.Daemon.of({
                at: () => Effect.die("the harness has no daemon registry"),
                watch: (effect) => effect.pipe(Effect.ignore, Effect.forkIn(scope), Effect.asVoid),
                handoffPrepared: () => false,
              }),
            ),
          ),
        ],
      ),
      scope,
    )
  })
}

/** Waits until `sessionID`'s first drain is in flight. */
const waitRunning = (running: Map<Session.ID, Deferred.Deferred<void>>, sessionID: Session.ID) =>
  running.get(sessionID)
    ? Deferred.await(running.get(sessionID)!)
    : Effect.die(`no drain registered for ${sessionID}`)

/**
 * One hanging drain per Session, counted.
 *
 * The first drain releases the waiting `start` and then hangs, so the turn stays in flight until something
 * interrupts it. Any later drain settles immediately: a Session restarted after being stopped would otherwise hang
 * the test forever, and the count is what separates a stopped Session from a restarted one.
 */
const startedDrains = (sessionIDs: ReadonlyArray<Session.ID>) => {
  const running = new Map<Session.ID, Deferred.Deferred<void>>(
    sessionIDs.map((sessionID) => [sessionID, Deferred.makeUnsafe<void>()]),
  )
  const drained = new Map<Session.ID, number>()
  return {
    running,
    /** How many drains this Session has entered. More than one means it restarted. */
    drains: (sessionID: Session.ID) => drained.get(sessionID) ?? 0,
    /** Resumes `sessionID` in `scope` without waiting out the turn, then waits for its drain to start. */
    start: (execution: SessionExecution.Interface, scope: Scope.Closeable, sessionID: Session.ID) =>
      execution.resume(sessionID).pipe(Effect.forkIn(scope), Effect.andThen(waitRunning(running, sessionID))),
    onDrain: (input: { readonly sessionID: Session.ID }) => {
      const count = (drained.get(input.sessionID) ?? 0) + 1
      drained.set(input.sessionID, count)
      if (count > 1) return Effect.void
      const deferred = running.get(input.sessionID)
      if (!deferred) return Effect.never
      return Deferred.succeed(deferred, undefined).pipe(Effect.andThen(Effect.never))
    },
  }
}

describe("Session.interrupt cascade", () => {
  it.effect("interrupting a session stops its subagent tree and leaves it stopped", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_cascade_parent")
      const child = Session.ID.make("ses_cascade_child")
      const grandchild = Session.ID.make("ses_cascade_grandchild")
      const sibling = Session.ID.make("ses_cascade_sibling")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* seedSessions(database, [grandchild], { parent_id: child })
      // Unrelated work in the same project: nothing in the cascade should touch it.
      yield* seedSessions(database, [sibling])

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const drains = startedDrains([parent, child, grandchild, sibling])
      const context = yield* buildSessions(scope, drains.onDrain)
      const sessions = Context.get(context, Session.Service)
      const execution = Context.get(context, SessionExecution.Service)

      // A background subagent job drives the child; plain resumes drive the rest.
      yield* jobs.start({
        id: child,
        type: "subagent",
        background: true,
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "general",
          description: "Read the tree",
        },
        run: execution.resume(child).pipe(Effect.as("unused")),
      })
      yield* Effect.all([
        drains.start(execution, scope, parent),
        drains.start(execution, scope, grandchild),
        drains.start(execution, scope, sibling),
        waitRunning(drains.running, child),
      ])

      expect(yield* claims(database)).toEqual({
        [parent]: true,
        [child]: true,
        [grandchild]: true,
        [sibling]: true,
      })
      expect(yield* jobs.runningBackground).toEqual([
        {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "general",
          description: "Read the tree",
        },
      ])

      expect(yield* sessions.interrupt(parent, { cascade: true })).toBeTrue()
      yield* execution.awaitIdle(parent)

      // Every turn in the tree is gone: each claim is released, so none of them comes back after a restart.
      expect(yield* execution.isActive(parent)).toBe(false)
      expect(yield* execution.isActive(child)).toBe(false)
      expect(yield* execution.isActive(grandchild)).toBe(false)
      expect(yield* claims(database)).toEqual({
        [parent]: false,
        [child]: false,
        [grandchild]: false,
        [sibling]: true,
      })
      const suspended = yield* store.listSuspended()
      expect(suspended.filter((id) => id === parent || id === child || id === grandchild)).toEqual([])
      expect(yield* jobs.runningBackground).toEqual([])
      expect(yield* jobs.pendingBackground).toEqual([])

      // The point of the cascade: stopping a child must not ring the parent's doorbell. The parent ran one turn
      // and no notice reached its inbox, so a session the user stopped stays stopped.
      expect(drains.drains(parent)).toBe(1)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      // The sibling is nobody's subagent of the interrupted session and keeps running.
      expect(yield* execution.isActive(sibling)).toBe(true)
      expect(drains.drains(sibling)).toBe(1)
      yield* execution.interrupt(sibling)
      yield* execution.awaitIdle(sibling)
    }),
  )

  it.effect("an interrupt without resume leaves the user's queued message pending", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const parent = Session.ID.make("ses_queued_parent")
      const child = Session.ID.make("ses_queued_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const drains = startedDrains([parent, child])
      const context = yield* buildSessions(scope, drains.onDrain)
      const sessions = Context.get(context, Session.Service)
      const execution = Context.get(context, SessionExecution.Service)

      yield* drains.start(execution, scope, parent)
      yield* drains.start(execution, scope, child)

      // A follow-up typed while the turn was running. The REST default, the app's revert, the voice tools and the
      // subagent stop button all interrupt without `resume`, and none of them is allowed to throw away what the user
      // wrote — only the notices a stopped tree would ring back.
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: parent,
        item: { type: "user", payload: { text: "Ask about the cache" }, delivery: "steer" },
      })

      expect(yield* sessions.interrupt(parent, { cascade: true })).toBeTrue()
      yield* execution.awaitIdle(parent)

      expect(yield* execution.isActive(child)).toBe(false)
      expect(yield* execution.isActive(parent)).toBe(false)
      // Stopped, not restarted: the queued message waits for the user to steer or resume explicitly.
      expect(drains.drains(parent)).toBe(1)
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { type: "user", payload: { text: "Ask about the cache" }, delivery: "steer" },
      ])
    }),
  )

  it.effect("interrupting without a cascade leaves the tree running", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_cascade_off_parent")
      const child = Session.ID.make("ses_cascade_off_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const drains = startedDrains([parent, child])
      const context = yield* buildSessions(scope, drains.onDrain)
      const sessions = Context.get(context, Session.Service)
      const execution = Context.get(context, SessionExecution.Service)
      yield* drains.start(execution, scope, parent)
      yield* drains.start(execution, scope, child)

      expect(yield* sessions.interrupt(parent, { cascade: false })).toBeTrue()
      yield* execution.awaitIdle(parent)

      expect(yield* execution.isActive(child)).toBe(true)
      expect((yield* claims(database))[child]).toBe(true)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      yield* execution.interrupt(child)
      yield* execution.awaitIdle(child)
    }),
  )

  it.effect("a restart after a cascade resumes none of the stopped sessions", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_cascade_restart_parent")
      const child = Session.ID.make("ses_cascade_restart_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })

      const firstScope = yield* Scope.fork(yield* Effect.scope)
      const drains = startedDrains([parent, child])
      const context = yield* buildSessions(firstScope, drains.onDrain)
      yield* drains.start(Context.get(context, SessionExecution.Service), firstScope, parent)
      yield* drains.start(Context.get(context, SessionExecution.Service), firstScope, child)

      yield* Context.get(context, Session.Service).interrupt(parent, { cascade: true })
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })

      // This process dies mid-turn, then a fresh boot reads the same database.
      yield* Scope.close(firstScope, Exit.void)

      const secondScope = yield* Scope.fork(yield* Effect.scope)
      yield* Effect.addFinalizer(() => Scope.close(secondScope, Exit.void))
      const resumed: Session.ID[] = []
      const after = yield* buildSessions(
        secondScope,
        ({ sessionID }) => Effect.sync(() => void resumed.push(sessionID)),
      )
      yield* Context.get(after, SessionRestart.Service).resumeSuspendedSessions

      expect(resumed).toEqual([])
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
    }),
  )

  it.effect("interrupting with resume keeps the user's steer and restarts the session", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_resume_parent")
      const child = Session.ID.make("ses_resume_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* seedAssistant(database, child, 100, "Read part of the tree")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const drains = startedDrains([parent, child])
      const context = yield* buildSessions(scope, drains.onDrain)
      const sessions = Context.get(context, Session.Service)
      const execution = Context.get(context, SessionExecution.Service)

      yield* jobs.start({
        id: child,
        type: "subagent",
        background: true,
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "general",
          description: "Read the tree",
        },
        run: execution.resume(child).pipe(Effect.as("unused")),
      })
      yield* drains.start(execution, scope, parent)
      yield* waitRunning(drains.running, child)

      // What the user typed while the turn was running: a steer, admitted but not yet woken.
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: parent,
        item: { type: "user", payload: { text: "Change course" }, delivery: "steer" },
      })

      expect(yield* sessions.interrupt(parent, { cascade: true, resume: true })).toBeTrue()
      yield* execution.awaitIdle(parent)

      // The cascade still took the whole tree down.
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
      expect(yield* execution.isActive(child)).toBe(false)
      expect(yield* jobs.runningBackground).toEqual([])

      // The user's own queued input is what a resumed stop keeps: it is neither dropped nor retired into a notice.
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { type: "user", payload: { text: "Change course" }, delivery: "steer" },
      ])
      // One hanging turn, then the successor the resume started for that steer.
      expect(drains.drains(parent)).toBe(2)
      // Releasing the mark is the point: it gates reporting, so holding it past settle would silence the next turn.
      expect(SessionStopping.isStopping(parent)).toBe(false)
    }),
  )

  it.effect("a session stopped and resumed still receives the reports it starts next", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_resume_report_parent")
      const child = Session.ID.make("ses_resume_report_child")
      const successor = Session.ID.make("ses_resume_report_successor")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* seedSessions(database, [successor], { parent_id: parent })
      yield* seedAssistant(database, child, 100, "Partial read")
      yield* seedAssistant(database, successor, 100, "The report the parent gets back")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      // Only the stopped tree hangs; everything else settles immediately, so the successor's turn can finish and report.
      const drains = startedDrains([parent, child])
      const context = yield* buildSessions(scope, (input) =>
        drains.running.has(input.sessionID) ? drains.onDrain(input) : Effect.void,
      )
      const sessions = Context.get(context, Session.Service)
      const execution = Context.get(context, SessionExecution.Service)

      yield* drains.start(execution, scope, parent)
      yield* drains.start(execution, scope, child)

      expect(yield* sessions.interrupt(parent, { cascade: true })).toBeTrue()
      yield* execution.awaitIdle(parent)
      // The stopped child's report never reached the parent.
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      // Come back for the user's next turn: nothing in the stopped tree may still be marked, or the reports this
      // turn starts would be silently dropped as though the parent were still being torn down.
      yield* sessions.interrupt(parent, { cascade: false, resume: true })
      expect(SessionStopping.isStopping(parent)).toBe(false)
      expect(SessionStopping.isStopping(child)).toBe(false)

      yield* execution.wake(successor)
      yield* execution.awaitIdle(successor)
      // The report woke the parent, whose successor turn settles immediately in this harness.
      yield* execution.awaitIdle(parent)

      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        {
          type: "synthetic",
          delivery: "steer",
          payload: { metadata: { source: "subagent", childID: successor, state: "completed" } },
        },
      ])
    }),
  )
})

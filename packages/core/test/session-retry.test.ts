import { describe, expect } from "bun:test"
import { AIError } from "@opencode/ai/effect"
import { Bus } from "@opencode/core/bus"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import type { FileSystem } from "@opencode/core/filesystem"
import { Flag } from "@opencode/core/flag"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import type { LocationServices } from "@opencode/core/location-services"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Provider } from "@opencode/schema/provider"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { eq } from "drizzle-orm"
import { Deferred, Effect, Exit, Layer } from "effect"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import { it } from "./lib/effect"

type DrainFn = (input: Parameters<SessionRunner.Interface["drain"]>[0]) => Effect.Effect<void, SessionRunner.RunError>

const makeHarness = (drain: DrainFn) =>
  Effect.gen(function* () {
    const runner = Layer.succeed(
      SessionRunner.Service,
      SessionRunner.Service.of({
        drain: (input) => drain(input).pipe(Effect.as(SessionRunner.DrainResult.Complete())),
      }),
    )
    const locations = makeGlobalNode({
      service: LocationServiceMap.Service,
      deps: [],
      layer: Layer.effect(
        LocationServiceMap.Service,
        makeLocationServiceMap(
          () =>
            // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
            Layer.mergeAll(runner, Flag.testLayer([])) as unknown as Layer.Layer<
              LocationServices,
              FileSystem.DirectoryNotFoundError
            >,
        ),
      ),
    })
    const layer = AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        SessionStore.node,
        SessionInbox.node,
        SessionExecution.node,
        Session.node,
      ]),
      [LocationServiceMap.node.replace(locations)],
    )
    return layer
  })

const seed = (id: Session.ID, options?: { readonly parentID?: Session.ID; readonly metadata?: Session.Info["metadata"] }) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    const now = Date.now()
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values({
        id,
        project_id: Project.ID.global,
        parent_id: options?.parentID ?? null,
        slug: id,
        directory: AbsolutePath.make("/project"),
        version: "test",
        metadata: options?.metadata ?? null,
        time_created: now,
        time_updated: now,
      })
      .run()
      .pipe(Effect.orDie)
  })

const deliverUser = (sessionID: Session.ID, text: string) =>
  Effect.gen(function* () {
    const inbox = yield* SessionInbox.Service
    const bus = yield* Bus.Service
    const id = SessionMessage.ID.create()
    yield* inbox.admit({ id, sessionID, item: { type: "user", payload: { text }, delivery: "steer" }, wake: false })
    yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: id })
    return id
  })

const failure = new AIError({ reason: new AIError.InvalidRequest({ message: "provider rejected" }) })

describe("Session.retry", () => {
  it.effect("rejects unknown, closed, non-failed, empty, and reverted sessions", () =>
    Effect.gen(function* () {
      const layer = yield* makeHarness(() => Effect.void)
      yield* Effect.gen(function* () {
        const sessions = yield* Session.Service
        const bus = yield* Bus.Service

        const missing = yield* sessions.retry(Session.ID.make("ses_missing")).pipe(Effect.flip)
        expect(missing._tag).toBe("Session.NotFoundError")

        const fresh = Session.ID.make("ses_fresh")
        yield* seed(fresh)
        expect(yield* sessions.retry(fresh).pipe(Effect.flip)).toMatchObject({
          _tag: "Session.RetryConflictError",
          reason: "not-failed",
        })

        // Failed with no delivered user message cannot be retried.
        yield* bus.publish(SessionEvent.Execution.Failed, {
          sessionID: fresh,
          error: { type: "provider.invalid-request", message: "boom" },
        })
        expect(yield* sessions.retry(fresh).pipe(Effect.flip)).toMatchObject({
          _tag: "Session.RetryConflictError",
          reason: "empty",
        })

        const userID = yield* deliverUser(fresh, "hello")

        // Succeeded and interrupted outcomes are excluded.
        yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID: fresh })
        expect(yield* sessions.retry(fresh).pipe(Effect.flip)).toMatchObject({
          _tag: "Session.RetryConflictError",
          reason: "not-failed",
        })
        yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID: fresh, reason: "user" })
        expect(yield* sessions.retry(fresh).pipe(Effect.flip)).toMatchObject({
          _tag: "Session.RetryConflictError",
          reason: "not-failed",
        })

        // Staged revert blocks retrying a failed turn.
        yield* bus.publish(SessionEvent.Execution.Failed, {
          sessionID: fresh,
          error: { type: "provider.invalid-request", message: "boom" },
        })
        yield* bus.publish(SessionEvent.RevertEvent.Staged, {
          sessionID: fresh,
          revert: { messageID: userID, files: [] },
        })
        expect(yield* sessions.retry(fresh).pipe(Effect.flip)).toMatchObject({
          _tag: "Session.RetryConflictError",
          reason: "reverted",
        })

        // Closed Code Mode worker is rejected with ClosedError.
        const closed = Session.ID.make("ses_closed")
        yield* seed(closed, { metadata: CodeModeAgents.closedMetadata(closed, undefined) })
        yield* deliverUser(closed, "work")
        yield* bus.publish(SessionEvent.Execution.Failed, {
          sessionID: closed,
          error: { type: "provider.invalid-request", message: "boom" },
        })
        expect((yield* sessions.retry(closed).pipe(Effect.flip))._tag).toBe("Session.ClosedError")
      }).pipe(Effect.provide(layer))
    }),
  )

  it.effect("starts a continued drain non-blocking, serializes concurrent retries, and handles fail/interrupt/succeed", () =>
    Effect.gen(function* () {
      const positions: Array<SessionRunner.Position | undefined> = []
      const entered = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const secondEntered = yield* Deferred.make<void>()
      const secondRelease = yield* Deferred.make<void>()
      let attempt = 0
      const layer = yield* makeHarness((input) =>
        Effect.gen(function* () {
          attempt++
          positions.push(input.at)
          if (attempt === 1) {
            yield* Deferred.succeed(entered, undefined)
            yield* Deferred.await(release)
            return yield* failure
          }
          if (attempt === 2) {
            yield* Deferred.succeed(secondEntered, undefined)
            yield* Deferred.await(secondRelease)
            return
          }
        }),
      )
      yield* Effect.gen(function* () {
        const sessions = yield* Session.Service
        const bus = yield* Bus.Service
        const db = (yield* Database.Service).db
        const id = Session.ID.make("ses_retry_lifecycle")
        yield* seed(id)
        yield* deliverUser(id, "do work")
        yield* bus.publish(SessionEvent.Execution.Failed, {
          sessionID: id,
          error: { type: "provider.transport", message: "ECONNRESET" },
        })

        // Two concurrent retries: exactly one starts, the other fails with BusyError.
        const results = yield* Effect.all(
          [sessions.retry(id).pipe(Effect.exit), sessions.retry(id).pipe(Effect.exit)],
          { concurrency: "unbounded" },
        )
        expect(results.filter(Exit.isSuccess)).toHaveLength(1)
        const rejected = results.find(Exit.isFailure)
        expect(rejected && Exit.isFailure(rejected)).toBe(true)
        if (rejected && Exit.isFailure(rejected)) {
          expect(rejected.cause.reasons.some((r) => r._tag === "Fail" && r.error._tag === "Session.BusyError")).toBe(true)
        }

        // Non-blocking: retry returned while the drain is still waiting, and the write-ahead claim is set.
        yield* Deferred.await(entered)
        const claimed = yield* db
          .select({ suspended: SessionTable.time_suspended })
          .from(SessionTable)
          .where(eq(SessionTable.id, id))
          .get()
          .pipe(Effect.orDie)
        expect(claimed?.suspended).not.toBeNull()
        expect((yield* sessions.retry(id).pipe(Effect.flip))._tag).toBe("Session.BusyError")

        // First retry fails: claim is released, outcome stays failed, so another retry is allowed.
        yield* Deferred.succeed(release, undefined)
        yield* sessions.wait(id)
        expect((yield* sessions.get(id)).outcome).toBe("failed")
        const released = yield* db
          .select({ suspended: SessionTable.time_suspended, attempts: SessionTable.resume_attempts })
          .from(SessionTable)
          .where(eq(SessionTable.id, id))
          .get()
          .pipe(Effect.orDie)
        expect(released).toEqual({ suspended: null, attempts: 0 })

        // Second retry is interrupted by the user: outcome becomes interrupted, blocking further retry.
        yield* sessions.retry(id)
        yield* Deferred.await(secondEntered)
        expect(yield* sessions.interrupt(id)).toBe(true)
        yield* sessions.wait(id)
        expect((yield* sessions.get(id)).outcome).toBe("interrupted")
        expect(yield* sessions.retry(id).pipe(Effect.flip)).toMatchObject({
          _tag: "Session.RetryConflictError",
          reason: "not-failed",
        })

        expect(positions).toEqual([
          { _tag: "Continue", step: 1 },
          { _tag: "Continue", step: 1 },
        ])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.effect("delivers a completion report to the parent when a failed child session is retried and succeeds", () =>
    Effect.gen(function* () {
      const parent = Session.ID.make("ses_retry_parent")
      const child = Session.ID.make("ses_retry_child")
      let busRef: Bus.Interface | undefined
      const layer = yield* makeHarness((input) =>
        Effect.gen(function* () {
          if (input.sessionID === parent) return
          const assistantMessageID = SessionMessage.ID.create()
          yield* busRef!.publish(SessionEvent.Step.Started, {
            sessionID: child,
            assistantMessageID,
            agent: Agent.ID.make("build"),
            model: { id: Model.ID.make("model"), providerID: Provider.ID.make("test") },
            started: 1,
          })
          yield* busRef!.publish(SessionEvent.Text.Started, {
            sessionID: child,
            assistantMessageID,
            ordinal: 0,
          })
          yield* busRef!.publish(SessionEvent.Text.Ended, {
            sessionID: child,
            assistantMessageID,
            ordinal: 0,
            text: "Child recovered",
          })
          yield* busRef!.publish(SessionEvent.Step.Ended, {
            sessionID: child,
            assistantMessageID,
            finish: "stop",
            cost: Money.USD.zero,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          })
        }),
      )
      yield* Effect.gen(function* () {
        const sessions = yield* Session.Service
        busRef = yield* Bus.Service
        yield* seed(parent)
        yield* seed(child, { parentID: parent })
        yield* deliverUser(child, "investigate")
        yield* busRef.publish(SessionEvent.Execution.Failed, {
          sessionID: child,
          error: { type: "provider.transport", message: "offline" },
        })

        yield* sessions.retry(child)
        yield* sessions.wait(child)
        expect((yield* sessions.get(child)).outcome).toBe("succeeded")

        const parentInbox = yield* sessions.inbox(parent)
        expect(parentInbox.some((item) => item.type === "synthetic" && item.payload.text.includes("Child recovered"))).toBe(
          true,
        )
        yield* sessions.wait(parent)
      }).pipe(Effect.provide(layer))
    }),
  )
})
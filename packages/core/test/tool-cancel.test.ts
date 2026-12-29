import { describe, expect } from "bun:test"
import { DateTime, Effect } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { Session } from "@opencode/core/session"
import { SessionErrors } from "@opencode/core/session/error"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { CancelTool } from "@opencode/core/tool/plugin/cancel"
import { LayerNode } from "@opencode/util/effect/layer-node"
import type { Context as PluginContext } from "@opencode/plugin/effect/plugin"
import { host } from "./plugin/host"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, Job.node])))

type SessionID = SessionSchema.ID
const sessionID = (value: string) => SessionSchema.ID.make(value)
const parent = sessionID("ses_cancel_parent")
const child = sessionID("ses_cancel_child")
const grandchild = sessionID("ses_cancel_grandchild")

const other = sessionID("ses_cancel_other")
const otherChild = sessionID("ses_cancel_other_child")
const automationChild = sessionID("ses_aut_cancel_child")
const workerChild = sessionID("ses_cancel_worker")

const info = (id: SessionID, parentID?: SessionID, metadata: Record<string, unknown> = {}) =>
  ({
    id,
    parentID,
    title: id,
    agent: undefined,
    metadata,
  }) as unknown as SessionSchema.Info

const synthetic = (sessionID: SessionID, metadata: Record<string, unknown>): SessionInbox.Info => ({
  id: SessionMessage.ID.create(),
  sessionID,
  type: "synthetic",
  payload: { text: "<background-result />", metadata },
  delivery: "steer",
  time: { created: DateTime.makeUnsafe(0) },
})

const makeSessions = (pending: Map<SessionID, SessionInbox.Info[]>, extra: ReadonlyArray<SessionSchema.Info> = []) => {
  const sessions = new Map<SessionID, SessionSchema.Info>([
    [parent, info(parent)],
    [child, info(child, parent)],
    [grandchild, info(grandchild, child)],
    ...extra.map((session) => [session.id, session] as const),
  ])
  const cancelled: Array<{ sessionID: SessionID; inboxID: SessionMessage.ID }> = []
  const service = {
    get: (id: SessionID) => {
      const value = sessions.get(id)
      return value ? Effect.succeed(value) : Effect.fail(new SessionErrors.NotFoundError({ sessionID: id }))
    },
    list: (input?: { readonly parentID?: SessionID | null }) =>
      Effect.succeed({
        data: [...sessions.values()].filter((session) => session.parentID === (input?.parentID ?? null)),
      }),
    inbox: (id: SessionID) => Effect.succeed(pending.get(id) ?? []),
    cancelInbox: (input: { readonly sessionID: SessionID; readonly inboxID: SessionMessage.ID }) =>
      Effect.sync(() => {
        cancelled.push(input)
        const items = pending.get(input.sessionID) ?? []
        pending.set(
          input.sessionID,
          items.filter((item) => item.id !== input.inboxID),
        )
      }),
    interrupt: () => Effect.succeed(false),
    wait: () => Effect.void,
    active: Effect.succeed(new Set<SessionID>()),
  }
  return { service: service as unknown as Session.Interface, cancelled }
}

const register = (captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } }) =>
  Effect.gen(function* () {
    const context = host({
      tool: {
        transform: ((callback: (editor: { add: (tool: unknown) => void }) => void) =>
          Effect.sync(() => {
            callback({ add: (tool) => void (captured.tool = tool as never) })
            return { dispose: Effect.void }
          })) as unknown as PluginContext["tool"]["transform"],
        reload: () => Effect.void,
        list: () => Effect.succeed([]),
        hook: () => Effect.die("unused tool.hook"),
      },
    })
    yield* CancelTool.Plugin.effect(context as PluginContext)
  })

const runCancel = (
  captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } },
  sessions: Session.Interface,
  ids: ReadonlyArray<string>,
) =>
  Effect.gen(function* () {
    const jobs = yield* Job.Service
    yield* register(captured).pipe(
      Effect.provideService(Job.Service, jobs),
      Effect.provideService(Session.Service, sessions),
      Effect.provide(Flag.testLayer([], { overrides: "full_codemode" })),
    )
    if (!captured.tool) return yield* Effect.die("cancel tool was not registered")
    const result = (yield* captured.tool.execute({ ids: [...ids] }, { sessionID: parent })) as { output: string }
    return result.output
  })

describe("CancelTool", () => {
  it.effect("cancels an idle held subagent through stopTree even without active execution", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const { service } = makeSessions(new Map())
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Held child",
        },
        background: true,
        held: true,
        run: jobs.awaitHeld(child).pipe(Effect.as("")),
      })
      const captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } } = {}
      const output = yield* runCancel(captured, service, [child])
      expect(output).toContain(`Cancelled ${child}`)
      expect(yield* jobs.get(child)).toBeUndefined()
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.effect("cancels a reported subagent that still owns a persistent shell", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const { service } = makeSessions(new Map())
      const shell = yield* jobs.start({
        id: "sh_cancel_persistent",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: child,
          shellID: "sh_cancel_persistent",
          command: "serve",
          persistent: true,
        },
        background: true,
        run: Effect.never,
      })
      const captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } } = {}
      const output = yield* runCancel(captured, service, [child])
      expect(output).toContain(`Cancelled ${child}`)
      expect(yield* jobs.get(shell.id)).toBeUndefined()
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.effect("treats a pending notice in a grandchild subtree as busy and stops the tree", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const pending = new Map<SessionID, SessionInbox.Info[]>([
        [
          grandchild,
          [
            {
              id: SessionMessage.ID.create(),
              sessionID: grandchild,
              type: "user",
              payload: { text: "pending notice" },
              delivery: "queue",
              time: { created: DateTime.makeUnsafe(0) },
            },
          ],
        ],
      ])
      const { service, cancelled } = makeSessions(pending)
      const captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } } = {}
      const output = yield* runCancel(captured, service, [child])
      expect(output).toContain(`Cancelled ${child}`)
      expect(cancelled.map((item) => item.sessionID)).toContain(grandchild)
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.effect("reports non-subagent jobs as finished while settled or pending in the caller inbox", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const completed = yield* jobs.start({
        id: "cm_cancel_done",
        type: "codemode",
        recovery: { kind: "codemode", sessionID: parent, jobID: "cm_cancel_done" },
        background: true,
        run: Effect.succeed("ok"),
      })
      const failed = yield* jobs.start({
        id: "img_cancel_failed",
        type: "generate_image",
        recovery: { kind: "image", sessionID: parent, path: "/tmp/out.png", model: "test/model" },
        background: true,
        run: Effect.fail(new Error("boom")),
      })
      const otherDone = yield* jobs.start({
        id: "cm_cancel_other_done",
        type: "codemode",
        recovery: { kind: "codemode", sessionID: other, jobID: "cm_cancel_other_done" },
        background: true,
        run: Effect.succeed("ok"),
      })
      yield* jobs.wait({ id: completed.id })
      yield* jobs.wait({ id: failed.id })
      yield* jobs.wait({ id: otherDone.id })

      const pending = new Map<SessionID, SessionInbox.Info[]>([
        [
          parent,
          [
            synthetic(parent, { source: "codemode", jobID: "cm_inbox", state: "completed" }),
            synthetic(parent, { source: "shell", jobID: "sh_inbox", shellID: "sh_inbox", state: "completed" }),
            synthetic(parent, { source: "generate_image", jobID: "img_inbox", state: "error" }),
            synthetic(parent, { source: "generate_video", jobID: "vid_inbox", state: "cancelled" }),
            synthetic(parent, { source: "shell", shellID: "sh_user_only", state: "completed" }),
          ],
        ],
        [other, [synthetic(other, { source: "codemode", jobID: "cm_other_inbox", state: "completed" })]],
      ])
      const { service } = makeSessions(pending, [info(other)])
      const output = yield* runCancel({}, service, [
        completed.id,
        failed.id,
        "cm_inbox",
        "sh_inbox",
        "img_inbox",
        "vid_inbox",
        "sh_user_only",
        otherDone.id,
        "cm_other_inbox",
      ])
      expect(output.split("\n")).toEqual([
        "cm_cancel_done had already finished.",
        "img_cancel_failed had already finished.",
        "cm_inbox had already finished.",
        "sh_inbox had already finished.",
        "img_inbox had already finished.",
        "vid_inbox had already finished.",
        "No running background work with id sh_user_only.",
        "No running background work with id cm_cancel_other_done.",
        "No running background work with id cm_other_inbox.",
      ])

      // Once acknowledged and delivered out of the inbox, the job reads as missing again.
      if (completed.notificationID) yield* jobs.completeBackground(completed.notificationID)
      if (failed.notificationID) yield* jobs.completeBackground(failed.notificationID)
      if (otherDone.notificationID) yield* jobs.completeBackground(otherDone.notificationID)
      pending.set(parent, [])
      const after = yield* runCancel({}, service, [completed.id, "cm_inbox"])
      expect(after.split("\n")).toEqual([
        "No running background work with id cm_cancel_done.",
        "No running background work with id cm_inbox.",
      ])
    }),
  )

  it.effect("does not report a quietly cancelled or non-quietly cancelled outbox job as finished", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const { service } = makeSessions(new Map())
      const quiet = yield* jobs.start({
        id: "cm_cancel_quiet",
        type: "codemode",
        recovery: { kind: "codemode", sessionID: parent, jobID: "cm_cancel_quiet" },
        background: true,
        run: Effect.never,
      })
      const first = yield* runCancel({}, service, [quiet.id])
      const second = yield* runCancel({}, service, [quiet.id])
      expect(first).toBe("Cancelled cm_cancel_quiet.")
      expect(second).toBe("No running background work with id cm_cancel_quiet.")

      const cancelled = yield* jobs.start({
        id: "cm_cancel_row",
        type: "codemode",
        recovery: { kind: "codemode", sessionID: parent, jobID: "cm_cancel_row" },
        background: true,
        run: Effect.never,
      })
      yield* jobs.cancel(cancelled.id)
      expect(yield* runCancel({}, service, [cancelled.id])).toBe("No running background work with id cm_cancel_row.")
      if (cancelled.notificationID) yield* jobs.completeBackground(cancelled.notificationID)
    }),
  )

  it.effect("distinguishes an idle direct child subagent from pending reports and missing ids", () =>
    Effect.gen(function* () {
      const pending = new Map<SessionID, SessionInbox.Info[]>()
      const { service } = makeSessions(pending, [
        info(other),
        info(otherChild, other),
        info(automationChild, parent),
        info(workerChild, parent, {
          [CodeModeAgents.METADATA_KEY]: { childID: workerChild, structured: false, kind: "worker" },
        }),
      ])
      const output = yield* runCancel({}, service, [
        child,
        "not_a_session",
        "ses_cancel_missing",
        otherChild,
        grandchild,
        automationChild,
        workerChild,
      ])
      expect(output.split("\n")).toEqual([
        `${child} is already idle.`,
        "No running background work with id not_a_session.",
        "No running background work with id ses_cancel_missing.",
        `No running background work with id ${otherChild}.`,
        `No running background work with id ${grandchild}.`,
        `No running background work with id ${automationChild}.`,
        `No running background work with id ${workerChild}.`,
      ])

      pending.set(parent, [synthetic(parent, { source: "subagent", childID: child, state: "completed" })])
      expect(yield* runCancel({}, service, [child])).toBe(`${child} had already finished.`)
    }),
  )
})

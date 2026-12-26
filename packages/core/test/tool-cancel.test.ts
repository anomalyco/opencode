import { describe, expect } from "bun:test"
import { DateTime, Effect } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { Session } from "@opencode/core/session"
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

const info = (id: SessionID, parentID?: SessionID) =>
  ({
    id,
    parentID,
    title: id,
    agent: undefined,
    metadata: {},
  }) as unknown as SessionSchema.Info

const makeSessions = (pending: Map<SessionID, SessionInbox.Info[]>) => {
  const sessions = new Map<SessionID, SessionSchema.Info>([
    [parent, info(parent)],
    [child, info(child, parent)],
    [grandchild, info(grandchild, child)],
  ])
  const cancelled: Array<{ sessionID: SessionID; inboxID: SessionMessage.ID }> = []
  const service = {
    get: (id: SessionID) => {
      const value = sessions.get(id)
      return value ? Effect.succeed(value) : Effect.succeed(undefined)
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
  it.effect("reports a settled background job of the caller as already finished", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const { service } = makeSessions(new Map())
      const shell = yield* jobs.start({
        id: "sh_cancel_settled",
        type: "shell",
        recovery: { kind: "shell", sessionID: parent, shellID: "sh_cancel_settled", command: "true" },
        background: true,
        run: Effect.succeed("done"),
      })
      yield* jobs.wait({ id: shell.id })
      const captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } } = {}
      const output = yield* runCancel(captured, service, [shell.id])
      expect(output).toBe(`${shell.id} had already finished.`)
    }),
  )

  it.effect("reports a job whose result waits in the caller's inbox as already finished", () =>
    Effect.gen(function* () {
      const pending = new Map<SessionID, SessionInbox.Info[]>([
        [
          parent,
          [
            {
              id: SessionMessage.ID.create(),
              sessionID: parent,
              type: "synthetic",
              payload: { text: "<background-result>", metadata: { jobID: "cm_cancel_inboxed" } },
              delivery: "queue",
              time: { created: DateTime.makeUnsafe(0) },
            } as unknown as SessionInbox.Info,
          ],
        ],
      ])
      const { service } = makeSessions(pending)
      const captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } } = {}
      const output = yield* runCancel(captured, service, ["cm_cancel_inboxed"])
      expect(output).toBe("cm_cancel_inboxed had already finished.")
    }),
  )

  it.effect("reports an idle direct child subagent as already idle and an unknown id as missing", () =>
    Effect.gen(function* () {
      const { service } = makeSessions(new Map())
      const captured: { tool?: { execute: (input: unknown, context: unknown) => Effect.Effect<unknown> } } = {}
      const output = yield* runCancel(captured, service, [grandchild, child, "sh_cancel_unknown"])
      expect(output).toBe(
        [
          `No running background work with id ${grandchild}.`,
          `${child} is already idle.`,
          "No running background work with id sh_cancel_unknown.",
        ].join("\n"),
      )
    }),
  )
})

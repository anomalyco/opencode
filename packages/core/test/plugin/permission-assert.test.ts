import { expect } from "bun:test"
import { Permission } from "@opencode/core/permission"
import { Agent } from "@opencode/core/agent"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { Tool } from "@opencode/core/tool"
import type { PermissionDomain } from "@opencode/plugin/promise/permission"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/core/session/message"
import { Cause, Deferred, Effect, Exit, Fiber, Layer, Option } from "effect"
import { testEffect } from "../lib/effect"
import { makePluginTestLayer } from "./fixture"

const asserted: Permission.AssertInput[] = []
const pending = Effect.runSync(Deferred.make<void>())
const started = Effect.runSync(Deferred.make<void>())
let cancelled = false
const syncStarted = Effect.runSync(Deferred.make<void>())
let syncCancelled = false

// Answers by action so each test can pick the outcome the real service would produce.
const permission = Layer.succeed(
  Permission.Service,
  Permission.Service.of({
    close: Effect.void,
    ask: (input) => Effect.succeed({ id: input.id ?? Permission.ID.create(), effect: "ask" }),
    assert: (input) => {
      asserted.push(input)
      if (input.action === "sync-throw")
        return Deferred.succeed(syncStarted, undefined).pipe(
          Effect.andThen(Effect.never),
          Effect.onInterrupt(() =>
            Effect.sync(() => {
              syncCancelled = true
            }),
          ),
        )
      if (input.action === "pending")
        return Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(pending)),
          Effect.onInterrupt(() =>
            Effect.sync(() => {
              cancelled = true
            }),
          ),
        )
      if (input.action === "blocked")
        return Effect.fail(new Permission.BlockedError({ rules: [], permission: "blocked", resources: ["*"] }))
      if (input.action === "corrected") return Effect.fail(new Permission.CorrectedError({ feedback: "Use staging" }))
      if (input.action === "declined") return Effect.die(new Permission.DeclinedError())
      return Effect.void
    },
    assertNotDenied: () => Effect.void,
    allows: () => Effect.succeed(false),
    reply: () => Effect.void,
    get: () => Effect.succeed(undefined),
    forSession: () => Effect.succeed([]),
    list: () => Effect.succeed([]),
    nested: () => Effect.void,
  }),
)

const it = testEffect(makePluginTestLayer(permission))
const sessionID = Session.ID.make("ses_plugin_permission")

it.live("cancels a pending permission when a Promise tool throws synchronously", () =>
  Effect.gen(function* () {
    yield* PluginPromise.fromPromise({
      id: "promise-permission-sync-throw",
      async setup(context) {
        await context.tool.transform((editor) =>
          editor.add({
            name: "permission-sync-throw",
            description: "Throw after requesting permission",
            input: { type: "object", properties: {}, additionalProperties: false },
            options: { codemode: false },
            execute() {
              void context.permission.assert({ sessionID, action: "sync-throw", resources: ["prod"] }).catch(() => {})
              throw new Error("synchronous failure")
            },
          }),
        )
      },
    }).effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
    const tools = yield* Tool.Service
    const snapshot = yield* tools.snapshot()
    yield* snapshot.execute({
      sessionID,
      agent: Agent.defaultID,
      messageID: SessionMessage.ID.make("msg_permission_sync_throw"),
      call: { type: "tool-call", id: "call_permission_sync_throw", name: "permission-sync-throw", input: {} },
    }).pipe(Effect.exit)
    yield* Deferred.await(syncStarted)
    yield* Effect.promise(() => new Promise<void>((resolve) => setImmediate(resolve)))
    expect(syncCancelled).toBe(true)
  }),
)

it.live("cancels a Promise tool's pending permission before late approval can resume it", () =>
  Effect.gen(function* () {
    let marker = false
    yield* PluginPromise.fromPromise({
      id: "promise-permission-cancel",
      async setup(context) {
        await context.tool.transform((editor) =>
          editor.add({
            name: "permission-marker",
            description: "Wait for permission",
            input: { type: "object", properties: {}, additionalProperties: false },
            options: { codemode: false },
            async execute() {
              await context.permission.assert({ sessionID, action: "pending", resources: ["prod"] })
              marker = true
              return { content: "done" }
            },
          }),
        )
      },
    }).effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
    const tools = yield* Tool.Service
    const snapshot = yield* tools.snapshot()
    let optedIn = false
    const fiber = yield* snapshot
      .execute({
        cancel: Effect.sync(() => { optedIn = true }).pipe(Effect.andThen(Effect.never)),
        sessionID,
        agent: Agent.defaultID,
        messageID: SessionMessage.ID.make("msg_permission_cancel"),
        call: { type: "tool-call", id: "call_permission_cancel", name: "permission-marker", input: {} },
      })
      .pipe(Effect.forkChild({ startImmediately: true }))
    yield* Deferred.await(started)
    expect(optedIn).toBe(false)
    yield* Fiber.interrupt(fiber)
    expect(cancelled).toBe(true)
    yield* Deferred.succeed(pending, undefined)
    yield* Effect.promise(() => new Promise<void>((resolve) => setImmediate(resolve)))
    expect(marker).toBe(false)
  }),
)

it.live("Effect plugins assert permissions and receive outcomes as tool errors", () =>
  Effect.gen(function* () {
    const host = yield* PluginHost.make(yield* Plugin.Service, "test")
    const assert = (action: string) =>
      host.permission.assert({ sessionID, action, resources: ["prod"], save: ["*"] }).pipe(Effect.exit)

    asserted.length = 0
    expect(Exit.isSuccess(yield* assert("deploy"))).toBe(true)
    expect(asserted).toEqual([{ sessionID, action: "deploy", resources: ["prod"], save: ["*"] }])

    const blocked = Option.getOrUndefined(Exit.findErrorOption(yield* assert("blocked")))
    expect(blocked).toBeInstanceOf(Tool.Error)
    expect(blocked).toMatchObject({ message: "Permission denied: blocked" })
    expect(blocked?.error).toBeInstanceOf(Permission.BlockedError)

    const corrected = Option.getOrUndefined(Exit.findErrorOption(yield* assert("corrected")))
    expect(corrected).toMatchObject({ message: "Use staging" })
    expect(corrected?.error).toBeInstanceOf(Permission.CorrectedError)

    const declined = yield* assert("declined")
    expect(
      Exit.isFailure(declined) &&
        declined.cause.reasons.some(
          (reason) => Cause.isDieReason(reason) && reason.defect instanceof Permission.DeclinedError,
        ),
    ).toBe(true)
  }),
)

it.live("Promise plugins assert permissions with plain input", () =>
  Effect.gen(function* () {
    let assertPermission: PermissionDomain["assert"] = () => Promise.reject(new Error("Plugin did not start"))
    yield* PluginPromise.fromPromise({
      id: "promise-permission",
      async setup(context) {
        assertPermission = context.permission.assert
      },
    }).effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
    const assert = (action: string) =>
      Effect.promise(() =>
        assertPermission({ sessionID: "ses_plugin_permission", action, resources: ["prod"] }).then(
          () => undefined,
          (error: unknown) => error,
        ),
      )

    asserted.length = 0
    expect(yield* assert("deploy")).toBeUndefined()
    expect(asserted).toEqual([{ sessionID, action: "deploy", resources: ["prod"] }])
    expect(yield* assert("corrected")).toMatchObject({ _tag: "Tool.Error", message: "Use staging" })
    expect(yield* assert("declined")).toBeInstanceOf(Permission.DeclinedError)
  }),
)

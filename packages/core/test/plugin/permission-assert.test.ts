import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { Session } from "@opencode/core/session"
import { SessionSchema } from "@opencode/core/session/schema"
import { Tool } from "@opencode/core/tool"
import type { PermissionDomain } from "@opencode/plugin/promise/permission"
import { SessionMessage } from "@opencode/schema/session-message"
import { Cause, Deferred, Effect, Exit, Fiber, Layer, Option } from "effect"
import { testEffect } from "../lib/effect"
import { makePluginTestLayer } from "./fixture"

const asserted: Permission.AssertInput[] = []

// Answers by action so each test can pick the outcome the real service would produce.
const permission = Layer.succeed(
  Permission.Service,
  Permission.Service.of({
    close: Effect.void,
    ask: (input) => Effect.succeed({ id: input.id ?? Permission.ID.create(), effect: "ask" }),
    assert: (input) => {
      asserted.push(input)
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
const sessionID = SessionSchema.ID.make("ses_plugin_permission")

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

const real = testEffect(makePluginTestLayer(null))

const registerReadTool = Effect.fn(function* (settled?: Deferred.Deferred<void>) {
  const plugins = yield* Plugin.Service
  yield* PluginPromise.fromPromise({
    id: "promise-permission-tool",
    async setup(context) {
      await context.permission.hook("evaluate", async (event) => {
        if (event.action === "read" && event.resources.some((resource) => resource.endsWith("secret.txt"))) {
          event.effect = "ask"
        }
      })
      await context.tool.transform((editor) => {
        editor.add({
          name: "read_secret",
          description: "Read a file after asserting read permission",
          input: {
            type: "object",
            properties: { path: { type: "string" } },
            required: ["path"],
            additionalProperties: false,
          },
          options: { codemode: false },
          execute: async (input, call) => {
            const target = (input as { path: string }).path
            try {
              await context.permission.assert({
                sessionID: call.sessionID,
                agent: call.agent,
                action: "read",
                resources: [target],
              })
            } finally {
              if (settled) Effect.runSync(Deferred.succeed(settled, undefined))
            }
            return { content: `read:${target}` }
          },
        })
      })
    },
  }).effect(yield* PluginHost.make(plugins, "test"))
})

describe("Promise tool permission.assert", () => {
  real.live("applies Permission.Unattended rules instead of opening an interactive ask", () =>
    Effect.gen(function* () {
      const permissions = yield* Permission.Service
      const sessions = yield* Session.Service
      const tools = yield* Tool.Service
      const location = yield* Location.Service
      yield* registerReadTool()
      const session = yield* sessions.create({
        location: Location.Ref.make({ directory: location.directory, workspaceID: location.workspaceID }),
        permissions: [{ action: "*", resource: "*", effect: "allow" }],
      })
      const snapshot = yield* tools.snapshot()
      const call = () =>
        snapshot.execute({
          sessionID: session.id,
          agent: Agent.defaultID,
          messageID: SessionMessage.ID.create(),
          call: { type: "tool-call", id: "call_unattended", name: "read_secret", input: { path: "secret.txt" } },
        })

      const denied = yield* call().pipe(Effect.provideService(Permission.Unattended, []), Effect.exit)
      const error = Option.getOrUndefined(Exit.findErrorOption(denied))
      expect(error).toBeInstanceOf(Tool.Error)
      expect(error?.message).toBe("Permission read needs approval, and nobody is present to give it")
      expect(yield* permissions.forSession(session.id)).toEqual([])

      const allowed = yield* call().pipe(
        Effect.provideService(Permission.Unattended, [{ action: "read", resource: "*", effect: "allow" }]),
      )
      expect(allowed.content).toEqual([{ type: "text", text: "read:secret.txt" }])
      expect(yield* permissions.forSession(session.id)).toEqual([])
    }),
  )

  real.live("cancels a pending interactive ask when the tool fiber is interrupted", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const permissions = yield* Permission.Service
      const sessions = yield* Session.Service
      const tools = yield* Tool.Service
      const location = yield* Location.Service
      const settled = yield* Deferred.make<void>()
      yield* registerReadTool(settled)
      const session = yield* sessions.create({
        location: Location.Ref.make({ directory: location.directory, workspaceID: location.workspaceID }),
        permissions: [{ action: "*", resource: "*", effect: "allow" }],
      })
      const asked = yield* Deferred.make<void>()
      yield* bus.listen((event) =>
        event.type === Permission.Event.Asked.type ? Deferred.succeed(asked, undefined).pipe(Effect.asVoid) : Effect.void,
      )
      const snapshot = yield* tools.snapshot()
      const fiber = yield* snapshot
        .execute({
          sessionID: session.id,
          agent: Agent.defaultID,
          messageID: SessionMessage.ID.create(),
          call: { type: "tool-call", id: "call_interrupt", name: "read_secret", input: { path: "secret.txt" } },
        })
        .pipe(Effect.forkChild({ startImmediately: true }))

      yield* Deferred.await(asked)
      expect((yield* permissions.forSession(session.id)).length).toBe(1)

      yield* Fiber.interrupt(fiber)
      yield* Deferred.await(settled)
      expect(yield* permissions.forSession(session.id)).toEqual([])
    }),
  )
})

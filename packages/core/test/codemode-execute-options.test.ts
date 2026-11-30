import { describe, expect } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { Agent } from "@opencode/core/agent"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Database } from "@opencode/core/database/database"
import { Location } from "@opencode/core/location"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import type { Permission } from "@opencode/core/permission"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { Tool } from "@opencode/core/tool"
import { ToolOutput } from "@opencode/core/tool-output"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, DateTime, Deferred, Effect, Fiber, Layer, Schema, Scope } from "effect"
import { TestClock } from "effect/testing"
import { testEffect } from "./lib/effect"
import { executeTool, noToolCalls } from "./lib/tool"

const flags = Flag.testLayer([], { overrides: "full_codemode" })

// Tool.node is built with the same Flag service, so its snapshots see full_codemode and the test body can use it.
const it = testEffect(
  Layer.mergeAll(
    AppNodeBuilder.build(LayerNode.group([Job.node, Database.node, Global.node, Tool.node, PluginHooks.node]), [
      Flag.node.replace(flags),
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
    ]),
    flags,
    Layer.mock(ToolOutput.Service, { truncate: (result) => Effect.succeed(result) }),
  ),
)

const tool = (full: boolean) =>
  CodeModeTool.create(
    { tools: new Map(), namespaces: new Map() },
    () => Effect.die("unused"),
    {} as Permission.Interface,
    full ? (Context.empty() as never) : undefined,
  )

const context = (sessionID: string): Tool.Context => ({
  sessionID: Session.ID.make(sessionID),
  agent: Agent.ID.make("build"),
  messageID: "msg_test" as never,
  id: Tool.CallID.make("call_test"),
  progress: () => Effect.void,
  tool: noToolCalls,
})

const script = (ms: number) => () =>
  Effect.sleep(ms).pipe(
    Effect.as<Tool.NormalizedResult>({ content: [{ type: "text", text: "done" }], output: "done", metadata: {} }),
  )

const harness = Effect.gen(function* () {
  const jobs = yield* Job.Service
  const notices: Array<{ text: string; metadata?: Record<string, unknown> }> = []
  const notified = yield* Deferred.make<void>()
  const blocking = yield* Deferred.make<void>()
  const run = yield* CodeModeJob.make(
    // Resolves once the call starts its blocking wait, whose timeout is forked in the same step.
    { ...jobs, block: (input) => Deferred.succeed(blocking, undefined).pipe(Effect.andThen(jobs.block(input))) },
    (input) =>
      Effect.sync(() => notices.push(input)).pipe(
        Effect.andThen(Deferred.succeed(notified, undefined)),
        Effect.as({
          type: "synthetic" as const,
          payload: { text: input.text, description: input.description, metadata: input.metadata },
          delivery: "queue" as const,
          id: input.id ?? SessionMessage.ID.create(),
          sessionID: input.sessionID,
          time: { created: DateTime.makeUnsafe(0) },
        }),
      ),
    yield* Scope.make(),
  )
  if (!run) throw new Error("no job runner")
  return { jobs, run, notices, notified, blocking, tools: yield* Tool.Service, hooks: yield* PluginHooks.Service }
})

describe("execute timeout and background", () => {
  it.effect("has only code without full_codemode", () =>
    Effect.sync(() => {
      expect(tool(false).input).toBe(CodeMode.Input)
      expect(Object.keys(tool(false).input.fields)).toEqual(["code"])
      expect(tool(false).description).not.toContain("background")
      expect(() =>
        Schema.decodeUnknownSync(tool(false).input, { onExcessProperty: "error" })({ code: "1", background: true }),
      ).toThrow()
    }),
  )

  it.effect("adds timeout and background with full_codemode", () =>
    Effect.sync(() => {
      expect(Object.keys(tool(true).input.fields)).toEqual(["code", "timeout", "background"])
      expect(Schema.decodeUnknownSync(CodeModeTool.FullInput)({ code: "1", timeout: 3000, background: true })).toEqual({
        code: "1",
        timeout: 3000,
        background: true,
      })
      expect(() => Schema.decodeUnknownSync(CodeModeTool.FullInput)({ code: "1", timeout: 0 })).toThrow()
      expect(() => Schema.decodeUnknownSync(CodeModeTool.FullInput)({ code: "1", timeout: 1.5 })).toThrow()
      expect(tool(true).description).toContain("do not poll")
    }),
  )

  it.effect("a foreground timeout moves the script to the background, where it finishes and notifies", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const fiber = yield* h.run(context("ses_fg"), script(600), { timeout: 150 }).pipe(Effect.forkChild)
      yield* Deferred.await(h.blocking)
      yield* TestClock.adjust("149 millis")
      expect(fiber.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust("1 millis")
      const result = yield* Fiber.join(fiber)
      expect(result.metadata?.jobID).toBeDefined()
      expect((yield* h.jobs.get(String(result.metadata?.jobID)))?.status).toBe("running")
      yield* TestClock.adjust("600 millis")
      yield* Deferred.await(h.notified)
      expect(h.notices[0]?.metadata).toMatchObject({ jobID: result.metadata?.jobID, state: "completed" })
      expect(h.notices[0]?.text).toContain("done")
    }),
  )

  it.live("a foreground script that finishes within its timeout returns its result", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const result = yield* h.run(context("ses_fast"), script(20), { timeout: 1000 })
      expect(result.metadata?.jobID).toBeUndefined()
      expect(result.content).toEqual([{ type: "text", text: "done" }])
    }),
  )

  it.live("a background script with a timeout returns at once and is not stopped", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const result = yield* h.run(context("ses_bg_timeout"), script(300), { background: true, timeout: 50 })
      expect((yield* h.jobs.get(String(result.metadata?.jobID)))?.status).toBe("running")
      yield* Deferred.await(h.notified)
      expect(h.notices[0]?.metadata).toMatchObject({ jobID: result.metadata?.jobID, state: "completed" })
      expect(h.notices[0]?.text).toContain("done")
    }),
  )
  const execute = (h: Effect.Success<typeof harness>, input: Record<string, unknown>) =>
    executeTool(
      h.tools,
      {
        sessionID: Session.ID.make("ses_bg_syntax"),
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.create(),
        call: { type: "tool-call", id: "call-execute", name: "execute", input },
      },
      { services: Context.empty() as never },
    )

  const executeBackground = (h: Effect.Success<typeof harness>, input: Record<string, unknown>) =>
    execute(h, input).pipe(Effect.provideService(CodeModeJob.Current, h.run))

  it.effect("a background script that cannot start fails on this call and starts no job", () =>
    Effect.gen(function* () {
      const h = yield* harness
      for (const code of [
        "const value: string = 1",
        "const value = 1 as const",
        "@decorator class Value {}",
        "return (",
        "   ",
      ]) {
        const foreground = yield* execute(h, { code })
        const result = yield* executeBackground(h, { code, background: true })
        expect(result.status).toBe("completed")
        expect(result.metadata).toMatchObject({ error: true, toolCalls: [] })
        expect(result.metadata?.jobID).toBeUndefined()
        expect(result.content).toEqual(foreground.content)
        expect(result.output).toEqual(foreground.output)
      }
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(h.notices).toEqual([])
    }),
  )

  it.effect("a background call with invalid input returns the same tool error and starts no job", () =>
    Effect.gen(function* () {
      const h = yield* harness
      for (const input of [
        { code: "return 1", timeout: -1, background: true },
        { background: true },
        { code: "return 1", background: "yes" },
      ]) {
        const foreground = yield* execute(h, input)
        const result = yield* executeBackground(h, input)
        expect(foreground.status).toBe("error")
        expect(result).toEqual(foreground)
      }
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(h.notices).toEqual([])
    }),
  )

  it.effect(
    "tool.execute.after fires with error on invalid input and completed with error metadata on syntax error",
    () =>
      Effect.gen(function* () {
        const h = yield* harness
        const events: Array<PluginHooks.Domains["tool"]["execute.after"]> = []
        const registration = yield* h.hooks.register("tool", "execute.after", (event) =>
          Effect.sync(() => {
            events.push(event)
          }),
        )
        yield* Effect.ensuring(
          Effect.gen(function* () {
            const invalid = yield* executeBackground(h, { code: "return 1", timeout: -1, background: true })
            expect(invalid.status).toBe("error")

            const syntax = yield* executeBackground(h, { code: "return (", background: true })
            expect(syntax.status).toBe("completed")

            expect(events).toHaveLength(2)
            expect(events[0]).toMatchObject({ tool: "execute", status: "error" })
            expect(events[1]).toMatchObject({
              tool: "execute",
              status: "completed",
              result: { metadata: { error: true, toolCalls: [] } },
            })
            expect(yield* h.jobs.pendingBackground).toEqual([])
          }),
          registration.dispose,
        )
      }),
  )

  it.live("a valid background script still detaches at once and notifies", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const afterEvents: Array<PluginHooks.Domains["tool"]["execute.after"]> = []
      const afterDone = yield* Deferred.make<void>()
      const registration = yield* h.hooks.register("tool", "execute.after", (event) =>
        Effect.sync(() => {
          if (event.tool === "execute") afterEvents.push(event)
        }).pipe(Effect.andThen(event.tool === "execute" ? Deferred.succeed(afterDone, undefined) : Effect.void)),
      )
      yield* Effect.ensuring(
        Effect.gen(function* () {
          const release = yield* Deferred.make<void>()
          yield* h.tools.transform((editor) =>
            editor.add({
              name: "hold",
              description: "Wait for release",
              input: Schema.Struct({}),
              execute: () => Deferred.await(release).pipe(Effect.as({ content: "done" })),
            }),
          )
          const result = yield* executeBackground(h, { code: "return await tools.hold({})", background: true })
          expect(result.status).toBe("completed")
          expect(result.metadata?.jobID).toBeDefined()
          expect((yield* h.jobs.get(String(result.metadata?.jobID)))?.status).toBe("running")
          // execute.after must fire when the background script finishes, not on the detach receipt.
          expect(afterEvents).toEqual([])
          yield* Deferred.succeed(release, undefined)
          yield* Deferred.await(h.notified)
          yield* Deferred.await(afterDone)
          expect(afterEvents).toHaveLength(1)
          expect(afterEvents[0]).toMatchObject({ tool: "execute", status: "completed" })
          expect(h.notices[0]?.metadata).toMatchObject({ jobID: result.metadata?.jobID, state: "completed" })
          expect(h.notices[0]?.text).toContain("done")
        }),
        registration.dispose,
      )
    }),
  )

  it.live("a foreground script's output is bounded once, for both its result and its job", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const truncated: Array<Tool.NormalizedResult> = []
      let finished: Job.Info | undefined
      const run = yield* CodeModeJob.make(
        {
          ...jobs,
          block: (input) =>
            jobs.block(input).pipe(Effect.tap((blocked) => Effect.sync(() => void (finished = blocked?.info)))),
        },
        () => Effect.die("no notice expected"),
        yield* Scope.make(),
      ).pipe(
        Effect.provideService(ToolOutput.Service, {
          truncate: (result: Tool.NormalizedResult) =>
            Effect.sync(() => {
              truncated.push(result)
              return {
                ...result,
                content: [{ type: "text" as const, text: "bounded" }],
                metadata: { ...result.metadata, truncated: true },
              }
            }),
        } as unknown as ToolOutput.Interface),
      )
      if (!run) throw new Error("no job runner")
      const result = yield* run(context("ses_bounded"), script(0))
      expect(truncated).toHaveLength(1)
      expect(result).toMatchObject({ content: [{ type: "text", text: "bounded" }], metadata: { truncated: true } })
      expect(finished?.output).toBe("bounded")
    }),
  )
})

import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import type { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { makeCancel } from "@opencode/core/session/runner/step"
import { Tool } from "@opencode/core/tool"
import { ToolOutput } from "@opencode/core/tool-output"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, DateTime, Deferred, Effect, Exit, Fiber, Layer, Option, Schema, Scope } from "effect"
import { TestClock } from "effect/testing"
import { testEffect } from "./lib/effect"
import { executeTool, noToolCalls } from "./lib/tool"

const flags = Flag.testLayer([], { overrides: "full_codemode" })

const it = testEffect(
  Layer.mergeAll(
    AppNodeBuilder.build(LayerNode.group([Job.node, Database.node, Global.node, Tool.node, ServerHandoff.node]), [
      Flag.node.replace(flags),
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
    ]),
    flags,
    Layer.mock(ToolOutput.Service, { truncate: (result) => Effect.succeed(result) }),
  ),
)

const tool = (full: boolean) =>
  CodeModeTool.create({
    inventory: { tools: new Map(), namespaces: new Map() },
    mode: { full, agents: false },
    executeTool: () => Effect.die("unused"),
    permission: {} as Permission.Interface,
    services: full ? (Context.empty() as never) : undefined,
  })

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

// Like the shell tool, ends on the call's `cancel` instead of being interrupted.
const stoppable = (ctx: Tool.Context) =>
  Effect.raceFirst(script(600)(), ctx.cancel!.pipe(Effect.andThen(Effect.fail(new Tool.Error({ message: "stopped" })))))

const harness = Effect.gen(function* () {
  const jobs = yield* Job.Service
  const notices: Array<{ text: string; metadata?: Record<string, unknown> }> = []
  const notified = yield* Deferred.make<void>()
  const blocking = yield* Deferred.make<void>()
  const run = yield* CodeModeJob.make(
    // Resolves once the call starts its blocking wait, whose timeout is forked in the same step.
    {
      ...jobs,
      block: (input) =>
        Effect.gen(function* () {
          // Starts the block before reporting it, so a test never cancels a job its call has not waited on yet.
          const waiting = yield* Effect.forkChild(jobs.block(input), { startImmediately: true })
          yield* Deferred.succeed(blocking, undefined)
          return yield* Fiber.join(waiting)
        }),
    },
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
  return { jobs, run, notices, notified, blocking }
})

describe("execute timeout and background", () => {
  it.effect("exposes timeout and background with and without full_codemode", () =>
    Effect.sync(() => {
      for (const full of [false, true]) {
        expect(tool(full).input).toBe(CodeModeTool.FullInput)
        expect(Object.keys(tool(full).input.fields)).toEqual(["code", "timeout", "background"])
        expect(tool(full).description).toContain("Don't poll, sleep, or run it again.")
      }
      expect(tool(false).description).not.toContain("// @input:")
      expect(tool(true).description).toContain("// @input:")
      expect(Schema.decodeUnknownSync(CodeModeTool.FullInput)({ code: "1", timeout: 3000, background: true })).toEqual({
        code: "1",
        timeout: 3000,
        background: true,
      })
      expect(() => Schema.decodeUnknownSync(CodeModeTool.FullInput)({ code: "1", timeout: 0 })).toThrow()
      expect(() => Schema.decodeUnknownSync(CodeModeTool.FullInput)({ code: "1", timeout: 1.5 })).toThrow()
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
      const jobID = String(result.metadata?.jobID)
      expect(result.metadata?.jobID).toBeDefined()
      expect(result.content).toEqual([
        {
          type: "text",
          text: `Script ${jobID} is still running after 0.15 seconds and moved to the background. You'll be notified when it finishes. Don't poll, sleep, or run it again.`,
        },
      ])
      expect((yield* h.jobs.get(jobID))?.status).toBe("running")
      expect((yield* h.jobs.pendingBackground).find((job) => job.id === jobID)?.recovery).toEqual({
        kind: "codemode",
        sessionID: Session.ID.make("ses_fg"),
        jobID,
      })
      yield* TestClock.adjust("600 millis")
      yield* Deferred.await(h.notified)
      expect(h.notices[0]?.metadata).toMatchObject({ jobID, state: "completed" })
      expect(h.notices[0]?.text).toContain("done")
    }),
  )

  it.effect("caps foreground timeout at 10 minutes while preserving smaller values and the default", () =>
    Effect.gen(function* () {
      expect(CodeModeTool.DEFAULT_TIMEOUT_MS).toBe(120_000)
      expect(CodeModeTool.MAX_TIMEOUT_MS).toBe(600_000)
      expect(Schema.decodeUnknownSync(CodeModeTool.FullInput)({ code: "1", timeout: 1_800_000 })).toEqual({
        code: "1",
        timeout: 1_800_000,
      })
      for (const item of [
        { id: "ses_fg_default", options: undefined, expected: 120_000, label: "2 minutes" },
        { id: "ses_fg_under", options: { timeout: 300_000 }, expected: 300_000, label: "5 minutes" },
        { id: "ses_fg_cap", options: { timeout: 1_800_000 }, expected: 600_000, label: "10 minutes" },
      ]) {
        const h = yield* harness
        const fiber = yield* h
          .run(context(item.id), script(item.expected + 60_000), item.options)
          .pipe(Effect.forkChild)
        yield* Deferred.await(h.blocking)
        yield* TestClock.adjust(`${item.expected - 1} millis`)
        expect(fiber.pollUnsafe()).toBeUndefined()
        yield* TestClock.adjust("1 millis")
        const result = yield* Fiber.join(fiber)
        const jobID = String(result.metadata?.jobID)
        expect(result.content).toEqual([
          {
            type: "text",
            text: `Script ${jobID} is still running after ${item.label} and moved to the background. You'll be notified when it finishes. Don't poll, sleep, or run it again.`,
          },
        ])
        expect((yield* h.jobs.get(jobID))?.status).toBe("running")
        yield* TestClock.adjust("60000 millis")
        yield* Deferred.await(h.notified)
        expect(h.notices[0]?.metadata).toMatchObject({ jobID, state: "completed" })
      }
    }),
  )

  it.effect("a foreground script moved to the background before its timeout does not report a timeout", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const sessionID = Session.ID.make("ses_manual_bg")
      const fiber = yield* h.run(context(sessionID), script(600)).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(h.blocking)
      const moved = yield* h.jobs.backgroundAll({ sessionID })
      const result = yield* Fiber.join(fiber)
      const jobID = String(result.metadata?.jobID)
      expect(moved.map((job) => job.id)).toEqual([jobID])
      expect(result.content).toEqual([
        {
          type: "text",
          text: `Script ${jobID} was moved to the background. You'll be notified when it finishes. Don't poll, sleep, or run it again.`,
        },
      ])
      expect((yield* h.jobs.get(jobID))?.status).toBe("running")
      yield* TestClock.adjust("600 millis")
      yield* Deferred.await(h.notified)
      expect(h.notices[0]?.metadata).toMatchObject({ jobID, state: "completed" })
    }),
  )

  it.effect("a stop of the calling step ends a foreground script", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const cancel = makeCancel()
      const fiber = yield* h
        .run({ ...context("ses_stop_fg"), cancel: cancel.effect }, stoppable)
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(h.blocking)
      expect(cancel.trigger()).toBe(true)
      expect((yield* Fiber.join(fiber).pipe(Effect.flip)).message).toBe("stopped")
    }),
  )

  it.effect("a stop of the calling step does not reach a script started in the background", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const cancel = makeCancel()
      yield* h.run({ ...context("ses_stop_bg"), cancel: cancel.effect }, stoppable, { background: true })
      yield* TestClock.adjust("150 millis")
      expect(cancel.trigger()).toBe(false)
      yield* TestClock.adjust("600 millis")
      yield* Deferred.await(h.notified)
      expect(h.notices.map((notice) => notice.metadata?.state)).toEqual(["completed"])
    }),
  )

  it.effect("a stop of the calling step does not reach a script its timeout moved to the background", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const cancel = makeCancel()
      const fiber = yield* h
        .run({ ...context("ses_stop_moved"), cancel: cancel.effect }, stoppable, { timeout: 150 })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(h.blocking)
      yield* TestClock.adjust("150 millis")
      yield* Fiber.join(fiber)
      expect(cancel.trigger()).toBe(false)
      yield* TestClock.adjust("600 millis")
      yield* Deferred.await(h.notified)
      expect(h.notices.map((notice) => notice.metadata?.state)).toEqual(["completed"])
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

  it.live("a quiet session cancel interrupts a running foreground script instead of hanging", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const sessionID = Session.ID.make("ses_cancel")
      const fiber = yield* h.run(context(sessionID), script(60_000)).pipe(Effect.forkDetach)
      yield* Deferred.await(h.blocking)
      const cancelled = yield* h.jobs.cancelSession(sessionID, { quiet: true })
      expect(cancelled.map((job) => job.status)).toEqual(["cancelled"])
      // A stop closes the job's scope, which interrupts its run before it reports a result. The blocked call must
      // treat the cancelled job as an interruption, not wait for a result that will never arrive.
      const exit = Option.getOrThrow(yield* Fiber.await(fiber).pipe(Effect.timeoutOption("2 seconds")))
      expect(Exit.isFailure(exit) && Exit.hasInterrupts(exit)).toBe(true)
    }),
  )

  it.live("a background script with a timeout returns at once and is not stopped", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const result = yield* h.run(context("ses_bg_timeout"), script(300), { background: true, timeout: 50 })
      const jobID = String(result.metadata?.jobID)
      expect(result.content).toEqual([
        {
          type: "text",
          text: `Script ${jobID} started in the background. You'll be notified when it finishes. Don't poll, sleep, or run it again.`,
        },
      ])
      expect((yield* h.jobs.get(jobID))?.status).toBe("running")
      expect((yield* h.jobs.pendingBackground).find((job) => job.id === jobID)?.recovery).toMatchObject({
        background: true,
      })
      // A quietly cancelled script sends no notice and leaves no outbox row.
      const cancelled = yield* h.run(context("ses_bg_timeout"), script(60_000), { background: true })
      yield* h.jobs.cancel(String(cancelled.metadata?.jobID), { quiet: true })
      yield* Deferred.await(h.notified)
      expect(h.notices).toHaveLength(1)
      expect(h.notices[0]?.metadata).toMatchObject({ jobID: result.metadata?.jobID, state: "completed" })
      expect(h.notices[0]?.text).toContain("done")
      expect((yield* h.jobs.pendingBackground).map((job) => job.id)).not.toContain(cancelled.metadata?.jobID)
    }),
  )

  it.live("a caller cancel of a background script delivers its cancelled notice and completes its outbox row", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const result = yield* h.run(context("ses_bg_cancel"), script(60_000), { background: true })
      const jobID = String(result.metadata?.jobID)
      expect((yield* h.jobs.get(jobID))?.status).toBe("running")
      yield* h.jobs.cancel(jobID)
      yield* Deferred.await(h.notified)
      expect(h.notices).toHaveLength(1)
      expect(h.notices[0]?.metadata).toMatchObject({ jobID, state: "cancelled" })
      expect(yield* h.jobs.get(jobID)).toBeUndefined()
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  it.live("a teardown session cancel keeps its cancelled background script silent", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const sessionID = Session.ID.make("ses_bg_teardown")
      const result = yield* h.run(context(sessionID), script(60_000), { background: true })
      const jobID = String(result.metadata?.jobID)
      expect((yield* h.jobs.get(jobID))?.status).toBe("running")
      yield* h.jobs.cancelSession(sessionID)
      // A teardown cancel stops the job without a notice, so the interrupted session is not woken again.
      yield* Effect.sleep("50 millis")
      expect(h.notices).toEqual([])
      expect(yield* h.jobs.get(jobID)).toBeUndefined()
    }),
  )

  it.live("a background script started during a handoff fails on its call and starts no job", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const handoff = yield* ServerHandoff.Service
      const tools = yield* Tool.Service
      handoff.begin()
      const result = yield* executeTool(
        tools,
        {
          sessionID: Session.ID.make("ses_handoff"),
          agent: Agent.ID.make("build"),
          messageID: SessionMessage.ID.create(),
          call: {
            type: "tool-call",
            id: "call-execute",
            name: "execute",
            input: { code: "return 1", background: true },
          },
        },
        { mode: { full: true, agents: false }, services: Context.empty() as never },
      ).pipe(Effect.provideService(CodeModeJob.Current, h.run))
      expect(result).toMatchObject({
        status: "error",
        error: {
          message:
            "The server is restarting, so this Code Mode script was not started. Run it again after the restart.",
        },
      })
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(h.notices).toEqual([])
      handoff.clear()
    }),
  )

  it.effect("a background call with bad syntax or invalid input fails on this call and starts no job", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const tools = yield* Tool.Service
      const run = (input: Record<string, unknown>) =>
        executeTool(
          tools,
          {
            sessionID: Session.ID.make("ses_bg_syntax"),
            agent: Agent.ID.make("build"),
            messageID: SessionMessage.ID.create(),
            call: { type: "tool-call", id: "call-execute", name: "execute", input },
          },
          { mode: { full: true, agents: false }, services: Context.empty() as never },
        )
      for (const code of ["enum E { A }", "return (", "   "]) {
        const foreground = yield* run({ code })
        const result = yield* run({ code, background: true }).pipe(Effect.provideService(CodeModeJob.Current, h.run))
        expect(result.metadata?.jobID).toBeUndefined()
        expect(result).toEqual(foreground)
      }
      const invalid = { code: "return 1", timeout: -1, background: true }
      const foregroundError = yield* run(invalid)
      const bgError = yield* run(invalid).pipe(Effect.provideService(CodeModeJob.Current, h.run))
      expect(foregroundError.status).toBe("error")
      expect(bgError).toEqual(foregroundError)
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(h.notices).toEqual([])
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

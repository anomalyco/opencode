import { describe, expect } from "bun:test"
import { CodeMode } from "@opencode/codemode"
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
import { Tool } from "@opencode/core/tool"
import { ToolOutput } from "@opencode/core/tool-output"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, DateTime, Deferred, Effect, Exit, Fiber, Layer, Logger, Option, Schema, Scope } from "effect"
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

// How long the session takes to take a notice in.
const Admit = Context.Reference<Effect.Effect<void>>("test/Admit", { defaultValue: () => Effect.void })

const harness = Effect.gen(function* () {
  const admit = yield* Admit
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
      admit.pipe(
        Effect.andThen(Effect.sync(() => notices.push(input))),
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
      expect(tool(true).description).toContain("Don't poll, sleep, or run it again.")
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

  it.effect("logs how long a background script's notice took to reach its session, and warns past five minutes", () => {
    const logs: Array<{ level: string; message: unknown }> = []
    const logger = Logger.map(Logger.formatStructured, (entry) => {
      logs.push({ level: entry.level, message: entry.message })
    })
    return Effect.gen(function* () {
      const prompt = yield* harness
      const fast = yield* prompt.run(context("ses_wake_fast"), script(100), { background: true })
      yield* TestClock.adjust("100 millis")
      yield* Deferred.await(prompt.notified)
      yield* CodeModeJob.waitBackground(Session.ID.make("ses_wake_fast"))
      const slow = yield* harness.pipe(Effect.provideService(Admit, Effect.sleep("6 minutes")))
      const late = yield* slow.run(context("ses_wake_slow"), script(100), { background: true })
      yield* TestClock.adjust("100 millis")
      yield* TestClock.adjust("6 minutes")
      yield* Deferred.await(slow.notified)
      yield* CodeModeJob.waitBackground(Session.ID.make("ses_wake_slow"))
      expect(logs).toEqual([
        {
          level: "INFO",
          message: [
            "Code Mode job wake delivered",
            {
              jobID: fast.metadata?.jobID,
              sessionID: "ses_wake_fast",
              completedAt: 100,
              deliveredAt: 100,
              wakeDelayMs: 0,
            },
          ],
        },
        {
          level: "WARN",
          message: [
            "Code Mode job wake was delivered more than 5 minutes after the job settled",
            {
              jobID: late.metadata?.jobID,
              sessionID: "ses_wake_slow",
              completedAt: 200,
              deliveredAt: 360_200,
              wakeDelayMs: 360_000,
            },
          ],
        },
      ])
    }).pipe(Effect.provide(Logger.layer([logger])))
  })

  it.live("a background script with a timeout returns at once and is not stopped", () =>
    Effect.gen(function* () {
      const h = yield* harness
      const result = yield* h.run(context("ses_bg_timeout"), script(300), { background: true, timeout: 50 })
      expect((yield* h.jobs.get(String(result.metadata?.jobID)))?.status).toBe("running")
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
      for (const code of ["const x: string = 1", "return (", "   "]) {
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

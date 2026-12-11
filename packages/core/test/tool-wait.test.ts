import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { Tool } from "@opencode/core/tool"
import { modelTools } from "@opencode/core/tool/model-policy"
import { startedHint } from "@opencode/core/tool/wait-guidance"
import { WaitTool } from "@opencode/core/tool/plugin/wait"
import { ToolOutput } from "@opencode/core/tool-output"
import { SessionEvent } from "@opencode/schema/session-event"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { DateTime, Deferred, Effect, Fiber, Layer, Scope } from "effect"
import { testEffect } from "./lib/effect"
import { waitUntil } from "./lib/eventually"
import { noToolCalls } from "./lib/tool"

const makeEnv = (overrides: string) => {
  const flags = Flag.testLayer([], { overrides })
  const saved: Array<{ path: string; text: string }> = []
  const layer = Layer.mergeAll(
    AppNodeBuilder.build(
      LayerNode.group([Job.node, Database.node, Global.node, Bus.node, Tool.node, Session.node, SessionInbox.node]),
      [
        Flag.node.replace(flags),
        Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
      ],
    ),
    flags,
    Layer.mock(ToolOutput.Service, {
      truncate: (result) => Effect.succeed(result),
      save: (bytes, extension) =>
        Effect.sync(() => {
          const path = `/tmp/test-wait-${saved.length}${extension}`
          saved.push({ path, text: Buffer.from(bytes).toString("utf-8") })
          return path
        }),
    }),
  )
  return { it: testEffect(layer), saved }
}

const registerWait = Effect.gen(function* () {
  let registered: Tool.Info | undefined
  yield* WaitTool.Plugin.effect({
    tool: {
      transform: (fn: (editor: { add: (tool: Tool.Info) => void }) => void) =>
        Effect.sync(() =>
          fn({
            add: (info) => {
              registered = info
            },
          }),
        ),
    },
  } as never)
  return registered
})

const ctxFor = (sessionID: Session.ID): Tool.Context => ({
  sessionID,
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_test"),
  id: Tool.CallID.make("call_wait"),
  progress: () => Effect.void,
  tool: noToolCalls,
})

const codemodeEnv = (overrides: string) => {
  const env = makeEnv(overrides)
  const run = Effect.gen(function* () {
    const jobs = yield* Job.Service
    const notices: Array<{ text: string; metadata?: Record<string, unknown> }> = []
    const execute = yield* CodeModeJob.make(
      jobs,
      (input) =>
        Effect.sync(() => notices.push(input)).pipe(
          Effect.as({
            type: "synthetic" as const,
            payload: { text: input.text, description: input.description, metadata: input.metadata },
            delivery: "steer" as const,
            id: input.id ?? SessionMessage.ID.create(),
            sessionID: input.sessionID,
            time: { created: DateTime.makeUnsafe(0) },
          }),
        ),
      yield* Scope.make(),
    )
    if (!execute) throw new Error("no Code Mode runner")
    return { execute, notices }
  })
  return { ...env, run }
}

const DESCRIPTION =
  "Pause until a background job you started finishes. Call it only when you have no other work. It returns as soon as a job finishes, with that job's result, when a message from the user arrives, or right away if nothing is running. After about 4.5 minutes it returns with the jobs still running and how long each has run; call it again to keep waiting. A result returned here isn't sent again as a <background-result>."

describe("WaitTool", () => {
  const off = makeEnv("")
  off.it.live("is not registered without full Code Mode, and no session hides it", () =>
    Effect.gen(function* () {
      expect(yield* registerWait).toBeUndefined()
      expect(modelTools({ websearch: false, fullCodeMode: true }).hidden.has("wait")).toBe(false)
      // Image and video generation close their start result with this sentence.
      expect(startedHint(true)).toBe("Keep working on other tasks, or call `wait` when you have nothing else to do.")
      expect(startedHint(false)).toContain("end your response")
    }),
  )

  const env = codemodeEnv("full_codemode")
  env.it.live("waits for the next result, returns it inline, and skips its notice", () =>
    Effect.gen(function* () {
      const waitTool = yield* registerWait
      expect(waitTool).toBeDefined()
      expect(waitTool!.description).toBe(DESCRIPTION)
      expect(waitTool!.options?.codemode).toBe(false)

      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const { execute, notices } = yield* env.run
      const session = yield* sessions.create({
        title: "wait-test",
        location: { directory: AbsolutePath.make("/project") },
      })

      // Nothing pending returns immediately.
      const empty = yield* waitTool!.execute({}, ctxFor(session.id))
      expect(String(empty.output)).toContain("No background jobs")

      const gate1 = yield* Deferred.make<void>()
      const gate2 = yield* Deferred.make<void>()
      const bigBody = Array.from({ length: 200 }, (_, index) => `line-${index + 1}: ${"x".repeat(60)}`).join("\n")

      const first = yield* execute(
        ctxFor(session.id),
        () =>
          Deferred.await(gate1).pipe(
            Effect.as({ content: [{ type: "text" as const, text: bigBody }], output: bigBody, metadata: {} }),
          ),
        { background: true },
      )
      const second = yield* execute(
        ctxFor(session.id),
        () =>
          Deferred.await(gate2).pipe(
            Effect.as({
              content: [{ type: "text" as const, text: "second-done" }],
              output: "second-done",
              metadata: {},
            }),
          ),
        { background: true },
      )
      const id1 = String(first.metadata?.jobID)
      const id2 = String(second.metadata?.jobID)

      // The background notice points at `wait` instead of ending the turn.
      const background = first.content.find((part) => part.type === "text")?.text ?? ""
      expect(background).toContain("`wait`")
      expect(background).not.toContain("end your turn")

      // Holding is the deterministic point where `wait` is blocked on the jobs, so the gate cannot race it.
      const holding = yield* Deferred.make<void>()
      const waiting = yield* Effect.forkChild(
        waitTool!
          .execute({}, ctxFor(session.id))
          .pipe(Effect.provideService(WaitTool.OnHolding, Deferred.succeed(holding, undefined))),
        { startImmediately: true },
      )
      yield* Deferred.await(holding)
      yield* Deferred.succeed(gate1, undefined)
      const result = yield* Fiber.join(waiting)
      const output = String(result.output)
      expect(output).toContain(id1)
      expect(output).toContain("line-1:")
      expect(output).toContain("full output saved to /tmp/test-wait-")
      expect(output).toContain("Still running:")
      expect(output).toContain(id2)

      // The claimed job is acknowledged, and its result is not also sent as a <background-result>.
      yield* waitUntil(jobs.backgroundJobs.pipe(Effect.map((all) => all.every((job) => job.id !== id1))))
      expect(notices.filter((notice) => notice.metadata?.jobID === id1)).toHaveLength(0)

      yield* jobs.cancel(id2, { quiet: true })
    }),
  )

  env.it.live("waits on a subagent's own background work", () =>
    Effect.gen(function* () {
      const waitTool = yield* registerWait
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const { execute, notices } = yield* env.run
      const parent = yield* sessions.create({
        title: "wait-parent",
        location: { directory: AbsolutePath.make("/project") },
      })
      const child = yield* sessions.create({ parentID: parent.id, title: "wait-child" })

      const gate = yield* Deferred.make<void>()
      const job = yield* execute(
        ctxFor(child.id),
        () =>
          Deferred.await(gate).pipe(
            Effect.as({
              content: [{ type: "text" as const, text: "child-result" }],
              output: "child-result",
              metadata: {},
            }),
          ),
        { background: true },
      )
      const id = String(job.metadata?.jobID)
      // The child's script job belongs to the child, so the parent is not waiting on it.
      expect((yield* jobs.backgroundJobs).filter((item) => item.sessionID === parent.id)).toHaveLength(0)

      const holding = yield* Deferred.make<void>()
      const waiting = yield* Effect.forkChild(
        waitTool!
          .execute({}, ctxFor(child.id))
          .pipe(Effect.provideService(WaitTool.OnHolding, Deferred.succeed(holding, undefined))),
        { startImmediately: true },
      )
      yield* Deferred.await(holding)
      yield* Deferred.succeed(gate, undefined)
      const result = yield* Fiber.join(waiting)

      expect(String(result.output)).toContain("child-result")
      yield* waitUntil(jobs.backgroundJobs.pipe(Effect.map((all) => all.every((item) => item.id !== id))))
      // Claimed by the child, so the child gets no duplicate notice and the parent hears nothing about it.
      expect(notices.filter((notice) => notice.metadata?.jobID === id)).toHaveLength(0)
      expect(yield* sessions.inbox(child.id)).toHaveLength(0)
      expect(yield* sessions.inbox(parent.id)).toHaveLength(0)
    }),
  )

  env.it.live("keeps a claimed script's file results", () =>
    Effect.gen(function* () {
      const waitTool = yield* registerWait
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const { execute, notices } = yield* env.run
      const session = yield* sessions.create({
        title: "wait-file-test",
        location: { directory: AbsolutePath.make("/project") },
      })

      const gate = yield* Deferred.make<void>()
      const file = { type: "file" as const, mime: "image/png", uri: "data:image/png;base64,iVBORw0KGgo=" }
      const job = yield* execute(
        ctxFor(session.id),
        () =>
          Deferred.await(gate).pipe(
            Effect.as({
              content: [{ type: "text" as const, text: "made a chart" }, file],
              output: "made a chart",
              metadata: {},
            }),
          ),
        { background: true },
      )
      const id = String(job.metadata?.jobID)

      const holding = yield* Deferred.make<void>()
      const waiting = yield* Effect.forkChild(
        waitTool!
          .execute({}, ctxFor(session.id))
          .pipe(Effect.provideService(WaitTool.OnHolding, Deferred.succeed(holding, undefined))),
        { startImmediately: true },
      )
      yield* Deferred.await(holding)
      yield* Deferred.succeed(gate, undefined)
      const result = yield* Fiber.join(waiting)

      const saved = env.saved.at(-1)!
      expect(saved.path).toEndWith(".png")
      expect(saved.text).toContain("PNG")
      expect(String(result.output)).toContain("made a chart")
      expect(String(result.output)).toContain(saved.path)

      yield* waitUntil(jobs.backgroundJobs.pipe(Effect.map((all) => all.every((item) => item.id !== id))))
      expect(notices.filter((notice) => notice.metadata?.jobID === id)).toHaveLength(0)
    }),
  )

  env.it.live("consumes queued background results and leaves other synthetic messages alone", () =>
    Effect.gen(function* () {
      const waitTool = yield* registerWait
      const sessions = yield* Session.Service
      const inbox = yield* SessionInbox.Service
      const session = yield* sessions.create({
        title: "wait-queued-test",
        location: { directory: AbsolutePath.make("/project") },
      })

      const admit = (id: string, text: string, metadata: Record<string, string>) =>
        inbox.admit({
          id: SessionMessage.ID.make(id),
          sessionID: session.id,
          item: {
            type: "synthetic",
            delivery: "steer",
            payload: SessionInbox.SyntheticPayload.make({ text, metadata }),
          },
        })
      yield* admit(
        "msg_queued_script",
        '<background-result kind="codemode" id="cm_queued" state="completed">\nSCRIPT_BODY\n</background-result>',
        { source: "codemode", jobID: "cm_queued", state: "completed" },
      )
      // An image notice names its tool as the source, so only the job ID marks it.
      yield* admit("msg_queued_image", "IMAGE_BODY", { source: "generate_image", jobID: "image_queued" })
      // A user's own shell command failing to start is synthetic but reports no job.
      yield* admit("msg_shell_error", "User shell command failed to start", { source: "shell" })

      const result = yield* waitTool!.execute({}, ctxFor(session.id))
      expect(String(result.output)).toContain("SCRIPT_BODY")
      expect(String(result.output)).toContain("IMAGE_BODY")

      const remaining = yield* sessions.inbox(session.id)
      expect(remaining.map((item) => item.id)).toEqual([SessionMessage.ID.make("msg_shell_error")])
    }),
  )

  env.it.live("ends early for a user message and returns still running at the cap", () =>
    Effect.gen(function* () {
      const waitTool = yield* registerWait
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const bus = yield* Bus.Service
      const session = yield* sessions.create({
        title: "wait-cap-test",
        location: { directory: AbsolutePath.make("/project") },
      })

      const gate = yield* Deferred.make<void>()
      yield* jobs.start({
        id: "cm_slow",
        type: "codemode",
        background: true,
        recovery: { kind: "codemode", sessionID: session.id, jobID: "cm_slow" },
        run: Deferred.await(gate).pipe(Effect.as("done")),
      })

      // The subscription exists once `wait` holds its jobs, so publishing then always wakes it.
      const holding = yield* Deferred.make<void>()
      const userWait = yield* Effect.forkChild(
        waitTool!
          .execute({}, ctxFor(session.id))
          .pipe(Effect.provideService(WaitTool.OnHolding, Deferred.succeed(holding, undefined))),
        { startImmediately: true },
      )
      yield* Deferred.await(holding)
      yield* bus.publish(SessionEvent.InboxEnqueued, {
        sessionID: session.id,
        inboxID: SessionMessage.ID.create(),
        item: {
          type: "user",
          delivery: "steer",
          payload: SessionInbox.UserPayload.make({ text: "check this first" }),
        },
      })
      const interrupted = yield* Fiber.join(userWait)
      expect(String(interrupted.output)).toContain("user message arrived")
      expect(String(interrupted.output)).toContain("cm_slow")

      // Clear the queued user message so the next wait blocks on the job.
      for (const item of yield* sessions.inbox(session.id)) {
        yield* sessions.cancelInbox({ sessionID: session.id, inboxID: item.id })
      }

      const capped = yield* waitTool!
        .execute({}, ctxFor(session.id))
        .pipe(Effect.provideService(WaitTool.MaxWaitMs, 40))
      expect(String(capped.output)).toContain("timed out")
      expect(String(capped.output)).toContain("cm_slow")
      expect(String(capped.output)).toContain("Still running:")

      yield* jobs.cancel("cm_slow", { quiet: true })
    }),
  )
})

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
import { WaitTool } from "@opencode/core/tool/plugin/wait"
import { ToolOutput } from "@opencode/core/tool-output"
import { SessionEvent } from "@opencode/schema/session-event"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { DateTime, Deferred, Effect, Fiber, Layer, Scope } from "effect"
import { testEffect } from "./lib/effect"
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

describe("WaitTool", () => {
  const off = makeEnv("")
  off.it.live("is not registered without full Code Mode, and subagents hide it", () =>
    Effect.gen(function* () {
      expect(yield* registerWait).toBeUndefined()
      expect(modelTools({ websearch: false, fullCodeMode: true, subagent: true }).hidden.has("wait")).toBe(true)
      expect(modelTools({ websearch: false, fullCodeMode: true, subagent: false }).hidden.has("wait")).toBe(false)
    }),
  )

  const env = codemodeEnv("full_codemode")
  env.it.live("waits for the next result, returns it inline, and skips its notice", () =>
    Effect.gen(function* () {
      const waitTool = yield* registerWait
      expect(waitTool).toBeDefined()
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

      const waiting = yield* Effect.forkChild(waitTool!.execute({}, ctxFor(session.id)), { startImmediately: true })
      yield* Effect.sleep("20 millis")
      yield* Deferred.succeed(gate1, undefined)
      const result = yield* Fiber.join(waiting)
      const output = String(result.output)
      expect(output).toContain(id1)
      expect(output).toContain("line-1:")
      expect(output).toContain("full output saved to /tmp/test-wait-")
      expect(output).toContain("Still running:")
      expect(output).toContain(id2)

      // The claimed result is not sent again as a <background-result>.
      yield* Effect.sleep("40 millis")
      expect(notices.filter((notice) => notice.metadata?.jobID === id1)).toHaveLength(0)

      yield* jobs.cancel(id2, { quiet: true })
    }),
  )

  env.it.live("consumes a result already queued for the session", () =>
    Effect.gen(function* () {
      const waitTool = yield* registerWait
      const sessions = yield* Session.Service
      const inbox = yield* SessionInbox.Service
      const session = yield* sessions.create({
        title: "wait-queued-test",
        location: { directory: AbsolutePath.make("/project") },
      })
      const id = SessionMessage.ID.make("msg_queued_result")
      yield* inbox.admit({
        id,
        sessionID: session.id,
        item: {
          type: "synthetic",
          delivery: "steer",
          payload: SessionInbox.SyntheticPayload.make({
            text: '<background-result kind="codemode" id="cm_queued" state="completed">\nQUEUED_BODY\n</background-result>',
            metadata: { source: "codemode", jobID: "cm_queued", state: "completed" },
          }),
        },
      })
      const result = yield* waitTool!.execute({}, ctxFor(session.id))
      expect(String(result.output)).toContain("QUEUED_BODY")
      expect(yield* sessions.inbox(session.id)).toHaveLength(0)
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

      const userWait = yield* Effect.forkChild(waitTool!.execute({}, ctxFor(session.id)), { startImmediately: true })
      yield* Effect.sleep("20 millis")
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

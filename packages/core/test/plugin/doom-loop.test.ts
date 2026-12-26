import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Model } from "@opencode/core/model"
import { DoomLoopPlugin } from "@opencode/core/plugin/doom-loop"
import { DoomLoopDetector } from "@opencode/core/plugin/doom-loop/detector"
import { DoomLoopFold } from "@opencode/core/plugin/doom-loop/fold"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { toSessionError } from "@opencode/core/session/to-session-error"
import type { AssertInput } from "@opencode/plugin/permission"
import type { ToolHooks } from "@opencode/plugin/effect/tool"
import { Event } from "@opencode/schema/event"
import { Money } from "@opencode/schema/money"
import { Shell } from "@opencode/schema/shell"
import { Tool } from "@opencode/schema/tool"
import { Cause, DateTime, Effect, Exit, Logger, Option, Queue, Stream } from "effect"
import type { Schema } from "effect"
import { it } from "../lib/effect"
import { host } from "./host"

const sessionID = Session.ID.make("ses_doom_loop")
const agent = Agent.ID.make("build")

type BeforeHook = (input: ToolHooks["execute.before"]) => Effect.Effect<void, Tool.Error>
type AfterHook = (input: ToolHooks["execute.after"]) => Effect.Effect<void>
type Outcome = (input: AssertInput) => Effect.Effect<void, Tool.Error>
type SyntheticInput = Parameters<ReturnType<typeof host>["session"]["synthetic"]>[0]

type Published =
  | SessionEvent.Deleted
  | SessionEvent.InboxEnqueued
  | SessionEvent.InboxDelivered
  | SessionEvent.InboxCancelled
  | SessionEvent.Step.Ended
  | SessionEvent.Compaction.Ended
  | SessionEvent.Execution.Succeeded
  | SessionEvent.Execution.Failed
  | SessionEvent.Execution.Interrupted

interface CapturedLog {
  readonly level: string
  readonly message: ReadonlyArray<unknown>
}

interface Harness {
  readonly before: BeforeHook
  readonly after: AfterHook
  readonly asserted: AssertInput[]
  readonly synthetics: SyntheticInput[]
  readonly interrupts: () => number
  readonly setOutcome: (outcome: Outcome) => void
  readonly publish: (event: Published) => Effect.Effect<void, Error>
  readonly logs: ReadonlyArray<CapturedLog>
}

interface HarnessOptions {
  /** Durable history a restarted process would fold on first touch. */
  readonly history?: ReadonlyArray<SessionMessage.Info>
  /** Per-session histories, for multi-session scenarios; falls back to `history`. */
  readonly histories?: Readonly<Record<string, ReadonlyArray<SessionMessage.Info>>>
  /** Simulate a history read failure: the plugin must fall back to a fresh state. */
  readonly contextFails?: boolean
  /** Durable plugin KV; share one map across harness instances to simulate a restart. */
  readonly storage?: Map<string, Schema.Json>
  /** Factory-injected session cap (no global seam). */
  readonly maxTrackedSessions?: number
  readonly maxTrackedInbox?: number
  readonly syntheticFails?: boolean
  readonly storageFails?: boolean
}

/** Boots the plugin against stubbed domains and returns its registered hooks plus spies. */
const run = Effect.fnUntraced(function* (options?: HarnessOptions) {
  const base = host()
  const kv = options?.storage ?? new Map<string, Schema.Json>()
  const location = new Location.Info({
    directory: AbsolutePath.make("/workspace"),
    project: {
      id: Project.ID.global,
      directory: AbsolutePath.make("/workspace"),
      canonical: AbsolutePath.make("/workspace"),
    },
  })
  let beforeHook: BeforeHook | undefined
  let afterHook: AfterHook | undefined
  let evaluateHookRegistered = false
  const asserted: AssertInput[] = []
  const synthetics: SyntheticInput[] = []
  const outcome: { current: Outcome } = { current: () => Effect.void }
  const logs: CapturedLog[] = []
  const logger = Logger.make(({ logLevel, message }) => {
    logs.push({ level: logLevel, message: Array.isArray(message) ? message : [message] })
  })
  const observe = <A, E, R>(effect: Effect.Effect<A, E, R>) => Effect.withLogger(effect, logger)
  let interrupts = 0
  const queue = yield* Queue.unbounded<Published>()
  yield* observe(
    DoomLoopPlugin.makePlugin({
      maxTrackedSessions: options?.maxTrackedSessions,
      maxTrackedInbox: options?.maxTrackedInbox,
    }).effect(
      host({
        location,
        permission: {
          ...base.permission,
          hook: (name) => {
            if (name === "evaluate") evaluateHookRegistered = true
            return Effect.succeed({ dispose: Effect.void })
          },
          assert: (input) => {
            asserted.push(input)
            return outcome.current(input)
          },
        },
        tool: {
          ...base.tool,
          hook: (name, callback) => {
            if (name === "execute.before") {
              // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
              beforeHook = callback as unknown as BeforeHook
            }
            if (name === "execute.after") {
              // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
              afterHook = callback as unknown as AfterHook
            }
            return Effect.succeed({ dispose: Effect.void })
          },
        },
        event: {
          subscribe: () => Stream.fromQueue(queue),
        },
        storage: {
          get: (key) =>
            options?.storageFails === true
              ? Effect.die(new Error("storage read failed"))
              : Effect.succeed(kv.get(key)),
          set: (key, value) => Effect.sync(() => void kv.set(key, value)),
          remove: (key) => Effect.sync(() => void kv.delete(key)),
          scan: () => Effect.die("unused storage.scan"),
        },
        session: {
          ...base.session,
          synthetic: (input) => {
            synthetics.push(input)
            if (options?.syntheticFails === true) return Effect.die(new Error("synthetic delivery failed"))
            return Effect.succeed(
              SessionInbox.Synthetic.make({
                id: SessionMessage.ID.make(`msg_synthetic_${synthetics.length}`),
                sessionID: input.sessionID,
                time: { created: DateTime.makeUnsafe(0) },
                type: "synthetic",
                payload: { text: input.text, description: input.description, metadata: input.metadata },
                delivery: input.delivery ?? "queue",
              }),
            )
          },
          interrupt: () =>
            Effect.sync(() => {
              interrupts++
              return { interrupted: true }
            }),
          context: (input) =>
            options?.contextFails === true
              ? Effect.die(new Error("history read failed"))
              : Effect.succeed(options?.histories?.[input.sessionID] ?? options?.history ?? []),
        },
      }),
    ),
  )
  if (!beforeHook || !afterHook) return yield* Effect.die("doom loop plugin did not register hooks")
  if (evaluateHookRegistered) return yield* Effect.die("built-in doom loop plugin should not hook permission.evaluate")
  const publish = (event: Published) =>
    Effect.gen(function* () {
      yield* Queue.offer(queue, event)
      // Wait until the subscription fiber has applied the event before assertions run.
      yield* drained(queue)
    })
  return {
    before: (input) => observe(beforeHook!(input)),
    after: (input) => observe(afterHook!(input)),
    asserted,
    synthetics,
    interrupts: () => interrupts,
    setOutcome: (next: Outcome) => {
      outcome.current = next
    },
    publish,
    logs,
  } satisfies Harness
})

const beforeEvent = (
  tool: string,
  input: unknown,
  messageID: string,
  asSession: Session.ID = sessionID,
): ToolHooks["execute.before"] => ({
  tool,
  codemode: false,
  input,
  sessionID: asSession,
  agent,
  messageID: SessionMessage.ID.make(`msg_${messageID}`),
  id: Tool.CallID.make(`call_${messageID}`),
})

const completedEvent = (
  tool: string,
  input: unknown,
  messageID: string,
  result: Tool.Result,
  asSession: Session.ID = sessionID,
): ToolHooks["execute.after"] => ({
  ...beforeEvent(tool, input, messageID, asSession),
  status: "completed",
  result,
})

type ToolErrorEvent = Extract<ToolHooks["execute.after"], { readonly status: "error" }>

const errorEvent = (tool: string, input: unknown, messageID: string, error: Tool.Error): ToolErrorEvent => ({
  ...beforeEvent(tool, input, messageID),
  status: "error",
  error,
})

const durable = { aggregateID: sessionID, seq: Event.Seq.make(0), version: Event.Version.make(1) }

const inboxEnqueued = (item: SessionInbox.Item, id = "msg_inb_doom"): SessionEvent.InboxEnqueued => ({
  id: Event.ID.create(),
  created: 0,
  durable,
  type: "session.inbox.enqueued",
  data: { inboxID: SessionMessage.ID.make(id), sessionID, item },
})

const inboxDelivered = (id = "msg_inb_doom"): SessionEvent.InboxDelivered => ({
  id: Event.ID.create(),
  created: 0,
  durable,
  type: "session.inbox.delivered",
  data: { inboxID: SessionMessage.ID.make(id), sessionID },
})

const inboxCancelled = (id = "msg_inb_doom"): SessionEvent.InboxCancelled => ({
  id: Event.ID.create(),
  created: 0,
  durable,
  type: "session.inbox.cancelled",
  data: { inboxID: SessionMessage.ID.make(id), sessionID },
})

const stepEnded = (files?: string[]): SessionEvent.Step.Ended => ({
  id: Event.ID.create(),
  created: 0,
  durable,
  type: "session.step.ended",
  data: {
    sessionID,
    assistantMessageID: SessionMessage.ID.make("msg_doom_step"),
    finish: "stop",
    cost: Money.USD.make(0),
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    ...(files === undefined ? {} : { files: files.map((file) => RelativePath.make(file)) }),
  },
})

const compactionEnded: SessionEvent.Compaction.Ended = {
  id: Event.ID.create(),
  created: 0,
  durable,
  type: "session.compaction.ended",
  data: { sessionID, reason: "auto", text: "compacted" },
}

const executionSucceeded = (id: Session.ID): SessionEvent.Execution.Succeeded => ({
  id: Event.ID.create(),
  created: 0,
  durable: { aggregateID: id, seq: Event.Seq.make(0), version: Event.Version.make(1) },
  type: "session.execution.succeeded",
  data: { sessionID: id },
})

const sessionDeleted = (id: Session.ID): SessionEvent.Deleted => ({
  id: Event.ID.create(),
  created: 0,
  durable: { aggregateID: id, seq: Event.Seq.make(0), version: Event.Version.make(1) },
  type: "session.deleted",
  data: { sessionID: id },
})

// History fixtures: what SessionHistory.load("latest") would hand a restarted process.
const foldedAt = DateTime.makeUnsafe(0)
const foldedModel = { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") }

const foldedAssistant = (index: string, part: SessionMessage.AssistantTool): SessionMessage.Info =>
  SessionMessage.Assistant.make({
    id: SessionMessage.ID.make(`msg_fold_${index}`),
    type: "assistant",
    agent,
    model: foldedModel,
    content: [part],
    time: { created: foldedAt },
  })

const foldedCall = (
  index: string,
  tool: string,
  input: Record<string, unknown>,
  output: string,
  warning?: string,
): SessionMessage.Info =>
  foldedAssistant(
    index,
    SessionMessage.AssistantTool.make({
      type: "tool",
      id: `call_fold_${index}`,
      name: tool,
      state: SessionMessage.ToolStateCompleted.make({
        status: "completed",
        input,
        // Legacy plugin versions injected warnings as a leading text part.
        content:
          warning === undefined
            ? [{ type: "text" as const, text: output }]
            : [
                { type: "text" as const, text: warning },
                { type: "text" as const, text: output },
              ],
      }),
      time: { created: foldedAt },
    }),
  )

const foldedFailure = (
  index: string,
  tool: string,
  input: Record<string, unknown>,
  message: string,
  options?: { readonly type?: string; readonly metadata?: Record<string, string> },
): SessionMessage.Info =>
  foldedAssistant(
    index,
    SessionMessage.AssistantTool.make({
      type: "tool",
      id: `call_fold_${index}`,
      name: tool,
      state: SessionMessage.ToolStateError.make({
        status: "error",
        input,
        // Real execution failures persist as "tool.execution" (to-session-error.ts).
        error: { type: options?.type ?? "tool.execution", message },
        ...(options?.metadata === undefined ? {} : { metadata: options.metadata }),
      }),
      time: { created: foldedAt },
    }),
  )

// A user-run shell command (Session.shell), which the fold must NOT count as a model tool call.
const foldedUserShell = (index: string, command: string): SessionMessage.Info =>
  SessionMessage.Shell.make({
    id: SessionMessage.ID.make(`msg_fold_shell_${index}`),
    type: "shell",
    shellID: Shell.ID.make(`sh_fold_${index}`),
    command,
    status: "exited",
    exit: 0,
    time: { created: foldedAt },
  })

// The model's background shell: a completed "shell" tool part whose receipt metadata says running.
const foldedBackgroundShell = (index: string, input: Record<string, unknown>): SessionMessage.Info =>
  foldedAssistant(
    index,
    SessionMessage.AssistantTool.make({
      type: "tool",
      id: `call_fold_${index}`,
      name: "shell",
      state: SessionMessage.ToolStateCompleted.make({
        status: "completed",
        input,
        content: [{ type: "text", text: "running" }],
        metadata: { status: "running" },
      }),
      time: { created: foldedAt },
    }),
  )

// Volatile-token normalization collapses digits to placeholders, so distinct fixture lines
// encode their index in letters.
const LETTERS = "abcdefghijklmnopqrstuvwxyz"
const lineTag = (i: number) =>
  `line-${LETTERS[Math.floor(i / 676) % 26]}${LETTERS[Math.floor(i / 26) % 26]}${LETTERS[i % 26]}`

const text = (value: string): Tool.Result => ({ content: [{ type: "text", text: value }] })

const findToolError = (exit: Exit.Exit<void, Tool.Error>) => Option.getOrUndefined(Exit.findErrorOption(exit))

const settle = (predicate: () => boolean, remaining = 1000): Effect.Effect<void, Error> =>
  Effect.gen(function* () {
    if (predicate()) return
    if (remaining === 0) return yield* Effect.fail(new Error("timed out waiting for async plugin work"))
    yield* Effect.promise(() => Bun.sleep(1))
    yield* settle(predicate, remaining - 1)
  })

// Polls until the plugin's forked subscription fiber takes the published event: the take →
// filter → runForEach chain runs synchronously per element, so a drained queue means the event
// has been applied. Bounded, and fails on timeout instead of trusting a fixed number of yields.
const drained = (queue: Queue.Queue<Published>, remaining = 1000): Effect.Effect<void, Error> =>
  Effect.gen(function* () {
    if ((yield* Queue.size(queue)) === 0) return
    if (remaining === 0) return yield* Effect.fail(new Error("timed out waiting for the plugin event subscription"))
    yield* Effect.promise(() => Bun.sleep(1))
    yield* drained(queue, remaining - 1)
  })

// Drives one full emission through the hook pair: the after hook only runs when the before
// hook let the call through, mirroring how a blocked call never executes.
const emit = (
  h: Harness,
  tool: string,
  input: unknown,
  messageID: string,
  result: Tool.Result,
  asSession: Session.ID = sessionID,
) =>
  Effect.gen(function* () {
    const exit = yield* Effect.exit(h.before(beforeEvent(tool, input, messageID, asSession)))
    if (Exit.isSuccess(exit)) yield* h.after(completedEvent(tool, input, messageID, result, asSession))
    return exit
  })

describe("doom loop plugin", () => {
  it.effect("stacks the block copy on the mapped permission error at the A block tier", () =>
    Effect.gen(function* () {
      const h = yield* run()
      h.setOutcome(() => Effect.fail(new Tool.Error({ message: "Permission denied: doom_loop" })))
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      for (let i = 1; i <= 6; i++) {
        yield* emit(h, "grep", input, `blk_${i}`, text(out))
      }
      expect(h.asserted).toEqual([])
      const exit = yield* Effect.exit(h.before(beforeEvent("grep", input, "blk_7")))
      const error = findToolError(exit)
      expect(error).toBeInstanceOf(Tool.Error)
      expect(error?.message).toContain("blocked as a suspected repetition loop")
      expect(error?.message).toContain("Permission denied: doom_loop")
      // The bare resource string (no signal suffix) backs the always-save escape hatch.
      const sig = DoomLoopDetector.signature("grep", input)
      expect(h.asserted[0]?.action).toBe("doom_loop")
      expect(h.asserted[0]?.resources).toEqual([`grep:${sig}`])
      expect(h.asserted[0]?.save).toEqual([`grep:${sig}`])
    }),
  )

  it.effect(
    "keeps the stacked block copy model-visible through toSessionError for blocked and corrected outcomes",
    () =>
      Effect.gen(function* () {
        const input = { pattern: "TODO", path: "src" }
        const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
        // Simulate the host mapping (host.ts:438-449): a deny rule arrives as the generic denied
        // message, a rejection with feedback as the feedback text. Our hook must survive the
        // toSessionError chain with both its block copy and the host reason intact — attaching the
        // host error as the inner `error` of our Tool.Error would make toSessionError recurse to the
        // innermost message and drop our copy.
        const outcomes: Array<{ name: string; host: Tool.Error }> = [
          {
            name: "blocked",
            host: new Tool.Error({
              message: "Permission denied: doom_loop",
              error: new Permission.BlockedError({ rules: [], permission: "doom_loop", resources: ["*"] }),
            }),
          },
          {
            name: "corrected",
            host: new Tool.Error({
              message: "Use staging instead",
              error: new Permission.CorrectedError({ feedback: "Use staging instead" }),
            }),
          },
        ]
        for (const outcome of outcomes) {
          const h = yield* run()
          h.setOutcome(() => Effect.fail(outcome.host))
          for (let i = 1; i <= 6; i++) {
            yield* emit(h, "grep", input, `vis_${outcome.name}_${i}`, text(out))
          }
          const exit = yield* Effect.exit(h.before(beforeEvent("grep", input, `vis_${outcome.name}_7`)))
          const error = findToolError(exit)
          expect(error).toBeInstanceOf(Tool.Error)
          const sessionError = toSessionError(error)
          expect(sessionError.message).toContain("blocked as a suspected repetition loop")
          expect(sessionError.message).toContain(outcome.host.message)
        }
      }),
  )

  it.effect("allows the call on approval and keeps counting afterwards", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      for (let i = 1; i <= 7; i++) {
        const exit = yield* emit(h, "grep", input, `alw_${i}`, text(out))
        expect(Exit.isSuccess(exit)).toBe(true)
      }
      // One ask at the 7th emission (A streak 6); approval does not clear the counters, so the
      // 8th identical emission asks again.
      expect(h.asserted).toHaveLength(1)
      const exit = yield* emit(h, "grep", input, "alw_8", text(out))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toHaveLength(2)
    }),
  )

  it.effect("lets a plain rejection stay a die defect instead of a Tool.Error", () =>
    Effect.gen(function* () {
      const h = yield* run()
      h.setOutcome(() => Effect.die(new Permission.DeclinedError()))
      const input = { filePath: "log.txt" }
      const out = "one\ntwo\nthree"
      yield* emit(h, "read", input, "dec_msg", text(out))
      yield* emit(h, "read", input, "dec_msg", text(out))
      const exit = yield* Effect.exit(h.before(beforeEvent("read", input, "dec_msg")))
      expect(Exit.isFailure(exit)).toBe(true)
      expect(findToolError(exit)).toBeUndefined()
      if (!Exit.isFailure(exit)) return yield* Effect.die("expected the hook to fail")
      expect(
        exit.cause.reasons.some(
          (reason) => Cause.isDieReason(reason) && reason.defect instanceof Permission.DeclinedError,
        ),
      ).toBe(true)
    }),
  )

  it.effect("sends only structured non-sensitive metadata on permission asks and leaves defaults to the host", () =>
    Effect.gen(function* () {
      const storage = new Map<string, Schema.Json>()
      const h = yield* run({ storage })
      const sensitive = {
        command: "curl -H 'Authorization: Bearer secret-token' https://user:pass@internal.local/api?key=123",
      }
      const out = "same output"
      for (let i = 1; i <= 7; i++) {
        yield* emit(h, "shell", sensitive, `meta_${i}`, text(out))
      }
      expect(h.asserted).toHaveLength(1)
      expect(h.asserted[0]?.metadata).toEqual({
        source: "opencode.doom.loop",
        signal: "a",
        tool: "shell",
        count: 6,
      })
      const serialized = JSON.stringify(h.asserted[0]?.metadata)
      expect(serialized).not.toContain("Bearer")
      expect(serialized).not.toContain("secret-token")
      expect(serialized).not.toContain("internal.local")
      // Built-in plugin delegates Always persistence to host PermissionSaved rather than shadow KV.
      expect([...storage.keys()].filter((key) => key.startsWith("approval:"))).toEqual([])
    }),
  )

  it.effect("delivers A warnings as synthetic messages without changing tool results", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { pattern: "TODO", path: "src" }
      const out = "same output"
      yield* emit(h, "grep", input, "soft_a_1", text(out))
      yield* emit(h, "grep", input, "soft_a_2", text(out))
      expect(h.synthetics).toHaveLength(0)
      const result = text(out)
      const third = completedEvent("grep", input, "soft_a_3", result)
      yield* h.before(beforeEvent("grep", input, "soft_a_3"))
      yield* h.after(third)
      expect(third).toMatchObject({ status: "completed", result })
      expect(h.synthetics).toHaveLength(1)
      expect(h.synthetics[0]).toMatchObject({
        sessionID,
        description: "Doom-loop detector warning: signal a",
        metadata: { source: "opencode.doom.loop", signal: "a" },
        delivery: "steer",
        resume: false,
      })
      expect(h.synthetics[0]?.text).toContain("<system-update>")
      expect(h.synthetics[0]?.text).toContain("</system-update>")
      expect(h.synthetics[0]?.text).toContain("automated doom-loop warning from OpenCode")
      expect(h.synthetics[0]?.text).toContain("Do not repeat or quote this block in your reply.")
      expect(h.synthetics[0]?.text).not.toContain("<system-reminder>")
      expect(h.synthetics[0]?.text).not.toContain("opencode-doom-loop-detector")
      expect(h.synthetics[0]?.text).toContain("byte-identical output 3 times")
      const delivered = h.logs.find((log) => log.message[0] === "doom loop synthetic warning delivered")
      expect(delivered?.level).toBe("Info")
      expect(delivered?.message[1]).toEqual({
        sessionID,
        tool: "grep",
        signal: "a",
        sigHash: DoomLoopDetector.signature("grep", input),
      })
      expect(JSON.stringify(h.logs)).not.toContain(out)
      yield* emit(h, "grep", input, "soft_a_4", text(out))
      expect(h.synthetics).toHaveLength(1)
    }),
  )

  it.effect("delivers C warnings synthetically without changing the error", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { filePath: "a.ts", oldString: "x" }
      const message = "String not found in document"
      const failure = () => new Tool.Error({ message })
      for (let i = 1; i <= 3; i++) {
        yield* Effect.exit(h.before(beforeEvent("edit", input, `err_${i}`)))
        yield* h.after(errorEvent("edit", input, `err_${i}`, failure()))
      }
      const event = errorEvent("edit", input, "err_4", failure())
      yield* h.before(beforeEvent("edit", input, "err_4"))
      yield* h.after(event)
      expect(event.error.message).toBe(message)
      expect(h.synthetics).toHaveLength(1)
      expect(h.synthetics[0]).toMatchObject({
        description: "Doom-loop detector warning: signal c",
        metadata: { source: "opencode.doom.loop", signal: "c" },
        delivery: "steer",
        resume: false,
      })
      expect(h.synthetics[0]?.text).toContain("failed 4 times in a row")
      expect(h.asserted).toEqual([])
      expect(JSON.stringify(h.logs)).not.toContain(message)
    }),
  )

  it.effect("logs synthetic delivery failures without failing the hook or changing the result", () =>
    Effect.gen(function* () {
      const h = yield* run({ syntheticFails: true })
      const input = { pattern: "delivery-secret" }
      const result = text("private tool output")
      yield* emit(h, "grep", input, "delivery_1", result)
      yield* emit(h, "grep", input, "delivery_2", result)
      const third = completedEvent("grep", input, "delivery_3", result)
      yield* h.before(beforeEvent("grep", input, "delivery_3"))
      const exit = yield* Effect.exit(h.after(third))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(third).toMatchObject({ status: "completed", result })
      expect(h.synthetics).toHaveLength(1)
      const failed = h.logs.find((log) => log.message[0] === "doom loop synthetic warning delivery failed")
      expect(failed?.level).toBe("Warn")
      expect(failed?.message[1]).toMatchObject({
        sessionID,
        tool: "grep",
        signal: "a",
        sigHash: DoomLoopDetector.signature("grep", input),
      })
      expect(JSON.stringify(h.logs)).not.toContain("delivery-secret")
      expect(JSON.stringify(h.logs)).not.toContain("private tool output")
      expect(JSON.stringify(h.logs)).not.toContain("byte-identical")
    }),
  )

  it.effect("delivers Signal D as one soft-only synthetic warning", () =>
    Effect.gen(function* () {
      const h = yield* run()
      for (let i = 1; i <= 16; i++) {
        const input = { command: `cycle-command-${i}`, description: `changing description ${i}` }
        const result = text(i % 2 === 1 ? "cycle-alpha" : "cycle-beta\nsecond line")
        const event = completedEvent("shell", input, `cycle_${i}`, result)
        const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, `cycle_${i}`)))
        expect(Exit.isSuccess(exit)).toBe(true)
        yield* h.after(event)
        expect(event).toMatchObject({ status: "completed", result })
        expect(h.synthetics).toHaveLength(i >= 6 ? 1 : 0)
      }
      expect(h.synthetics[0]).toMatchObject({
        description: "Doom-loop detector warning: signal d",
        metadata: { source: "opencode.doom.loop", signal: "d" },
        delivery: "steer",
        resume: false,
      })
      expect(h.asserted).toEqual([])
      expect(h.interrupts()).toBe(0)
      expect(h.logs.find((log) => log.message[0] === "doom loop synthetic warning delivered")?.message[1]).toMatchObject({
        signal: "d",
      })
    }),
  )

  it.effect("routes background shells and questions through unobserved detection with isolated permission scopes", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { command: "nohup long-build &" }
      const running: Tool.Result = { content: [{ type: "text", text: "running" }], metadata: { status: "running" } }
      for (let i = 1; i <= 6; i++) {
        const exit = yield* emit(h, "shell", input, "bg", running)
        expect(Exit.isSuccess(exit)).toBe(true)
      }
      const sig = DoomLoopDetector.signature("shell", input)
      // The same-message guard asks once at the 3rd emission, independently of output accounting.
      expect(h.asserted.map((input) => input.resources)).toEqual([[`shell:${sig}:repeat`]])
      const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, "bg")))
      expect(Exit.isSuccess(exit)).toBe(true)
      const exit8 = yield* Effect.exit(h.before(beforeEvent("shell", input, "bg")))
      expect(Exit.isSuccess(exit8)).toBe(true)
      // The unobserved tier asks once at the 7th emission. Per-signal resource and save suffixes
      // keep an "always" answer scoped to the prompt the user actually approved.
      expect(h.asserted.map((input) => input.resources)).toEqual([
        [`shell:${sig}:repeat`],
        [`shell:${sig}:unobserved`],
      ])
      expect(h.asserted.map((input) => input.save)).toEqual([
        [`shell:${sig}:repeat`],
        [`shell:${sig}:unobserved`],
      ])
      // The six background receipts fed none of A/B/C: foreground calls of the same tool with
      // identical output now feed A normally and warn at the 3rd accounting.
      const foreground = "build finished\nwith output\nin three lines"
      for (let i = 9; i <= 10; i++) {
        const exitN = yield* emit(h, "shell", input, `bg_${i}`, text(foreground))
        expect(Exit.isSuccess(exitN)).toBe(true)
      }
      const third = completedEvent("shell", input, "bg_11", text(foreground))
      yield* h.before(beforeEvent("shell", input, "bg_11"))
      yield* h.after(third)
      expect(third).toMatchObject({ status: "completed", result: text(foreground) })
      expect(h.synthetics).toHaveLength(1)
      expect(h.synthetics[0]?.metadata).toMatchObject({ signal: "a" })
      expect(h.asserted).toHaveLength(2)

      const h3 = yield* run()
      for (let i = 1; i <= 6; i++) {
        const exitN = yield* emit(h3, "shell", input, `cross_${i}`, running)
        expect(Exit.isSuccess(exitN)).toBe(true)
      }
      expect(h3.asserted).toEqual([])
      const cross = yield* Effect.exit(h3.before(beforeEvent("shell", input, "cross_7")))
      expect(Exit.isSuccess(cross)).toBe(true)
      expect(h3.asserted.map((input) => input.resources)).toEqual([[`shell:${sig}:unobserved`]])

      const h2 = yield* run()
      const questionInput = { question: "Continue?" }
      for (let i = 1; i <= 6; i++) {
        const exitN = yield* emit(h2, "question", questionInput, `q_${i}`, text("approved"))
        expect(Exit.isSuccess(exitN)).toBe(true)
      }
      expect(h2.asserted).toEqual([])
      const questionExit = yield* Effect.exit(h2.before(beforeEvent("question", questionInput, "q_7")))
      expect(Exit.isSuccess(questionExit)).toBe(true)
      expect(h2.asserted).toHaveLength(1)
      const questionSig = DoomLoopDetector.signature("question", questionInput)
      expect(h2.asserted[0]?.resources).toEqual([`question:${questionSig}:unobserved`])
      expect(h2.asserted[0]?.save).toEqual([`question:${questionSig}:unobserved`])
    }),
  )

  it.effect("skips the outer execute call entirely", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { task: "run tests" }
      for (let i = 1; i <= 3; i++) {
        const exit = yield* emit(h, "execute", input, "exec_msg", text("executed"))
        expect(Exit.isSuccess(exit)).toBe(true)
      }
      expect(h.asserted).toEqual([])
      // The identical receipts of the skipped calls fed no detector: a fresh foreground tool
      // sequence reaches its own block tier exactly on schedule.
      const input2 = { command: "git status" }
      const out2 = "on branch main\nnothing to commit\nclean tree"
      for (let i = 1; i <= 6; i++) {
        yield* emit(h, "shell", input2, `post_${i}`, text(out2))
      }
      expect(h.asserted).toEqual([])
      const exit = yield* Effect.exit(h.before(beforeEvent("shell", input2, "post_7")))
      expect(Exit.isSuccess(exit)).toBe(true)
      // The A block tier fired exactly at the 7th shell emission — the skipped execute
      // receipts fed none of the counters.
      expect(h.asserted).toHaveLength(1)
      expect(h.asserted[0]?.resources).toEqual([`shell:${DoomLoopDetector.signature("shell", input2)}`])
    }),
  )

  it.effect("asks once at the circuit tier, then interrupts and stays sticky after denial", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { command: "probe" }
      // Raw output changes every call (so A never blocks) while the normalized lines stay
      // identical (so every call after the first is zero-gain for B).
      const out = (i: number) => `probe ${i}\nstatic line one\nstatic line two`
      for (let i = 1; i <= 13; i++) {
        const exit = yield* emit(h, "shell", input, `ci_${i}`, text(out(i)))
        expect(Exit.isSuccess(exit)).toBe(true)
      }
      h.setOutcome(() => Effect.fail(new Tool.Error({ message: "Permission denied: doom_loop" })))
      const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, "ci_14")))
      const error = findToolError(exit)
      expect(error).toBeInstanceOf(Tool.Error)
      expect(error?.message).toContain("Stop making tool calls entirely")
      // The denied circuit asks once through doom_loop, then becomes sticky without re-asking.
      expect(h.asserted).toHaveLength(1)
      expect(h.asserted[0]?.resources).toEqual([
        `shell:${DoomLoopDetector.signature("shell", input)}${DoomLoopDetector.resourceSuffix.circuit}`,
      ])
      yield* settle(() => h.interrupts() === 1)
      // A retry during circuit hits the same hard stop and never reaches the repeat guard.
      const retry = yield* Effect.exit(h.before(beforeEvent("shell", input, "ci_14")))
      expect(findToolError(retry)?.message).toContain("Stop making tool calls entirely")
      expect(h.asserted).toHaveLength(1)
      yield* settle(() => h.interrupts() === 2)
    }),
  )

  it.effect("resets B and lets the run continue when the circuit ask is allowed", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { command: "probe" }
      const out = (i: number) => `probe ${i}\nstatic line one\nstatic line two`
      for (let i = 1; i <= 13; i++) {
        yield* emit(h, "shell", input, `al_${i}`, text(out(i)))
      }
      // Default outcome allows the circuit ask: no interrupt, and B resets so the run continues.
      const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, "al_14")))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toHaveLength(1)
      const next = yield* Effect.exit(h.before(beforeEvent("shell", input, "al_15")))
      expect(Exit.isSuccess(next)).toBe(true)
    }),
  )

  it.effect("returns a host-wrapped CorrectedError as feedback without a sticky stop", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { command: "probe" }
      const out = (i: number) => `probe ${i}\nstatic line one\nstatic line two`
      for (let i = 1; i <= 13; i++) {
        yield* emit(h, "shell", input, `ce_${i}`, text(out(i)))
      }
      // The host wraps CorrectedError into Tool.Error with the correction in `.error`: it must
      // return as feedback, not as a sticky stop (no KV circuit, no interrupt).
      h.setOutcome(() =>
        Effect.fail(
          new Tool.Error({
            message: "Use staging instead",
            error: new Permission.CorrectedError({ feedback: "Use staging instead" }),
          }),
        ),
      )
      const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, "ce_14")))
      expect(Exit.isSuccess(exit)).toBe(false)
      expect(h.interrupts()).toBe(0)
    }),
  )

  it.effect("re-arms the circuit breaker only on real user messages, not synthetic ones", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { command: "probe" }
      const out = (i: number) => `probe ${i}\nstatic line one\nstatic line two`
      for (let i = 1; i <= 13; i++) {
        yield* emit(h, "shell", input, `ev_${i}`, text(out(i)))
      }
      h.setOutcome(() => Effect.fail(new Tool.Error({ message: "Permission denied: doom_loop" })))
      const circuits = () =>
        Effect.gen(function* () {
          const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, "ev_live")))
          return findToolError(exit)?.message.includes("Stop making tool calls entirely") === true
        })
      expect(yield* circuits()).toBe(true)
      // A synthetic inbox item (our own injection channel) must not re-arm the breaker, even when delivered.
      yield* h.publish(
        inboxEnqueued({ type: "synthetic", payload: { text: "keep going" }, delivery: "steer" }, "msg_inb_syn"),
      )
      yield* h.publish(inboxDelivered("msg_inb_syn"))
      expect(yield* circuits()).toBe(true)
      // Enqueueing a queued user prompt mid-turn must NOT re-arm while parked; promotion (`delivered`) does.
      yield* h.publish(
        inboxEnqueued({ type: "user", payload: { text: "stop that" }, delivery: "queue" }, "msg_inb_user"),
      )
      expect(yield* circuits()).toBe(true)
      yield* h.publish(inboxDelivered("msg_inb_user"))
      const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, "ev_live")))
      expect(Exit.isSuccess(exit)).toBe(true)
    }),
  )

  it.effect("maps step.ended file changes to a bStreak reset", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { command: "git status" }
      const seed = "fresh seed\nstatic one\nstatic two\nstatic three"
      const zero = "static one\nstatic two\nstatic three"
      // Seed the line store, then climb to bStreak 2 with zero-gain calls.
      yield* emit(h, "shell", input, "sf_1", text(seed))
      yield* emit(h, "shell", input, "sf_2", text(zero))
      yield* emit(h, "shell", input, "sf_3", text(zero))
      // A real file change resets the streak: the next zero-gain call stays silent.
      yield* h.publish(stepEnded(["src/a.ts"]))
      const calm = completedEvent("shell", input, "sf_4", text(zero))
      yield* h.before(beforeEvent("shell", input, "sf_4"))
      yield* h.after(calm)
      expect(h.synthetics.map((item) => item.metadata?.signal)).toEqual(["a"])
      // An empty file list is not a file change: the streak keeps climbing and warns at 3.
      const h2 = yield* run()
      yield* emit(h2, "shell", input, "se_1", text(seed))
      yield* emit(h2, "shell", input, "se_2", text(zero))
      yield* emit(h2, "shell", input, "se_3", text(zero))
      yield* h2.publish(stepEnded([]))
      const warned = completedEvent("shell", input, "se_4", text(zero))
      yield* h2.before(beforeEvent("shell", input, "se_4"))
      yield* h2.after(warned)
      expect(h2.synthetics).toHaveLength(1)
      expect(h2.synthetics[0]?.text).toContain("no new information")
    }),
  )

  it.effect("zeroes A streaks when compaction ends", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      for (let i = 1; i <= 3; i++) {
        yield* emit(h, "grep", input, `cp_${i}`, text(out))
      }
      yield* h.publish(compactionEnded)
      // A's streak was zeroed: three identical emissions after compaction warn again at the
      // 3rd accounting instead of moving towards the block tier.
      yield* emit(h, "grep", input, "cp2_1", text(out))
      yield* emit(h, "grep", input, "cp2_2", text(out))
      expect(h.asserted).toEqual([])
      const third = completedEvent("grep", input, "cp2_3", text(out))
      yield* h.before(beforeEvent("grep", input, "cp2_3"))
      yield* h.after(third)
      expect(third).toMatchObject({ status: "completed", result: text(out) })
      expect(h.synthetics).toHaveLength(2)
      expect(h.synthetics[1]?.metadata).toMatchObject({ signal: "a" })
      expect(h.asserted).toEqual([])
    }),
  )

  it.effect("tightens the line store to the newest 1000 lines when an execution ends", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { command: "flood" }
      const flood = Array.from({ length: 1100 }, (_, i) => lineTag(i)).join("\n")
      yield* emit(h, "shell", input, "tn_1", text(flood))
      yield* h.publish(executionSucceeded(sessionID))
      // The execution-end tighten evicted the oldest lines: re-emitting only those reads as
      // novel again, so three identical accountings stay silent. Without the tighten the third
      // zero-gain accounting would warn "no new information".
      const old = [lineTag(0), lineTag(1), lineTag(2)].join("\n")
      for (let i = 2; i <= 4; i++) {
        const event = completedEvent("shell", input, `tn_${i}`, text(old))
        yield* h.before(beforeEvent("shell", input, `tn_${i}`))
        yield* h.after(event)
      }
      expect(h.synthetics.map((item) => item.metadata?.signal)).toEqual(["a"])
    }),
  )

  it.effect("tightens the folded line store to the newest 1000 lines, matching the live steady state", () =>
    Effect.gen(function* () {
      const flood = Array.from({ length: 1100 }, (_, i) => lineTag(i)).join("\n")
      const state = DoomLoopDetector.state()
      DoomLoopFold.fold(state, [foldedCall("fold_tn_1", "shell", { command: "flood" }, flood)])
      expect(state.lines.order.length).toBe(1000)
      expect(state.lines.set.size).toBe(1000)
      expect(state.lines.order[0]).toBe(DoomLoopDetector.fnv64(lineTag(100)))
    }),
  )

  it.effect("evicts the least recently touched session past the cap and re-folds it from history", () =>
    Effect.gen(function* () {
      const sesA = Session.ID.make("ses_lru_a")
      const sesB = Session.ID.make("ses_lru_b")
      const sesC = Session.ID.make("ses_lru_c")
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      const h = yield* run({
        histories: { [sesA]: [foldedCall("lru_a1", "grep", input, out), foldedCall("lru_a2", "grep", input, out)] },
        maxTrackedSessions: 2,
      })
      // A folds its two historical calls; the third identical accounting warns.
      const a3 = completedEvent("grep", input, "lru_a3", text(out), sesA)
      yield* h.before(beforeEvent("grep", input, "lru_a3", sesA))
      yield* h.after(a3)
      expect(h.synthetics).toHaveLength(1)
      expect(h.synthetics[0]?.metadata).toMatchObject({ signal: "a" })
      // B builds a live streak of two.
      yield* emit(h, "grep", { pattern: "b" }, "lru_b1", text("b one"), sesB)
      yield* emit(h, "grep", { pattern: "b" }, "lru_b2", text("b one"), sesB)
      // C's first touch pushes the map past the cap and evicts A, the oldest entry.
      yield* emit(h, "grep", { pattern: "c" }, "lru_c1", text("c one"), sesC)
      // B was touched after A and survives: its third identical accounting warns.
      const b3 = completedEvent("grep", { pattern: "b" }, "lru_b3", text("b one"), sesB)
      yield* h.before(beforeEvent("grep", { pattern: "b" }, "lru_b3", sesB))
      yield* h.after(b3)
      expect(h.synthetics).toHaveLength(2)
      // A re-folds from history on its next touch: the rebuilt streak of two plus this
      // accounting warns at three — a continued live streak would be four and stay silent.
      const a4 = completedEvent("grep", input, "lru_a4", text(out), sesA)
      yield* h.before(beforeEvent("grep", input, "lru_a4", sesA))
      yield* h.after(a4)
      expect(h.synthetics).toHaveLength(3)
    }),
  )

  it.effect("keeps a tripped breaker across a cache eviction via plugin KV", () =>
    Effect.gen(function* () {
      const sesA = Session.ID.make("ses_lru_circuit_a")
      const sesB = Session.ID.make("ses_lru_circuit_b")
      const sesC = Session.ID.make("ses_lru_circuit_c")
      const h = yield* run({ maxTrackedSessions: 2 })
      const input = { command: "probe" }
      const out = (i: number) => `probe ${i}\nstatic line one\nstatic line two`
      for (let i = 1; i <= 13; i++) {
        yield* emit(h, "shell", input, `lc_${i}`, text(out(i)), sesA)
      }
      // A denied circuit trips the sticky stop.
      h.setOutcome(() => Effect.fail(new Tool.Error({ message: "Permission denied: doom_loop" })))
      const tripped = yield* Effect.exit(h.before(beforeEvent("shell", input, "lc_14", sesA)))
      expect(findToolError(tripped)?.message).toContain("Stop making tool calls entirely")
      yield* settle(() => h.interrupts() === 1)
      // Two other sessions push A out of the cache.
      yield* emit(h, "grep", { pattern: "b" }, "lc_b1", text("b one"), sesB)
      yield* emit(h, "grep", { pattern: "c" }, "lc_c1", text("c one"), sesC)
      // A's in-memory entry is gone, but the breaker survives in KV: the re-folded state still
      // hard-stops the next call.
      const again = yield* Effect.exit(h.before(beforeEvent("shell", input, "lc_15", sesA)))
      expect(findToolError(again)?.message).toContain("Stop making tool calls entirely")
      expect(h.asserted).toHaveLength(1)
      yield* settle(() => h.interrupts() === 2)
    }),
  )

  it.effect("folds durable history into A, strips injected warnings, and challenges the 7th emission", () =>
    Effect.gen(function* () {
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      // A restarted process has done no live accounting. The 3rd historical call carried the
      // injected A warning, which the fold must strip to rebuild the same streak as live hashing.
      const history = Array.from({ length: 6 }, (_, i) =>
        foldedCall(`a_${i}`, "grep", input, out, i === 2 ? DoomLoopDetector.copy.warnA("grep", 3) : undefined),
      )
      const h = yield* run({ history })
      const exit = yield* Effect.exit(h.before(beforeEvent("grep", input, "fold_a_7")))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toHaveLength(1)
      expect(h.asserted[0]?.resources).toEqual([`grep:${DoomLoopDetector.signature("grep", input)}`])
    }),
  )

  it.effect("folds partial and alerted short-output cycles consistently", () =>
    Effect.gen(function* () {
      const history = (length: number, prefix: string) =>
        Array.from({ length }, (_, i) =>
          foldedCall(
            `${prefix}_${i}`,
            "shell",
            { command: `${prefix}-command-${i}` },
            i % 2 === 0 ? "alpha" : "beta",
          ),
        )
      const partial = yield* run({ history: history(5, "fold_cycle_partial") })
      const result = text("beta")
      const sixth = completedEvent("shell", { command: "fold-cycle-live" }, "fold_cycle_live_6", result)
      yield* partial.before(beforeEvent("shell", { command: "fold-cycle-live" }, "fold_cycle_live_6"))
      yield* partial.after(sixth)
      expect(sixth).toMatchObject({ status: "completed", result })
      expect(partial.synthetics).toHaveLength(1)
      expect(partial.synthetics[0]?.metadata).toMatchObject({ signal: "d" })

      const complete = yield* run({ history: history(6, "fold_cycle_complete") })
      yield* emit(complete, "shell", { command: "fold-cycle-complete-live" }, "fold_cycle_live_7", text("alpha"))
      expect(complete.synthetics).toEqual([])
      expect(complete.asserted).toEqual([])
    }),
  )

  it.effect("folds durable failures into C so the next failure warns at the 4th accounting", () =>
    Effect.gen(function* () {
      const input = { filePath: "a.ts", oldString: "x" }
      const history = Array.from({ length: 3 }, (_, i) =>
        foldedFailure(`c_${i}`, "edit", input, "String not found in document"),
      )
      const h = yield* run({ history })
      const event = errorEvent("edit", input, "fold_c_4", new Tool.Error({ message: "String not found in document" }))
      yield* h.before(beforeEvent("edit", input, "fold_c_4"))
      yield* h.after(event)
      expect(event.error.message).toBe("String not found in document")
      expect(h.synthetics).toHaveLength(1)
      expect(h.synthetics[0]?.metadata).toMatchObject({ signal: "c" })
    }),
  )

  it.effect("skips blocked and declined calls persisted as error parts when folding", () =>
    Effect.gen(function* () {
      const input = { filePath: "a.ts", oldString: "x" }
      // Six before-hook rejections (marked) plus two declines: none executed, none may feed C.
      const history = [
        ...Array.from({ length: 6 }, (_, i) =>
          foldedFailure(`blk_${i}`, "edit", input, DoomLoopDetector.copy.blockA("edit", 6 + i), {
            metadata: { doom_loop: "blocked" },
          }),
        ),
        foldedFailure("dec_1", "edit", input, "The user declined this tool call", { type: "aborted" }),
        foldedFailure("dec_2", "edit", input, "The user declined this tool call", { type: "aborted" }),
      ]
      const h = yield* run({ history })
      // Had the fold counted them, C would already sit past the block tier and this call — with
      // the same arguments — would be challenged before executing.
      const exit = yield* Effect.exit(h.before(beforeEvent("edit", input, "sk_probe")))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toEqual([])
      // Real failures count from zero: the first three stay silent, the fourth warns.
      for (let i = 1; i <= 3; i++) {
        const event = errorEvent("edit", input, `sk_f${i}`, new Tool.Error({ message: "String not found in document" }))
        yield* h.before(beforeEvent("edit", input, `sk_f${i}`))
        yield* h.after(event)
        expect(event.error.message).toBe("String not found in document")
      }
      const fourth = errorEvent("edit", input, "sk_f4", new Tool.Error({ message: "String not found in document" }))
      yield* h.before(beforeEvent("edit", input, "sk_f4"))
      yield* h.after(fourth)
      expect(fourth.error.message).toBe("String not found in document")
      expect(h.synthetics).toHaveLength(1)
      expect(h.synthetics[0]?.metadata).toMatchObject({ signal: "c" })
    }),
  )

  it.effect("strips the injected C warning from folded failures so the block tier stays on schedule", () =>
    Effect.gen(function* () {
      const input = { filePath: "a.ts", oldString: "x" }
      const failure = "String not found in document"
      // Five consecutive failures; the 4th carried the C warning in its persisted message.
      const history = Array.from({ length: 5 }, (_, i) =>
        foldedFailure(
          `cw_${i}`,
          "edit",
          input,
          i === 3 ? `${failure}${DoomLoopDetector.injectedFailureSuffix("edit")}` : failure,
        ),
      )
      const h = yield* run({ history })
      // The rebuilt streak is 5: the 6th accounting stays silent (the warning fired only at 4)...
      const event = errorEvent("edit", input, "cw_6", new Tool.Error({ message: failure }))
      yield* h.before(beforeEvent("edit", input, "cw_6"))
      yield* h.after(event)
      expect(event.error.message).toBe(failure)
      // ...and the next emission hits the C block tier exactly on schedule. Had the injected
      // warning been hashed, the rebuilt streak would be 2 and this block would be lost.
      const exit = yield* Effect.exit(h.before(beforeEvent("edit", input, "cw_7")))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toHaveLength(1)
      expect(h.asserted[0]?.action).toBe("doom_loop")
      expect(h.asserted[0]?.resources).toEqual([
        `edit:${DoomLoopDetector.signature("edit", input)}${DoomLoopDetector.resourceSuffix.c}`,
      ])
    }),
  )

  it.effect("folds the same three-segment C window across user history and challenges the next retry", () =>
    Effect.gen(function* () {
      const input = { filePath: "a.ts", oldString: "missing" }
      const user = (id: string) =>
        SessionMessage.User.make({
          id: SessionMessage.ID.make(id),
          type: "user",
          text: "continue",
          time: { created: foldedAt },
        })
      const batch = (segment: number) =>
        Array.from({ length: 3 }, (_, i) => foldedFailure(`fold_window_${segment}_${i}`, "edit", input, "String not found"))
      const history = [...batch(0), user("msg_fold_window_user_1"), ...batch(1), user("msg_fold_window_user_2"), ...batch(2)]
      const h = yield* run({ history })
      yield* Effect.exit(h.before(beforeEvent("edit", input, "fold_window_live_1")))
      expect(h.asserted).toHaveLength(1)
      const sig = DoomLoopDetector.signature("edit", input)
      expect(h.asserted[0]?.resources).toEqual([`edit:${sig}:c`])
    }),
  )

  it.effect("folds user-history eviction without resurrecting segment 0", () =>
    Effect.gen(function* () {
      const input = { filePath: "a.ts", oldString: "missing" }
      const user = (id: string) =>
        SessionMessage.User.make({
          id: SessionMessage.ID.make(id),
          type: "user",
          text: "continue",
          time: { created: foldedAt },
        })
      const history = [
        ...Array.from({ length: 3 }, (_, i) => foldedFailure(`fold_evict_${i}`, "edit", input, "String not found")),
        user("msg_fold_evict_user_1"),
        user("msg_fold_evict_user_2"),
        user("msg_fold_evict_user_3"),
      ]
      const h = yield* run({ history })
      yield* Effect.exit(h.before(beforeEvent("edit", input, "fold_evict_live_1")))
      expect(h.asserted).toHaveLength(0)
    }),
  )

  it.effect("advances from folded history when a new live user message arrives", () =>
    Effect.gen(function* () {
      const input = { filePath: "a.ts", oldString: "missing" }
      const user = (id: string) =>
        SessionMessage.User.make({
          id: SessionMessage.ID.make(id),
          type: "user",
          text: "continue",
          time: { created: foldedAt },
        })
      const history = [
        ...Array.from({ length: 3 }, (_, i) => foldedFailure(`fold_then_live_${i}`, "edit", input, "String not found")),
        user("msg_fold_then_live_user_1"),
      ]
      const h = yield* run({ history })
      yield* h.publish(inboxEnqueued({ type: "user", payload: { text: "continue" }, delivery: "queue" }, "msg_fold_then_live_user_2"))
      yield* h.publish(inboxDelivered("msg_fold_then_live_user_2"))
      yield* h.before(beforeEvent("edit", input, "fold_then_live_call_1"))
      yield* h.after(errorEvent("edit", input, "fold_then_live_call_1", new Tool.Error({ message: "String not found" })))
      yield* h.publish(inboxEnqueued({ type: "user", payload: { text: "continue" }, delivery: "queue" }, "msg_fold_then_live_user_3"))
      yield* h.publish(inboxDelivered("msg_fold_then_live_user_3"))
      yield* Effect.exit(h.before(beforeEvent("edit", input, "fold_then_live_call_2")))
      expect(h.asserted).toHaveLength(0)
    }),
  )

  it.effect("folds background shell receipts into the unobserved layer but ignores user shell messages", () =>
    Effect.gen(function* () {
      const input = { command: "nohup long-build &" }
      const history = [
        foldedBackgroundShell("u_1", input),
        foldedUserShell("u_1", "ls"),
        foldedBackgroundShell("u_2", input),
        foldedUserShell("u_2", "pwd"),
        foldedBackgroundShell("u_3", input),
        foldedUserShell("u_3", "git status"),
      ]
      const h = yield* run({ history })
      const running: Tool.Result = { content: [{ type: "text", text: "running" }], metadata: { status: "running" } }
      // The fold counted only the three model receipts: two more stay under the prompt tier.
      for (let i = 4; i <= 5; i++) {
        const exit = yield* emit(h, "shell", input, `fu_${i}`, running)
        expect(Exit.isSuccess(exit)).toBe(true)
      }
      expect(h.asserted).toEqual([])
      // The sixth accounting arms the one-time prompt, which fires at the next emission.
      yield* emit(h, "shell", input, "fu_6", running)
      const exit = yield* Effect.exit(h.before(beforeEvent("shell", input, "fu_7")))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toHaveLength(1)
      const sig = DoomLoopDetector.signature("shell", input)
      expect(h.asserted[0]?.resources).toEqual([`shell:${sig}:unobserved`])
    }),
  )

  it.effect("falls back to a fresh state when the history read fails", () =>
    Effect.gen(function* () {
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      // This history would rebuild a block-tier streak, but the read fails: detection restarts
      // from zero rather than failing the tool call.
      const history = Array.from({ length: 6 }, (_, i) => foldedCall(`f_${i}`, "grep", input, out))
      const h = yield* run({ history, contextFails: true })
      for (let i = 1; i <= 6; i++) {
        const exit = yield* emit(h, "grep", input, `ff_${i}`, text(out))
        expect(Exit.isSuccess(exit)).toBe(true)
      }
      expect(h.asserted).toEqual([])
      const exit = yield* Effect.exit(h.before(beforeEvent("grep", input, "ff_7")))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toHaveLength(1)
    }),
  )

  it.effect("persists the circuit breaker across a restart and re-arms on a real user message", () =>
    Effect.gen(function* () {
      const storage = new Map<string, Schema.Json>()
      const h1 = yield* run({ storage })
      const input = { command: "probe" }
      // Raw output changes every call (A never blocks) while the normalized lines stay identical
      // (every call after the first is zero-gain for B).
      const out = (i: number) => `probe ${i}\nstatic line one\nstatic line two`
      for (let i = 1; i <= 13; i++) {
        yield* emit(h1, "shell", input, `rs_${i}`, text(out(i)))
      }
      h1.setOutcome(() => Effect.fail(new Tool.Error({ message: "Permission denied: doom_loop" })))
      const tripped = yield* Effect.exit(h1.before(beforeEvent("shell", input, "rs_14")))
      expect(findToolError(tripped)?.message).toContain("Stop making tool calls entirely")
      yield* settle(() => h1.interrupts() === 1)
      expect(storage.has(`circuit:${sessionID}`)).toBe(true)
      // A restarted process (fresh plugin, same durable KV) restores the breaker with no history
      // at all: the very first call is hard-stopped again.
      const h2 = yield* run({ storage })
      const blocked = yield* Effect.exit(h2.before(beforeEvent("shell", input, "rs_15")))
      expect(findToolError(blocked)?.message).toContain("Stop making tool calls entirely")
      yield* settle(() => h2.interrupts() === 1)
      // A real user message re-arms the breaker in both the state and the durable key upon delivery.
      yield* h2.publish(inboxEnqueued({ type: "user", payload: { text: "stop that" }, delivery: "queue" }, "msg_inb_rs"))
      expect(storage.has(`circuit:${sessionID}`)).toBe(true)
      yield* h2.publish(inboxDelivered("msg_inb_rs"))
      yield* settle(() => !storage.has(`circuit:${sessionID}`))
      const exit = yield* Effect.exit(h2.before(beforeEvent("shell", input, "rs_16")))
      expect(Exit.isSuccess(exit)).toBe(true)
    }),
  )

  it.effect("keeps active-turn loop counters intact while a queued user prompt is parked or cancelled, resetting only on delivery", () =>
    Effect.gen(function* () {
      const h = yield* run()
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      for (let i = 1; i <= 5; i++) {
        yield* emit(h, "grep", input, `qd_${i}`, text(out))
      }
      // User submits a queued message while Turn 1 is still executing, then cancels it: Turn 1's A streak stays 5.
      yield* h.publish(
        inboxEnqueued({ type: "user", payload: { text: "wait" }, delivery: "queue" }, "msg_inb_cancelled"),
      )
      yield* h.publish(inboxCancelled("msg_inb_cancelled"))
      // User submits another queued message that stays parked in the inbox while Turn 1 continues.
      yield* h.publish(
        inboxEnqueued({ type: "user", payload: { text: "do something else next" }, delivery: "queue" }, "msg_inb_parked"),
      )
      yield* emit(h, "grep", input, "qd_6", text(out))
      // Call 7 on Turn 1 must STILL be challenged by Signal A because msg_inb_parked has not been delivered yet.
      const challenged = yield* Effect.exit(h.before(beforeEvent("grep", input, "qd_7")))
      expect(Exit.isSuccess(challenged)).toBe(true)
      expect(h.asserted).toHaveLength(1)
      expect(h.asserted[0]?.metadata).toMatchObject({ signal: "a", count: 6 })
      // Turn 2 begins and promotes msg_inb_parked: A resets cleanly so the next call is unchallenged.
      yield* h.publish(inboxDelivered("msg_inb_parked"))
      const fresh = yield* Effect.exit(h.before(beforeEvent("grep", input, "qd_8")))
      expect(Exit.isSuccess(fresh)).toBe(true)
      expect(h.asserted).toHaveLength(1)
    }),
  )

  it.effect("resolves pre-restart or evicted inbox deliveries from projected session context and fails safe on context errors", () =>
    Effect.gen(function* () {
      const userProjected = SessionMessage.User.make({
        id: SessionMessage.ID.make("msg_inb_pre_restart_user"),
        type: "user",
        text: "resume after restart",
        time: { created: foldedAt },
      })
      const syntheticProjected = SessionMessage.Synthetic.make({
        id: SessionMessage.ID.make("msg_inb_pre_restart_syn"),
        type: "synthetic",
        text: "automated reminder",
        time: { created: foldedAt },
      })
      const storage = new Map<string, Schema.Json>([[`circuit:${sessionID}`, true]])
      const h = yield* run({
        storage,
        maxTrackedInbox: 1,
        history: [userProjected, syntheticProjected],
      })
      const input = { command: "probe" }
      const blocked = yield* Effect.exit(h.before(beforeEvent("shell", input, "pr_1")))
      expect(findToolError(blocked)?.message).toContain("Stop making tool calls entirely")
      // Delivering a pre-restart synthetic message (never seen in pendingInbox) must NOT re-arm the breaker.
      yield* h.publish(inboxDelivered("msg_inb_pre_restart_syn"))
      expect(storage.has(`circuit:${sessionID}`)).toBe(true)
      // Delivering a pre-restart user message resolves `type === "user"` from session.context and re-arms.
      yield* h.publish(inboxDelivered("msg_inb_pre_restart_user"))
      yield* settle(() => !storage.has(`circuit:${sessionID}`))
      expect(Exit.isSuccess(yield* Effect.exit(h.before(beforeEvent("shell", input, "pr_2"))))).toBe(true)

      // Eviction past maxTrackedInbox=1 falls back to session.context without losing the user reset.
      const evictedUser = SessionMessage.User.make({
        id: SessionMessage.ID.make("msg_inb_evicted_user"),
        type: "user",
        text: "evicted but projected",
        time: { created: foldedAt },
      })
      const hEvict = yield* run({ maxTrackedInbox: 1, history: [evictedUser] })
      const grepInput = { pattern: "TODO", path: "src" }
      const grepOut = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      for (let i = 1; i <= 6; i++) {
        yield* emit(hEvict, "grep", grepInput, `evc_${i}`, text(grepOut))
      }
      yield* hEvict.publish(
        inboxEnqueued({ type: "user", payload: { text: "first" }, delivery: "queue" }, "msg_inb_evicted_user"),
      )
      // Enqueue a second item with cap=1 to evict msg_inb_evicted_user from pendingInbox.
      yield* hEvict.publish(
        inboxEnqueued({ type: "synthetic", payload: { text: "second" }, delivery: "steer" }, "msg_inb_newer_syn"),
      )
      // The history fold already accounted msg_inb_evicted_user, so a late duplicate delivery must
      // not advance or reset counters twice: A's rebuilt streak stays at six and evc_7 is challenged.
      yield* hEvict.publish(inboxDelivered("msg_inb_evicted_user"))
      expect(Exit.isSuccess(yield* Effect.exit(hEvict.before(beforeEvent("grep", grepInput, "evc_7"))))).toBe(true)
      expect(hEvict.asserted).toHaveLength(1)
      expect(hEvict.asserted[0]?.resources[0]).toBe(`grep:${DoomLoopDetector.signature("grep", grepInput)}`)

      // If session.context fails on an unknown inboxID, log a warning and skip the reset safely.
      const storageFail = new Map<string, Schema.Json>([[`circuit:${sessionID}`, true]])
      const hFail = yield* run({ storage: storageFail, contextFails: true })
      yield* hFail.publish(inboxDelivered("msg_inb_unknown_ctx_fail"))
      expect(storageFail.has(`circuit:${sessionID}`)).toBe(true)
      yield* settle(() =>
        hFail.logs.some(
          (entry) =>
            entry.level === "Warn" &&
            entry.message[0] === "doom loop inbox delivery context read failed; skipping user reset",
        ),
      )
    }),
  )

  it.effect("clears session counters and the persisted circuit on session.deleted", () =>
    Effect.gen(function* () {
      const storage = new Map<string, Schema.Json>()
      const h = yield* run({ storage })
      const input = { pattern: "TODO", path: "src" }
      const out = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      for (let i = 1; i <= 6; i++) {
        yield* emit(h, "grep", input, `del_${i}`, text(out))
      }
      // Isolate the circuit setup from B's earlier zero-gain calls without clearing A.
      yield* h.publish(stepEnded(["src/a.ts"]))
      const circuitInput = { command: "probe" }
      const circuitOut = (i: number) => `probe ${i}\nstatic line one\nstatic line two`
      for (let i = 1; i <= 13; i++) {
        yield* emit(h, "shell", circuitInput, `dc_${i}`, text(circuitOut(i)))
      }
      h.setOutcome(() => Effect.fail(new Tool.Error({ message: "Permission denied: doom_loop" })))
      const tripped = yield* Effect.exit(h.before(beforeEvent("shell", circuitInput, "dc_14")))
      expect(findToolError(tripped)?.message).toContain("Stop making tool calls entirely")
      expect(storage.has(`circuit:${sessionID}`)).toBe(true)
      expect(h.asserted).toHaveLength(1)
      yield* h.publish(sessionDeleted(sessionID))
      yield* settle(() => !storage.has(`circuit:${sessionID}`))
      const delivered = h.synthetics.length
      // Deletion dropped both the entry and the persisted breaker: the 7th identical emission is
      // not challenged, and A restarts from zero so its 3rd new accounting warns again.
      const exit = yield* emit(h, "grep", input, "del_7", text(out))
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(h.asserted).toHaveLength(1)
      yield* emit(h, "grep", input, "del_8", text(out))
      const third = completedEvent("grep", input, "del_9", text(out))
      yield* h.before(beforeEvent("grep", input, "del_9"))
      yield* h.after(third)
      expect(third).toMatchObject({ status: "completed", result: text(out) })
      expect(h.synthetics).toHaveLength(delivered + 1)
      expect(h.synthetics.at(-1)?.metadata).toMatchObject({ signal: "a" })
      expect(h.asserted).toHaveLength(1)
    }),
  )
})

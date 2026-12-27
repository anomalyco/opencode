import { $ } from "bun"
import { describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Cause, Effect, Exit, Layer } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionHistory } from "@opencode/core/session/history"
import { SessionRevertPreview } from "@opencode/core/session/revert-preview"
import { toLLMMessages } from "@opencode/core/session/runner/to-llm-message"
import { SessionStep } from "@opencode/core/session/step-boundary"
import { Snapshot } from "@opencode/core/snapshot"
import { Money } from "@opencode/schema/money"
import { SessionTurn } from "@opencode/util/session-turn"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      CodeModeRepl.node,
      Job.node,
      SessionProjector.node,
      SessionInbox.node,
      Session.node,
      LocationServiceMap.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Global.node.replace(tempGlobalLayer),
      SessionExecution.node.replace(SessionExecution.noopLayer),
      offlineModels,
    ],
  ),
)

const model = { id: Model.ID.make("test-model"), providerID: Provider.ID.make("test-provider") }

/** Records the execution calls a retry makes, in order, so their sequence can be asserted. */
const calls: string[] = []
const itRetry = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      CodeModeRepl.node,
      Job.node,
      SessionProjector.node,
      SessionInbox.node,
      Session.node,
      LocationServiceMap.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Global.node.replace(tempGlobalLayer),
      SessionExecution.node.replace(
        Layer.mock(SessionExecution.Service, {
          active: Effect.succeed(new Set<Session.ID>()),
          isActive: () => Effect.succeed(false),
          interrupt: () => Effect.sync(() => calls.push("interrupt")).pipe(Effect.as(true)),
          awaitIdle: () => Effect.sync(() => calls.push("awaitIdle")),
          resume: () => Effect.sync(() => calls.push("resume")),
          poke: () => Effect.void,
          wake: () => Effect.void,
        }),
      ),
      offlineModels,
    ],
  ),
)

/**
 * Runs one inference step the way `SessionStep.attempt` records one: a start event carrying the
 * tree captured before the model ran, the tool calls it made, then an end event carrying the tree
 * it left and the paths between the two. `write` stands in for the tool work itself.
 */
const runStep = Effect.fnUntraced(function* (input: {
  readonly sessionID: Session.ID
  readonly tools?: readonly { readonly name: string; readonly input?: Record<string, unknown> }[]
  readonly text?: string
  readonly write?: Effect.Effect<void>
  /** A tool call that is started and never settled, as an interrupted step leaves one. */
  readonly unsettled?: string
}) {
  const bus = yield* Bus.Service
  const snapshots = yield* Snapshot.Service
  const assistantMessageID = SessionMessage.ID.create()
  const before = yield* snapshots.capture()
  if (!before) throw new Error("Initial snapshot missing")
  yield* bus.publish(SessionEvent.Step.Started, {
    sessionID: input.sessionID,
    assistantMessageID,
    agent: Agent.defaultID,
    model,
    snapshot: before,
    started: 0,
  })
  let call = 0
  for (const tool of input.tools ?? []) {
    const id = `call_${assistantMessageID}_${call++}`
    yield* bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID: input.sessionID,
      assistantMessageID,
      id,
      name: tool.name,
    })
    yield* bus.publish(SessionEvent.Tool.Called, {
      sessionID: input.sessionID,
      assistantMessageID,
      id,
      input: tool.input ?? {},
      executed: true,
    })
    yield* bus.publish(SessionEvent.Tool.Success, {
      sessionID: input.sessionID,
      assistantMessageID,
      id,
      content: [{ type: "text", text: "ok" }],
      executed: true,
    })
  }
  if (input.unsettled !== undefined) {
    const id = `call_${assistantMessageID}_pending`
    yield* bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID: input.sessionID,
      assistantMessageID,
      id,
      name: input.unsettled,
    })
    yield* bus.publish(SessionEvent.Tool.Called, {
      sessionID: input.sessionID,
      assistantMessageID,
      id,
      input: {},
      executed: true,
    })
  }
  if (input.text !== undefined) {
    yield* bus.publish(SessionEvent.Text.Started, {
      sessionID: input.sessionID,
      assistantMessageID,
      ordinal: 0,
    })
    yield* bus.publish(SessionEvent.Text.Ended, {
      sessionID: input.sessionID,
      assistantMessageID,
      ordinal: 0,
      text: input.text,
    })
  }
  if (input.write !== undefined) yield* input.write
  const after = yield* snapshots.capture()
  if (!after) throw new Error("Step snapshot missing")
  yield* bus.publish(SessionEvent.Step.Ended, {
    sessionID: input.sessionID,
    assistantMessageID,
    finish: "stop",
    cost: Money.USD.make(0.01),
    tokens: { input: 10, output: 5, reasoning: 0, cache: { read: 0, write: 0 } },
    snapshot: after,
    files: yield* snapshots.files({ from: before, to: after }),
  })
  return assistantMessageID
})

const project = Effect.fnUntraced(function* (files: Record<string, string>) {
  const tmp = yield* tmpdirScoped()
  const directory = path.join(tmp.path, "project")
  yield* Effect.promise(async () => {
    await fs.mkdir(directory)
    for (const [name, content] of Object.entries(files)) await Bun.write(path.join(directory, name), content)
    await $`git init -q`.cwd(directory).quiet()
    await $`git -c core.fsmonitor=false add .`.cwd(directory).quiet()
  })
  return directory
})

const read = (directory: string, name: string) => Effect.promise(() => Bun.file(path.join(directory, name)).text())
const writeFile = (directory: string, name: string, content: string) =>
  Effect.promise(() => Bun.write(path.join(directory, name), content).then(() => undefined))

/** Starts a session whose turn is open, so the steps the test records belong to one turn. */
const openTurn = Effect.fnUntraced(function* (directory: string) {
  const session = yield* Session.Service
  const database = yield* Database.Service
  const bus = yield* Bus.Service
  const created = yield* session.create({ location: { directory: AbsolutePath.make(directory) } })
  const prompt = yield* session.prompt({ sessionID: created.id, text: "Do the work", resume: false })
  yield* SessionInbox.promote(database.db, bus, created.id, "steer")
  return { created, prompt }
})

describe("inference step boundaries", () => {
  it.live("numbers one step per assistant message, counted within its turn", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "a\n" })
      const session = yield* Session.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const { created } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        const first = yield* runStep({ sessionID: created.id, tools: [{ name: "read" }] })
        const second = yield* runStep({ sessionID: created.id, tools: [{ name: "read" }, { name: "grep" }] })
        return { first, second }
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      const positions = yield* SessionStep.ordinals(database.db, created.id)
      expect(positions.get(ids.first)).toEqual({ ordinal: 1, turn: 1, total: 2 })
      expect(positions.get(ids.second)).toEqual({ ordinal: 2, turn: 1, total: 2 })
      expect(yield* SessionStep.latest(database.db, created.id)).toBe(ids.second)

      // A second prompt after the session goes idle opens turn 2.
      yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID: created.id })
      yield* session.prompt({ sessionID: created.id, text: "More", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")
      const third = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({ sessionID: created.id, text: "done" })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))
      const later = yield* SessionStep.ordinals(database.db, created.id)
      expect(later.get(ids.second)).toEqual({ ordinal: 2, turn: 1, total: 2 })
      expect(later.get(third)).toEqual({ ordinal: 1, turn: 2, total: 1 })
    }),
  )

  test("numbers the same way from a client's message list as from the database", () => {
    // The TUI reduces the client's own message list; both call SessionTurn.steps, so this pins the
    // contract that makes the highlighted step and the reverted step the same unit.
    const messages = [
      { id: "msg_1", type: "user" },
      { id: "msg_2", type: "assistant" },
      { id: "msg_3", type: "assistant" },
      { id: "msg_4", type: "idle" },
      { id: "msg_5", type: "user" },
      { id: "msg_6", type: "assistant" },
    ]
    expect([...SessionTurn.steps(messages)]).toEqual([
      ["msg_2", { ordinal: 1, turn: 1, total: 2 }],
      ["msg_3", { ordinal: 2, turn: 1, total: 2 }],
      ["msg_6", { ordinal: 1, turn: 2, total: 1 }],
    ])
    // A steered prompt stays in the turn it arrived during.
    expect([
      ...SessionTurn.steps([
        { id: "msg_1", type: "user" },
        { id: "msg_2", type: "assistant" },
        { id: "msg_3", type: "user" },
        { id: "msg_4", type: "assistant" },
        { id: "msg_5", type: "idle" },
      ]),
    ]).toEqual([
      ["msg_2", { ordinal: 1, turn: 1, total: 2 }],
      ["msg_4", { ordinal: 2, turn: 1, total: 2 }],
    ])
    // Without any idle marker the history predates them, so each prompt opens a turn.
    expect([
      ...SessionTurn.steps([
        { id: "msg_1", type: "user" },
        { id: "msg_2", type: "assistant" },
        { id: "msg_3", type: "user" },
        { id: "msg_4", type: "assistant" },
      ]),
    ]).toEqual([
      ["msg_2", { ordinal: 1, turn: 1, total: 1 }],
      ["msg_4", { ordinal: 1, turn: 2, total: 1 }],
    ])
  })

  test("summarizes a step from its own recorded parts, without a model request", () => {
    expect(SessionTurn.summarize({ content: [{ type: "tool", name: "read" }, { type: "tool", name: "read" }] })).toBe(
      "read ×2",
    )
    expect(
      SessionTurn.summarize({ content: [{ type: "tool", name: "edit" }, { type: "tool", name: "shell" }] }),
    ).toBe("edit, shell")
    expect(SessionTurn.summarize({ content: [{ type: "text", text: "All done.\nMore detail." }] })).toBe("All done.")
    expect(SessionTurn.summarize({ content: [{ type: "reasoning", text: "hmm" }] })).toBe("Reasoning only")
    expect(SessionTurn.summarize({ content: [] })).toBe("No visible output")
  })
})

describe("Session.revert at a step boundary", () => {
  it.live("undoes one text-only step and leaves the steps before it intact", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "a\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        const first = yield* runStep({ sessionID: created.id, text: "Looked around." })
        const second = yield* runStep({ sessionID: created.id, text: "Wrong conclusion." })
        return { first, second }
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      yield* session.revert.stage({ sessionID: created.id, messageID: ids.second })
      expect((yield* session.get(created.id)).revert?.messageID).toBe(ids.second)
      // Staging hides the step; committing is what removes it from the model's context.
      yield* session.revert.commit(created.id)
      const remaining = yield* session.messages({ sessionID: created.id })
      expect(remaining.map((message) => message.id)).toContain(ids.first)
      expect(remaining.map((message) => message.id)).not.toContain(ids.second)
      expect(remaining.some((message) => message.type === "user")).toBe(true)
    }),
  )

  it.live("undoes a step's own file writes, which a boundary before the fix left behind", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "original a\n", "b.txt": "original b\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        const first = yield* runStep({
          sessionID: created.id,
          tools: [{ name: "edit", input: { path: "a.txt" } }],
          write: writeFile(directory, "a.txt", "step 1 a\n"),
        })
        const second = yield* runStep({
          sessionID: created.id,
          tools: [{ name: "edit", input: { path: "b.txt" } }],
          write: writeFile(directory, "b.txt", "step 2 b\n"),
        })
        return { first, second }
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      const staged = yield* session.revert.stage({ sessionID: created.id, messageID: ids.second })
      // Step 2's write is the one undone; step 1's survives because step 1 survives.
      expect(yield* read(directory, "b.txt")).toBe("original b\n")
      expect(yield* read(directory, "a.txt")).toBe("step 1 a\n")
      expect(staged.files?.map((file) => file.file)).toEqual(["b.txt"])

      // Clearing the staged revert puts step 2's write back, so the undo itself is undoable.
      yield* session.revert.clear(created.id)
      expect(yield* read(directory, "b.txt")).toBe("step 2 b\n")
      expect(yield* read(directory, "a.txt")).toBe("step 1 a\n")
      expect((yield* session.get(created.id)).revert).toBeUndefined()
      expect(ids.first).not.toBe(ids.second)
    }),
  )

  it.live("undoes consecutive steps back to a chosen one", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "0\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return [
          yield* runStep({
            sessionID: created.id,
            tools: [{ name: "edit" }],
            write: writeFile(directory, "a.txt", "1\n"),
          }),
          yield* runStep({
            sessionID: created.id,
            tools: [{ name: "edit" }],
            write: writeFile(directory, "a.txt", "2\n"),
          }),
          yield* runStep({
            sessionID: created.id,
            tools: [{ name: "edit" }],
            write: writeFile(directory, "a.txt", "3\n"),
          }),
        ]
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      // Back to the end of step 1: steps 2 and 3 go, and so do both of their writes.
      yield* session.revert.stage({ sessionID: created.id, messageID: ids[1]! })
      expect(yield* read(directory, "a.txt")).toBe("1\n")
      yield* session.revert.commit(created.id)
      const remaining = (yield* session.messages({ sessionID: created.id })).map((message) => message.id)
      expect(remaining).toContain(ids[0])
      expect(remaining).not.toContain(ids[1])
      expect(remaining).not.toContain(ids[2])
    }),
  )

  it.live("keeps file changes on a context-only rollback", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const step = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({
          sessionID: created.id,
          tools: [{ name: "write" }],
          write: writeFile(directory, "a.txt", "assistant wrote this\n"),
        })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      const staged = yield* session.revert.stage({ sessionID: created.id, messageID: step, files: false })
      expect(staged.snapshot).toBeUndefined()
      expect(staged.files).toEqual([])
      expect(yield* read(directory, "a.txt")).toBe("assistant wrote this\n")
      yield* session.revert.commit(created.id)
      expect(yield* read(directory, "a.txt")).toBe("assistant wrote this\n")
      expect((yield* session.messages({ sessionID: created.id })).map((message) => message.id)).not.toContain(
        step,
      )
    }),
  )

  it.live("leaves files the reverted steps never touched alone", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "owned.txt": "original\n", "unrelated.txt": "untouched\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const step = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({
          sessionID: created.id,
          tools: [{ name: "edit" }],
          write: writeFile(directory, "owned.txt", "assistant\n"),
        })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      yield* writeFile(directory, "unrelated.txt", "the user typed this\n")
      yield* session.revert.stage({ sessionID: created.id, messageID: step })
      expect(yield* read(directory, "owned.txt")).toBe("original\n")
      expect(yield* read(directory, "unrelated.txt")).toBe("the user typed this\n")
    }),
  )

  it.live("refuses a safe rollback that would discard a later change, and changes nothing", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "shared.txt": "original\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const step = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({
          sessionID: created.id,
          tools: [{ name: "edit" }],
          write: writeFile(directory, "shared.txt", "assistant\n"),
        })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      // Something outside the step edits the same file afterwards.
      yield* writeFile(directory, "shared.txt", "a human edited this after the step\n")
      const refused = yield* Effect.exit(session.revert.stage({ sessionID: created.id, messageID: step, safe: true }))
      expect(Exit.isFailure(refused)).toBe(true)
      const failure = Exit.isFailure(refused) ? Cause.squash(refused.cause) : undefined
      expect((failure as { _tag?: string })?._tag).toBe("Session.RevertConflictError")
      expect((failure as { files?: readonly string[] })?.files).toEqual(["shared.txt"])
      expect(yield* read(directory, "shared.txt")).toBe("a human edited this after the step\n")
      expect((yield* session.get(created.id)).revert).toBeUndefined()

      // The same rollback without `safe` is the long-standing behaviour and still applies.
      yield* session.revert.stage({ sessionID: created.id, messageID: step })
      expect(yield* read(directory, "shared.txt")).toBe("original\n")
    }),
  )
})

describe("Session.revert.preview", () => {
  it.live("reports the newest step as head even when an idle marker follows it", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return [
          yield* runStep({ sessionID: created.id, tools: [{ name: "read" }] }),
          yield* runStep({ sessionID: created.id, text: "Done." }),
        ]
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      // Every settled session ends with an `idle` marker, so the newest message is not the newest step. head must name
      // the step, because a client compares it against its own newest step: an id of any other type can never match,
      // which would make every preview on a settled session read as stale.
      yield* (yield* Bus.Service)
        .publish(SessionEvent.Execution.Succeeded, { sessionID: created.id })
        .pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      // `session.messages` is newest first.
      const messages = yield* session.messages({ sessionID: created.id })
      expect(messages[0]?.type).toBe("idle")

      const preview = yield* session.revert.preview({ sessionID: created.id, messageID: ids[0]! })
      expect(preview.head).not.toBe(messages[0]?.id)
      expect(preview.head).toBe(messages.find((message) => message.type === "assistant")?.id)
      expect(preview.head).toBe(ids[1]!)
    }),
  )

  it.live("reports the steps, tool calls, files and warnings a step undo would discard", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return [
          yield* runStep({ sessionID: created.id, tools: [{ name: "read" }] }),
          yield* runStep({
            sessionID: created.id,
            tools: [{ name: "edit" }, { name: "shell" }, { name: "websearch" }],
            write: writeFile(directory, "a.txt", "changed by step 2\n"),
          }),
          yield* runStep({ sessionID: created.id, text: "A wrong analysis." }),
        ]
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      const preview = yield* session.revert.preview({ sessionID: created.id, messageID: ids[1]! })
      expect(preview.kind).toBe("assistant")
      expect(preview.mode).toBe("files")
      expect(preview.target?.ordinal).toBe(2)
      expect(preview.target?.turn).toBe(1)
      expect(preview.messages.steps).toBe(2)
      expect(preview.steps.map((step) => step.messageID)).toEqual([ids[1]!, ids[2]!])
      expect(preview.steps[0]?.summary).toBe("edit, shell, websearch")
      expect(preview.steps[0]?.tokens?.output).toBe(5)
      expect(preview.tools).toEqual({ total: 3, edits: 1, shell: 1, external: 1, reads: 0, unsettled: 0 })
      expect(preview.files.map((file) => file.file)).toEqual(["a.txt"])
      expect(preview.conflicts.map(String)).toEqual([])
      expect(preview.head).toBe(ids[2]!)
      expect(preview.warnings.map((warning) => warning.code)).toEqual([
        "external-side-effects",
        "external-side-effects",
      ])
      expect(preview.warnings[0]?.subjects).toEqual(["websearch"])

      // Nothing was applied: the preview is a read.
      expect(yield* read(directory, "a.txt")).toBe("changed by step 2\n")
      expect((yield* session.get(created.id)).revert).toBeUndefined()
      expect((yield* session.messages({ sessionID: created.id })).map((message) => message.id)).toContain(
        ids[2]!,
      )

      const contextOnly = yield* session.revert.preview({
        sessionID: created.id,
        messageID: ids[1]!,
        files: false,
      })
      expect(contextOnly.mode).toBe("context")
      expect(contextOnly.files.map(String)).toEqual([])
      expect(contextOnly.messages.steps).toBe(2)
    }),
  )

  it.live("names the paths a rollback would overwrite as conflicts", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "original\n", "b.txt": "original b\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const step = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({
          sessionID: created.id,
          tools: [{ name: "edit" }],
          write: Effect.all([writeFile(directory, "a.txt", "step\n"), writeFile(directory, "b.txt", "step b\n")], {
            discard: true,
          }),
        })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      yield* writeFile(directory, "a.txt", "edited again outside the step\n")
      const preview = yield* session.revert.preview({ sessionID: created.id, messageID: step })
      expect(preview.conflicts.map(String)).toEqual(["a.txt"])
      expect(preview.files.map((file) => file.file).sort()).toEqual(["a.txt", "b.txt"])
    }),
  )

  it.live("flags a tool call that never settled", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "a\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const step = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({ sessionID: created.id, tools: [{ name: "edit" }], unsettled: "shell" })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      const preview = yield* session.revert.preview({ sessionID: created.id, messageID: step })
      expect(preview.tools.unsettled).toBe(1)
      expect(preview.warnings.map((warning) => warning.code)).toContain("unsettled-tool-calls")
    }),
  )

  test("classifies tools by how reversible they are", () => {
    expect(SessionRevertPreview.classifyTool("edit")).toBe("edit")
    expect(SessionRevertPreview.classifyTool("Write")).toBe("edit")
    expect(SessionRevertPreview.classifyTool("shell")).toBe("shell")
    expect(SessionRevertPreview.classifyTool("read")).toBe("read")
    expect(SessionRevertPreview.classifyTool("websearch")).toBe("external")
    // An unrecognised name, such as an MCP server's tool, counts as irreversible rather than safe.
    expect(SessionRevertPreview.classifyTool("linear_create_issue")).toBe("external")
  })
})

describe("historical sessions", () => {
  it.live("still reverts a whole prompt when a session has no step snapshots", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "a\n" })
      const session = yield* Session.Service
      const bus = yield* Bus.Service
      const { created, prompt } = yield* openTurn(directory)

      // A step recorded before snapshots existed: start and end without any tree.
      yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        const assistantMessageID = SessionMessage.ID.create()
        yield* bus.publish(SessionEvent.Step.Started, {
          sessionID: created.id,
          assistantMessageID,
          agent: Agent.defaultID,
          model,
          started: 0,
        })
        yield* bus.publish(SessionEvent.Step.Ended, {
          sessionID: created.id,
          assistantMessageID,
          finish: "stop",
          cost: Money.USD.zero,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      const preview = yield* session.revert.preview({ sessionID: created.id, messageID: prompt.id })
      expect(preview.kind).toBe("user")
      expect(preview.messages.steps).toBe(1)
      expect(preview.files).toEqual([])
      // Prompt-level undo keeps working on such a session.
      yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })
      expect((yield* session.get(created.id)).revert?.messageID).toBe(prompt.id)
    }),
  )
})

describe("Session.revert.retry", () => {
  itRetry.live("stops the session, discards the step and its writes, then runs the model again", () =>
    Effect.gen(function* () {
      calls.length = 0
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const { created, prompt } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return [
          yield* runStep({ sessionID: created.id, tools: [{ name: "read" }] }),
          yield* runStep({
            sessionID: created.id,
            tools: [{ name: "edit" }],
            write: writeFile(directory, "a.txt", "a bad edit\n"),
          }),
        ]
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      const retried = yield* session.revert.retry({ sessionID: created.id, messageID: ids[1]! })
      expect(retried.messageID).toBe(ids[1]!)
      // Stop, let tools settle, roll back, then resume — in that order, with no window between them.
      expect(calls).toEqual(["interrupt", "awaitIdle", "resume"])
      expect(yield* read(directory, "a.txt")).toBe("original\n")
      const remaining = (yield* session.messages({ sessionID: created.id })).map((message) => message.id)
      // The step is gone from the context the next request builds, and so is the staged-revert marker.
      expect(remaining).not.toContain(ids[1]!)
      expect(remaining).toContain(ids[0]!)
      expect(remaining).toContain(prompt.id)
      expect((yield* session.get(created.id)).revert).toBeUndefined()
    }),
  )

  itRetry.live("defaults to the newest step", () =>
    Effect.gen(function* () {
      calls.length = 0
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return [
          yield* runStep({ sessionID: created.id, text: "first" }),
          yield* runStep({ sessionID: created.id, text: "second" }),
        ]
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      expect((yield* session.revert.retry({ sessionID: created.id })).messageID).toBe(ids[1]!)
      const remaining = (yield* session.messages({ sessionID: created.id })).map((message) => message.id)
      expect(remaining).toContain(ids[0]!)
      expect(remaining).not.toContain(ids[1]!)
    }),
  )

  itRetry.live("keeps file changes when asked to retry context only", () =>
    Effect.gen(function* () {
      calls.length = 0
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const { created } = yield* openTurn(directory)

      yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({
          sessionID: created.id,
          tools: [{ name: "edit" }],
          write: writeFile(directory, "a.txt", "the edit to keep\n"),
        })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      yield* session.revert.retry({ sessionID: created.id, files: false })
      expect(yield* read(directory, "a.txt")).toBe("the edit to keep\n")
    }),
  )
})

describe("the model request after a rollback", () => {
  it.live("drops the reverted steps from the payload and leaves no orphaned tool result", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const database = yield* Database.Service
      const { created, prompt } = yield* openTurn(directory)

      const ids = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return [
          yield* runStep({ sessionID: created.id, tools: [{ name: "read", input: { path: "a.txt" } }] }),
          yield* runStep({
            sessionID: created.id,
            tools: [{ name: "edit", input: { path: "a.txt" } }],
            write: writeFile(directory, "a.txt", "step 2\n"),
          }),
          yield* runStep({ sessionID: created.id, text: "A wrong conclusion." }),
        ]
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      // What the runner would actually send, built the same way: the replayed entries, turned into
      // provider messages. Not what any client shows.
      const payload = Effect.fnUntraced(function* () {
        const history = yield* SessionHistory.entriesForRunner(database.db, created.id, undefined, "latest")
        return toLLMMessages(
          history.entries.map((entry) => entry.message),
          model,
        )
      })

      const before = yield* payload()
      expect(before.flatMap((message) => message.content.flatMap((part) => (part.type === "tool-call" ? [part.name] : [])))).toEqual([
        "read",
        "edit",
      ])

      yield* session.revert.stage({ sessionID: created.id, messageID: ids[1]! })
      yield* session.revert.commit(created.id)

      const after = yield* payload()
      const callIDs = after.flatMap((message) =>
        message.content.flatMap((part) => (part.type === "tool-call" ? [part.id] : [])),
      )
      const resultIDs = after.flatMap((message) =>
        message.content.flatMap((part) => (part.type === "tool-result" ? [part.id] : [])),
      )
      // Step 2's edit and step 3's text are gone; step 1's read survives with its result.
      expect(after.flatMap((message) => message.content.flatMap((part) => (part.type === "tool-call" ? [part.name] : [])))).toEqual([
        "read",
      ])
      expect(JSON.stringify(after)).not.toContain("A wrong conclusion.")
      // No result without its call, and no call without its result: a provider rejects either.
      expect(resultIDs.filter((id) => !callIDs.includes(id))).toEqual([])
      expect(callIDs.filter((id) => !resultIDs.includes(id))).toEqual([])
      // The prompt that started the turn is untouched.
      expect(JSON.stringify(after)).toContain("Do the work")
      expect(prompt.id).toBeDefined()
      expect(ids[2]).toBeDefined()
    }),
  )

  it.live("sends the reverted steps while a revert is only staged, which is why retry commits first", () =>
    Effect.gen(function* () {
      const directory = yield* project({ "a.txt": "original\n" })
      const session = yield* Session.Service
      const database = yield* Database.Service
      const { created } = yield* openTurn(directory)

      const step = yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        return yield* runStep({ sessionID: created.id, text: "A wrong conclusion." })
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))

      yield* session.revert.stage({ sessionID: created.id, messageID: step, files: false })
      const staged = toLLMMessages(
        (yield* SessionHistory.entriesForRunner(database.db, created.id, undefined, "latest")).entries.map(
          (entry) => entry.message,
        ),
        model,
      )
      // A staged revert hides the step from clients; the context still holds it until the commit.
      expect(JSON.stringify(staged)).toContain("A wrong conclusion.")

      yield* session.revert.commit(created.id)
      const committed = toLLMMessages(
        (yield* SessionHistory.entriesForRunner(database.db, created.id, undefined, "latest")).entries.map(
          (entry) => entry.message,
        ),
        model,
      )
      expect(JSON.stringify(committed)).not.toContain("A wrong conclusion.")
    }),
  )
})

import { $ } from "bun"
import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Effect } from "effect"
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
import { Snapshot } from "@opencode/core/snapshot"
import { Money } from "@opencode/schema/money"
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

      // Prompt-level undo keeps working on such a session.
      yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })
      expect((yield* session.get(created.id)).revert?.messageID).toBe(prompt.id)
    }),
  )
})

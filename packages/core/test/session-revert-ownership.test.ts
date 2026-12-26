import { $ } from "bun"
import { describe, expect } from "bun:test"
import path from "path"
import { Effect } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Job } from "@opencode/core/job"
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
import type { SessionSchema } from "@opencode/core/session/schema"
import { Snapshot } from "@opencode/core/snapshot"
import { Money } from "@opencode/schema/money"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { initGit } from "./fixture/git"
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

const readFile = (filePath: string) => Effect.promise(() => Bun.file(filePath).text())
const writeFile = (filePath: string, body: string) => Effect.promise(() => Bun.write(filePath, body))

const setupProject = (files: Record<string, string>) =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const directory = path.join(tmp.path, "project")
    yield* Effect.promise(async () => {
      await initGit(directory)
      for (const [name, body] of Object.entries(files)) {
        await Bun.write(path.join(directory, name), body)
      }
      await $`git add .`.cwd(directory).quiet()
      await $`git commit -qm init`.cwd(directory).quiet()
    })
    const session = yield* Session.Service
    const database = yield* Database.Service
    const bus = yield* Bus.Service
    const created = yield* session.create({ location: { directory: AbsolutePath.make(directory) } })
    const prompt = yield* session.prompt({ sessionID: created.id, text: "Apply the requested change", resume: false })
    yield* SessionInbox.promote(database.db, bus, created.id, "steer")
    return { directory, session, bus, created, prompt }
  })

/**
 * Simulates one assistant model step using the same snapshot capture and Step event
 * boundaries as SessionStep (packages/core/src/session/runner/step.ts).
 */
const runAgentStep = (bus: Bus.Interface, sessionID: SessionSchema.ID, body: Effect.Effect<void>) =>
  Effect.gen(function* () {
    const snapshot = yield* Snapshot.Service
    const before = yield* snapshot.capture()
    if (!before) throw new Error("Start snapshot missing")
    const assistantMessageID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.defaultID,
      model: { id: Model.ID.make("test-model"), providerID: Provider.ID.make("test-provider") },
      snapshot: before,
      started: 0,
    })
    yield* body
    const after = yield* snapshot.capture()
    if (!after) throw new Error("End snapshot missing")
    const files = yield* snapshot.files({ from: before, to: after })
    yield* bus.publish(SessionEvent.Step.Ended, {
      sessionID,
      assistantMessageID,
      finish: "stop",
      cost: Money.USD.zero,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      snapshot: after,
      files,
    })
    return files
  })

// Revert restores every path that changed between a step's snapshots, so it also
// overwrites edits the agent did not make. Issues #54026 and #44511.
describe("Session.revert with edits the agent did not make", () => {
  it.live(
    "keeps a user edit to another file made after the step",
    () =>
      Effect.gen(function* () {
        const { directory, session, bus, created, prompt } = yield* setupProject({
          "agent.txt": "agent original\n",
          "notes.txt": "notes original\n",
        })
        yield* Effect.gen(function* () {
          yield* (yield* Plugin.Service).awaitActivation
          yield* runAgentStep(bus, created.id, writeFile(path.join(directory, "agent.txt"), "agent edit\n"))
          yield* writeFile(path.join(directory, "notes.txt"), "human edit after step\n")

          yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })

          expect(yield* readFile(path.join(directory, "agent.txt"))).toBe("agent original\n")
          expect(yield* readFile(path.join(directory, "notes.txt"))).toBe("human edit after step\n")
        }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))
      }),
    { timeout: 20_000 },
  )

  it.live.failing(
    "keeps a user edit to another file made during the step",
    () =>
      Effect.gen(function* () {
        const { directory, session, bus, created, prompt } = yield* setupProject({
          "agent.txt": "agent original\n",
          "notes.txt": "notes original\n",
        })
        yield* Effect.gen(function* () {
          yield* (yield* Plugin.Service).awaitActivation
          yield* runAgentStep(
            bus,
            created.id,
            Effect.gen(function* () {
              yield* writeFile(path.join(directory, "agent.txt"), "agent edit\n")
              yield* writeFile(path.join(directory, "notes.txt"), "human edit during agent step\n")
            }),
          )

          yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })

          expect(yield* readFile(path.join(directory, "agent.txt"))).toBe("agent original\n")
          expect(yield* readFile(path.join(directory, "notes.txt"))).toBe("human edit during agent step\n")
        }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))
      }),
    { timeout: 20_000 },
  )

  it.live.failing(
    "keeps a user rewrite made while a revert is staged when the revert is cleared",
    () =>
      Effect.gen(function* () {
        const { directory, session, bus, created, prompt } = yield* setupProject({
          "agent.txt": "agent original\n",
        })
        yield* Effect.gen(function* () {
          yield* (yield* Plugin.Service).awaitActivation
          yield* runAgentStep(bus, created.id, writeFile(path.join(directory, "agent.txt"), "agent edit\n"))

          yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })
          expect(yield* readFile(path.join(directory, "agent.txt"))).toBe("agent original\n")

          yield* writeFile(path.join(directory, "agent.txt"), "human rewrite while staged\n")
          yield* session.revert.clear(created.id)

          expect(yield* readFile(path.join(directory, "agent.txt"))).toBe("human rewrite while staged\n")
        }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))
      }),
    { timeout: 20_000 },
  )

  it.live.failing(
    "keeps a user line edit made between two agent steps on the same file",
    () =>
      Effect.gen(function* () {
        const base = ["l1", "l2", "l3", "l4", "l5", "l6", "l7", "l8", "l9"].join("\n") + "\n"
        const { directory, session, bus, created, prompt } = yield* setupProject({ "code.txt": base })
        const file = path.join(directory, "code.txt")
        yield* Effect.gen(function* () {
          yield* (yield* Plugin.Service).awaitActivation
          yield* runAgentStep(bus, created.id, writeFile(file, base.replace("l1", "l1-AGENT-1")))
          yield* writeFile(file, (yield* readFile(file)).replace("l5", "l5-HUMAN"))
          const a2Post = (yield* readFile(file)).replace("l9", "l9-AGENT-2")
          yield* runAgentStep(bus, created.id, writeFile(file, a2Post))

          expect(yield* readFile(file)).toBe(a2Post)

          yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })

          const afterUndo = yield* readFile(file)
          expect(afterUndo).toContain("l5-HUMAN")
          expect(afterUndo).not.toContain("AGENT")
        }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))
      }),
    { timeout: 20_000 },
  )
})

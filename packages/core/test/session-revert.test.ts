import { $ } from "bun"
import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Deferred, Effect, Fiber, Schema } from "effect"
import { CodeMode, Tool } from "@opencode/codemode"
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
import { SessionStore } from "@opencode/core/session/store"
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
      SessionStore.node,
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

describe("Session.revert files", () => {
  it.live(
    "undoes and restores a file rename without losing either path",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const directory = path.join(tmp.path, "project")
        const original = path.join(directory, "old name.txt")
        const renamed = path.join(directory, "new name.txt")
        yield* Effect.promise(async () => {
          await fs.mkdir(directory)
          await Bun.write(original, "Preserve this content.\n")
          await Bun.write(path.join(directory, "unrelated.txt"), "Unrelated content.\n")
          await $`git init -q`.cwd(directory).quiet()
          await $`git -c core.fsmonitor=false add .`.cwd(directory).quiet()
        })

        const session = yield* Session.Service
        const database = yield* Database.Service
        const bus = yield* Bus.Service
        const created = yield* session.create({ location: { directory: AbsolutePath.make(directory) } })
        const prompt = yield* session.prompt({ sessionID: created.id, text: "Rename the file", resume: false })
        yield* SessionInbox.promote(database.db, bus, created.id, "steer")

        yield* Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          yield* plugins.awaitActivation
          const snapshot = yield* Snapshot.Service
          const before = yield* snapshot.capture()
          if (!before) throw new Error("Initial snapshot missing")
          const assistantMessageID = SessionMessage.ID.create()
          yield* bus.publish(SessionEvent.Step.Started, {
            sessionID: created.id,
            assistantMessageID,
            agent: Agent.defaultID,
            model: { id: Model.ID.make("test-model"), providerID: Provider.ID.make("test-provider") },
            snapshot: before,
            started: 0,
          })
          yield* Effect.promise(() => fs.rename(original, renamed))
          const after = yield* snapshot.capture()
          if (!after) throw new Error("Renamed snapshot missing")
          yield* bus.publish(SessionEvent.Step.Ended, {
            sessionID: created.id,
            assistantMessageID,
            finish: "stop",
            cost: Money.USD.zero,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            snapshot: after,
            files: yield* snapshot.files({ from: before, to: after }),
          })

          yield* Effect.promise(() => Bun.write(path.join(directory, "unrelated.txt"), "Keep this later edit.\n"))
          const reverted = yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })
          expect({
            original: yield* Effect.promise(() => Bun.file(original).exists()),
            renamed: yield* Effect.promise(() => Bun.file(renamed).exists()),
          }).toEqual({ original: true, renamed: false })
          expect(yield* Effect.promise(() => Bun.file(original).text())).toBe("Preserve this content.\n")
          expect(reverted.files?.map((file) => [file.file, file.status])).toEqual([
            ["new name.txt", "deleted"],
            ["old name.txt", "added"],
          ])
          expect(yield* Effect.promise(() => Bun.file(path.join(directory, "unrelated.txt")).text())).toBe(
            "Keep this later edit.\n",
          )

          yield* session.revert.clear(created.id)
          expect(yield* Effect.promise(() => Bun.file(original).exists())).toBe(false)
          expect(yield* Effect.promise(() => Bun.file(renamed).text())).toBe("Preserve this content.\n")
          expect(yield* Effect.promise(() => Bun.file(path.join(directory, "unrelated.txt")).text())).toBe(
            "Keep this later edit.\n",
          )
          expect((yield* session.get(created.id)).revert).toBeUndefined()
        }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))
      }),
    // Real Location/plugin startup and Git snapshots can exceed five seconds under CI load.
    { timeout: 15_000 },
  )

  it.live("preserves edits made after staging files: false when later staging and clearing a file revert", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const directory = path.join(tmp.path, "project")
      const tracked = path.join(directory, "tracked.txt")
      yield* Effect.promise(async () => {
        await initGit(directory)
        await Bun.write(tracked, "Original content.\n")
        await $`git -c core.fsmonitor=false add .`.cwd(directory).quiet()
      })

      const session = yield* Session.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const created = yield* session.create({ location: { directory: AbsolutePath.make(directory) } })
      const prompt = yield* session.prompt({ sessionID: created.id, text: "Edit the file", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")

      yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        yield* plugins.awaitActivation
        const snapshot = yield* Snapshot.Service
        const before = yield* snapshot.capture()
        if (!before) throw new Error("Initial snapshot missing")
        const assistantMessageID = SessionMessage.ID.create()
        yield* bus.publish(SessionEvent.Step.Started, {
          sessionID: created.id,
          assistantMessageID,
          agent: Agent.defaultID,
          model: { id: Model.ID.make("test-model"), providerID: Provider.ID.make("test-provider") },
          snapshot: before,
          started: 0,
        })
        yield* Effect.promise(() => Bun.write(tracked, "Assistant edit.\n"))
        const after = yield* snapshot.capture()
        if (!after) throw new Error("Edited snapshot missing")
        yield* bus.publish(SessionEvent.Step.Ended, {
          sessionID: created.id,
          assistantMessageID,
          finish: "stop",
          cost: Money.USD.zero,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          snapshot: after,
          files: yield* snapshot.files({ from: before, to: after }),
        })

        const metadataOnly = yield* session.revert.stage({
          sessionID: created.id,
          messageID: prompt.id,
          files: false,
        })
        expect(metadataOnly.snapshot).toBeUndefined()
        expect(metadataOnly.files).toEqual([])
        expect(yield* Effect.promise(() => Bun.file(tracked).text())).toBe("Assistant edit.\n")

        yield* Effect.promise(() => Bun.write(tracked, "User edit after files:false.\n"))
        const withFiles = yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id })
        expect(withFiles.snapshot).toBeDefined()
        expect(yield* Effect.promise(() => Bun.file(tracked).text())).toBe("Original content.\n")

        yield* session.revert.clear(created.id)
        expect(yield* Effect.promise(() => Bun.file(tracked).text())).toBe("User edit after files:false.\n")
        expect((yield* session.get(created.id)).revert).toBeUndefined()
      }).pipe(Effect.provide(LocationServiceMap.Service.get(created.location)))
    }),
  )

  it.live(
    "cancels user-backgrounded and directly backgrounded REPL jobs on revert without touching non-REPL jobs",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const session = yield* Session.Service
        const database = yield* Database.Service
        const bus = yield* Bus.Service
        const jobs = yield* Job.Service
        const repl = yield* CodeModeRepl.Service
        const created = yield* session.create({ location: { directory: AbsolutePath.make(tmp.path) } })
        const prompt = yield* session.prompt({ sessionID: created.id, text: "seed", resume: false })
        yield* SessionInbox.promote(database.db, bus, created.id, "steer")

        const userStarted = yield* Deferred.make<void>()
        const directStarted = yield* Deferred.make<void>()
        const runtime = CodeMode.make({
          tools: {
            waitUser: Tool.make({
              description: "wait",
              input: Schema.Struct({}),
              execute: () => Deferred.succeed(userStarted, undefined).pipe(Effect.andThen(Effect.never)),
            }),
            waitDirect: Tool.make({
              description: "wait",
              input: Schema.Struct({}),
              execute: () => Deferred.succeed(directStarted, undefined).pipe(Effect.andThen(Effect.never)),
            }),
          },
        })

        const userRunID = "cm_user_bg"
        const directRunID = "cm_direct_bg"
        const plainRunID = "cm_plain_bg"
        try {
          yield* jobs.start({
            id: userRunID,
            type: "codemode",
            title: "user bg repl",
            recovery: { kind: "codemode", sessionID: created.id, jobID: userRunID },
            run: repl
              .program({
                db: database.db,
                sessionID: created.id,
                messageID: prompt.id,
                runID: userRunID,
                runtime,
                extensions: [],
                modeKey: "full:plain",
                code: "await tools.waitUser({})",
                bindings: undefined,
              })
              .run()
              .pipe(Effect.as("")),
          })
          const blocker = yield* jobs
            .block({ id: userRunID, sessionID: created.id })
            .pipe(Effect.forkScoped({ startImmediately: true }))
          yield* Deferred.await(userStarted)
          // Ensure Session.background marks active REPL runs immediately before any waiter handles the wake.
          yield* session.background(created.id)
          expect(repl.backgroundRuns(created.id)).toContain(userRunID)
          expect(yield* Fiber.join(blocker)).toMatchObject({ type: "backgrounded" })

          yield* jobs.start({
            id: directRunID,
            type: "codemode",
            title: "direct bg repl",
            recovery: { kind: "codemode", sessionID: created.id, jobID: directRunID },
            run: repl
              .program({
                db: database.db,
                sessionID: created.id,
                messageID: prompt.id,
                runID: directRunID,
                runtime,
                extensions: [],
                modeKey: "full:plain",
                code: "await tools.waitDirect({})",
                bindings: undefined,
              })
              .run()
              .pipe(Effect.as("")),
          })
          yield* Deferred.await(directStarted)
          // Background directly without calling repl.markBackground.
          yield* jobs.background(directRunID)
          expect(repl.backgroundRuns(created.id)).not.toContain(directRunID)

          yield* jobs.start({
            id: plainRunID,
            type: "codemode",
            title: "non-repl bg",
            recovery: { kind: "codemode", sessionID: created.id, jobID: plainRunID },
            background: true,
            run: Effect.never,
          })

          yield* session.revert.stage({ sessionID: created.id, messageID: prompt.id, files: false })

          expect((yield* jobs.get(userRunID))?.status).toBe("cancelled")
          expect((yield* jobs.get(directRunID))?.status).toBe("cancelled")
          expect((yield* jobs.get(plainRunID))?.status).toBe("running")
        } finally {
          yield* jobs.cancel(userRunID, { quiet: true })
          yield* jobs.cancel(directRunID, { quiet: true })
          yield* jobs.cancel(plainRunID, { quiet: true })
          repl.forget(created.id)
        }
      }).pipe(Effect.scoped),
  )
})

describe("Session.revert switches", () => {
  const modelA = Model.Ref.make({
    id: Model.ID.make("model-a"),
    providerID: Provider.ID.make("test-provider"),
  })
  const modelB = Model.Ref.make({
    id: Model.ID.make("model-b"),
    providerID: Provider.ID.make("test-provider"),
  })
  const modelALow = Model.Ref.make({
    id: Model.ID.make("model-a"),
    providerID: Provider.ID.make("test-provider"),
    variant: Model.VariantID.make("low"),
  })

  it.live("records a flip-back model switch when a staged revert commits via prompt", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const session = yield* Session.Service
      const store = yield* SessionStore.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const created = yield* session.create({
        location: { directory: AbsolutePath.make(tmp.path) },
        model: modelA,
      })

      const first = yield* session.prompt({ sessionID: created.id, text: "first", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")
      yield* session.switchModel({ sessionID: created.id, model: modelB })
      const second = yield* session.prompt({ sessionID: created.id, text: "second", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")

      yield* session.revert.stage({ sessionID: created.id, messageID: second.id, files: false })
      yield* session.switchModel({ sessionID: created.id, model: modelA })
      const third = yield* session.prompt({ sessionID: created.id, text: "third", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")

      const messages = yield* store.messages({ sessionID: created.id, order: "asc", limit: 100 })
      expect(messages.map((message) => message.type)).toEqual(["user", "model-switched", "model-switched", "user"])
      const switches = messages.filter((message) => message.type === "model-switched")
      expect(switches.map((message) => ({ model: message.model, previous: message.previous }))).toEqual([
        { model: modelB, previous: { ...modelA, variant: Model.VariantID.make("default") } },
        { model: modelA, previous: modelB },
      ])
      expect(messages.filter((message) => message.type === "user").map((message) => message.id)).toEqual([
        first.id,
        third.id,
      ])
      const current = yield* session.get(created.id)
      expect(current.revert).toBeUndefined()
      expect(current.model).toEqual({ ...modelA, variant: Model.VariantID.make("default") })
    }),
  )

  it.live("records a flip-back variant switch when reverting and returning to the default variant", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const session = yield* Session.Service
      const store = yield* SessionStore.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const created = yield* session.create({ location: { directory: AbsolutePath.make(tmp.path) } })

      yield* session.switchModel({ sessionID: created.id, model: modelA })
      yield* session.prompt({ sessionID: created.id, text: "first", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")
      yield* session.switchModel({ sessionID: created.id, model: modelALow })
      const second = yield* session.prompt({ sessionID: created.id, text: "second", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")

      yield* session.revert.stage({ sessionID: created.id, messageID: second.id, files: false })
      yield* session.switchModel({ sessionID: created.id, model: modelA })
      yield* session.revert.commit(created.id)

      const messages = yield* store.messages({ sessionID: created.id, order: "asc", limit: 100 })
      const switches = messages.filter((message) => message.type === "model-switched")
      expect(switches.map((message) => ({ model: message.model, previous: message.previous }))).toEqual([
        { model: modelA, previous: undefined },
        { model: modelALow, previous: { ...modelA, variant: Model.VariantID.make("default") } },
        { model: modelA, previous: modelALow },
      ])
    }),
  )

  it.live("records an agent flip-back when a staged revert commits after switching agents", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const session = yield* Session.Service
      const store = yield* SessionStore.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const build = Agent.ID.make("build")
      const plan = Agent.ID.make("plan")
      const created = yield* session.create({
        location: { directory: AbsolutePath.make(tmp.path) },
        agent: build,
      })

      yield* session.prompt({ sessionID: created.id, text: "first", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")
      yield* session.switchAgent({ sessionID: created.id, agent: plan })
      const second = yield* session.prompt({ sessionID: created.id, text: "second", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")

      yield* session.revert.stage({ sessionID: created.id, messageID: second.id, files: false })
      yield* session.switchAgent({ sessionID: created.id, agent: build })
      yield* session.revert.commit(created.id)

      const messages = yield* store.messages({ sessionID: created.id, order: "asc", limit: 100 })
      const switches = messages.filter((message) => message.type === "agent-switched")
      expect(switches.map((message) => ({ agent: message.agent, previous: message.previous }))).toEqual([
        { agent: plan, previous: build },
        { agent: build, previous: plan },
      ])
    }),
  )

  it.live("does not emit redundant or leading switch rows when surviving history already matches or is empty", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const session = yield* Session.Service
      const store = yield* SessionStore.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const created = yield* session.create({
        location: { directory: AbsolutePath.make(tmp.path) },
        model: modelA,
      })

      const first = yield* session.prompt({ sessionID: created.id, text: "first", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")
      yield* session.switchModel({ sessionID: created.id, model: modelB })
      const second = yield* session.prompt({ sessionID: created.id, text: "second", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")

      // Commit without flipping back: surviving history already ends on modelB.
      yield* session.revert.stage({ sessionID: created.id, messageID: second.id, files: false })
      yield* session.revert.commit(created.id)
      const afterSecond = yield* store.messages({ sessionID: created.id, order: "asc", limit: 100 })
      expect(afterSecond.map((message) => message.type)).toEqual(["user", "model-switched"])

      // Commit back to the very first message: surviving history is empty, so no leading divider is emitted.
      yield* session.revert.stage({ sessionID: created.id, messageID: first.id, files: false })
      yield* session.revert.commit(created.id)
      expect(yield* store.messages({ sessionID: created.id, order: "asc", limit: 100 })).toEqual([])
    }),
  )
})

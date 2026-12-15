import { expect } from "bun:test"
import path from "path"
import { DateTime, Effect, Layer } from "effect"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { ModelAvailability } from "@opencode/core/model-availability"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/schema/session"
import { Money } from "@opencode/schema/money"
import { AbsolutePath } from "@opencode/schema/schema"
import { Session as Sessions } from "@opencode/core/session"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"

const it = testEffect(PluginTestLayer.pipe(Layer.provide(ModelAvailability.Now.at(new Date("2026-11-09T12:00:00Z")))))

function model(ref: string, availability?: Model.Info["availability"]) {
  const parsed = Model.Ref.parse(ref)
  return { ...Model.Info.default(parsed.providerID, parsed.id), availability }
}

function blocked(ref: string, fallback?: string) {
  return model(ref, { windows: [{ start: "00:00", end: "00:00" }], fallback })
}

const install = Effect.fn(function* (...models: Model.Info[]) {
  const providers = yield* Provider.Service
  yield* providers.transform((editor) => {
    for (const info of models) {
      editor.update(info.providerID, (provider) => {
        provider.package = "@opencode/ai/providers/openai"
      })
      editor.models.update(info.providerID, info.id, (entry) => Object.assign(entry, structuredClone(info)))
    }
  })
})

const resolve = Effect.fn(function* (selected: Model.Info) {
  const runner = yield* SessionRunnerModel.Service
  const models = yield* Model.Service
  const location = yield* Location.Service
  return yield* runner.resolve(
    Session.Info.make({
      id: Session.ID.make("ses_availability"),
      projectID: Project.ID.global,
      model: Model.Ref.make({ providerID: selected.providerID, id: selected.id }),
      cost: Money.USD.zero,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
      location: Location.Ref.make({ directory: location.directory }),
    }),
    models.available,
    { kind: "primary", agent: Agent.ID.make("build") },
  )
})

it.live("uses the configured fallback across providers", () =>
  Effect.gen(function* () {
    const primary = blocked("source/a", "fallback/b")
    yield* install(primary, model("fallback/b"))
    expect((yield* resolve(primary)).ref).toEqual(Model.Ref.parse("fallback/b"))
  }),
)

it.live("follows a chain of blocked models to an available fallback", () =>
  Effect.gen(function* () {
    const primary = blocked("source/a", "source/b")
    yield* install(primary, blocked("source/b", "fallback/c"), model("fallback/c"))
    expect((yield* resolve(primary)).ref).toEqual(Model.Ref.parse("fallback/c"))
  }),
)

it.live("reports a cycle in the fallback chain", () =>
  Effect.gen(function* () {
    const primary = blocked("source/a", "source/b")
    yield* install(primary, blocked("source/b", "source/a"))
    expect(yield* resolve(primary).pipe(Effect.flip)).toMatchObject({
      _tag: "SessionRunnerModel.ModelBlockedByAvailabilityError",
      reason: "cycle-detected",
    })
  }),
)

it.live("reports a blocked model with no fallback", () =>
  Effect.gen(function* () {
    const primary = blocked("source/a")
    yield* install(primary)
    expect(yield* resolve(primary).pipe(Effect.flip)).toMatchObject({
      _tag: "SessionRunnerModel.ModelBlockedByAvailabilityError",
      reason: "no-fallback",
    })
  }),
)

it.live("rejects a blocked hook override even when hidden from the picker", () =>
  Effect.gen(function* () {
    const primary = blocked("source/a", "fallback/b")
    const hidden = { ...blocked("fallback/hidden"), enabled: false }
    yield* install(primary, model("fallback/b"), hidden)
    const models = yield* Model.Service
    expect((yield* models.available()).some((entry) => entry.id === hidden.id)).toBe(false)
    expect(yield* models.get(hidden.providerID, hidden.id)).toBeDefined()
    const hooks = yield* PluginHooks.Service
    yield* hooks.register("session", "experimental.model.resolve", (event) =>
      Effect.sync(() => {
        event.model = Model.Ref.parse("fallback/hidden")
      }),
    )
    expect((yield* resolve(primary)).ref).toEqual(Model.Ref.parse("fallback/b"))

    // The same hook wins once its hidden target is available.
    yield* install({ ...hidden, availability: undefined })
    expect((yield* resolve(primary)).ref).toEqual(Model.Ref.parse("fallback/hidden"))
  }),
)

for (const timezone of ["UTC", "Invalid/Timezone"]) {
  it.live(`rejects a cross-provider hook override before evaluating availability (${timezone})`, () =>
    Effect.gen(function* () {
      const primary = model("source/a")
      const foreign = model("foreign/b", { timezone, windows: [{ start: "00:00", end: "00:00" }] })
      yield* install(primary, foreign)
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("session", "experimental.model.resolve", (event) =>
        Effect.sync(() => {
          event.model = Model.Ref.parse("foreign/b")
        }),
      )
      expect(yield* resolve(primary).pipe(Effect.flip)).toMatchObject({
        _tag: "SessionRunnerModel.ModelUnavailableError",
        providerID: foreign.providerID,
        modelID: foreign.id,
      })
    }),
  )
}

testEffect(tempGlobalLayer).live("remembers an unpinned model through a fallback turn and a server restart", () =>
  Effect.gen(function* () {
    const global = yield* Global.Service
    const tmp = yield* tmpdirScoped()
    const location = Location.Ref.make({ directory: AbsolutePath.make(tmp.path) })
    const database = Database.configured({ path: path.join(tmp.path, "sessions.sqlite") })
    const llm = TestLLM.layer({ fallback: TestLLM.text("Done", "done") })
    const a = Model.Ref.parse("source/a")
    const b = Model.Ref.parse("fallback/b")
    const c = Model.Ref.parse("other/c")
    let now = new Date("2026-11-09T11:00:00Z")
    const withClock = Layer.effect(
      SessionRunnerModel.Service,
      Effect.gen(function* () {
        const runner = yield* SessionRunnerModel.Service
        return SessionRunnerModel.Service.of({
          select: (...args) =>
            Effect.suspend(() => runner.select(...args).pipe(Effect.provide(ModelAvailability.Now.at(now)))),
          resolve: (...args) =>
            Effect.suspend(() => runner.resolve(...args).pipe(Effect.provide(ModelAvailability.Now.at(now)))),
        })
      }),
    )
    const server = AppNodeBuilder.build(LayerNode.group([Sessions.node, LocationServiceMap.node]), [
      Global.node.replace(Layer.succeed(Global.Service, global)),
      Database.node.replace(database),
      offlineModels,
      Watcher.node.replace(Watcher.configured({ enabled: false })),
      LayerNodePlatform.aiClient.replace(llm),
      SessionRunnerModel.node.replace(
        SessionRunnerModel.node.mapLayer((layer) => withClock.pipe(Layer.provide(layer))),
      ),
    ])
    const setup = Effect.fn(function* (defaultModel: Model.Ref) {
      const locations = yield* LocationServiceMap.Service
      return yield* Effect.gen(function* () {
        yield* install(
          model("source/a", { timezone: "UTC", windows: [{ start: "12:00", end: "13:00" }], fallback: "fallback/b" }),
          model("fallback/b"),
          model("other/c"),
        )
        const models = yield* Model.Service
        yield* models.transform((editor) => editor.default.set(defaultModel.providerID, defaultModel.id))
        expect(yield* models.default()).toMatchObject({ providerID: defaultModel.providerID, id: defaultModel.id })
      }).pipe(Effect.provide(locations.get(location)))
    })
    const turn = Effect.fn(function* (sessionID: Session.ID, expected: Model.Ref) {
      const sessions = yield* Sessions.Service
      yield* sessions.prompt({ sessionID, text: "Continue" })
      yield* sessions.wait(sessionID)
      const [assistant] = yield* sessions.messages({ sessionID, type: "assistant", limit: 1, order: "desc" })
      expect(assistant).toMatchObject({ model: expected, finish: "stop" })
    })

    const id = yield* Effect.gen(function* () {
      yield* setup(a)
      const sessions = yield* Sessions.Service
      const session = yield* sessions.create({ location, agent: Agent.ID.make("build"), title: "Availability" })
      expect(session.model).toBeUndefined()
      yield* turn(session.id, a)
      now = new Date("2026-11-09T12:00:00Z")
      yield* turn(session.id, b)
      return session.id
    }).pipe(Effect.provide(server))

    // Reopen the SQLite database in a fresh service graph, with a different configured default.
    now = new Date("2026-11-09T13:00:00Z")
    yield* Effect.gen(function* () {
      yield* setup(c)
      const sessions = yield* Sessions.Service
      expect((yield* sessions.get(id)).model).toBeUndefined()
      yield* turn(id, a)
      yield* sessions.switchModel({ sessionID: id, model: b })
      yield* turn(id, b)
    }).pipe(Effect.provide(server))
  }),
)

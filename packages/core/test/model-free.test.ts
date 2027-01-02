import { Agent } from "@opencode/core/agent"
import { expect } from "bun:test"
import { DateTime, Effect, Layer } from "effect"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { Money } from "@opencode/schema/money"
import { withEnv } from "./fixture/env"
import { location } from "./fixture/location"
import { it } from "./lib/effect"

const ref = location({ directory: AbsolutePath.make("/project") })
const layer = AppNodeBuilder.build(
  LayerNode.group([
    Provider.node,
    Model.node,
    ModelResolver.node,
    SessionRunnerModel.node,
    SessionStore.node,
    SessionProjector.node,
    Database.node,
    Bus.node,
  ]),
  [
    Bus.node.replace(Bus.configured({ persist: true })),
    Location.node.replace(Layer.succeed(Location.Service, Location.Service.of(ref))),
  ],
)
const free = Model.ID.make("big-pickle")
const paid = Model.ID.make("paid")
const unpriced = Model.ID.make("unpriced")
const local = Model.ID.make("local")
const other = Provider.ID.make("other")
const zero = Money.USDPerMillionTokens.zero

for (const flag of [undefined, "1"]) {
  for (const providerID of [Provider.ID.opencode, Provider.ID.make("opencode-go")])
    it.effect(`${providerID} catalog with OPENCODE_DISABLE_FREE_MODELS=${flag}`, () =>
      withEnv({ OPENCODE_DISABLE_FREE_MODELS: flag }, () =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const models = yield* Model.Service
          const runner = yield* SessionRunnerModel.Service
          const resolver = yield* ModelResolver.Service
          yield* providers.transform((editor) => {
            editor.update(providerID, () => {})
            editor.models.update(providerID, free, (model) => {
              model.time.released = 3000
              model.family = Model.Family.make("gpt-luna")
              model.capabilities = { ...model.capabilities, input: ["text"], output: ["text"] }
              model.cost = [{ input: zero, output: zero, cache: { read: zero, write: zero } }]
            })
            editor.models.update(providerID, paid, (model) => {
              model.time.released = 2000
              model.cost = [
                {
                  input: Money.USDPerMillionTokens.make(1),
                  output: zero,
                  cache: { read: zero, write: zero },
                },
              ]
            })
            editor.models.update(providerID, unpriced, (model) => {
              model.time.released = 1500
            })
            editor.update(other, () => {})
            editor.models.update(other, local, () => {})
          })
          yield* models.transform((editor) => editor.default.set(providerID, free))
          const disabled = flag === "1" || flag === "true"
          expect((yield* models.all()).map((model) => model.id)).toEqual(
            disabled ? [paid, unpriced, local] : [free, paid, unpriced, local],
          )
          expect(yield* models.available()).toEqual(yield* models.all())
          expect((yield* models.default())?.id).toBe(disabled ? paid : free)
          expect((yield* models.get(providerID, free))?.id).toBe(disabled ? undefined : free)
          expect((yield* models.small(providerID))?.id).toBe(disabled ? undefined : free)
          if (!disabled) return
          const session = Session.Info.make({
            id: Session.ID.make("ses_free_model"),
            projectID: Project.ID.global,
            title: "test",
            model: { id: free, providerID },
            cost: Money.USD.zero,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
            location: ref,
          })
          const failure = yield* runner
            .resolve(session, models.available, { kind: "primary", agent: Agent.ID.make("build") })
            .pipe(Effect.flip)
          expect(failure.message).toBe(`Model unavailable: ${providerID}/big-pickle`)
          expect(yield* resolver.resolve(Model.Ref.make({ providerID, id: free }))).toBeUndefined()
          // Later transforms cannot restore a free model, even when all paid models are removed.
          yield* models.transform((editor) => {
            editor.update(providerID, free, (model) => {
              model.enabled = true
            })
            editor.remove(providerID, paid)
            editor.remove(providerID, unpriced)
          })
          expect((yield* models.default())?.providerID).toBe(other)
          expect(yield* models.get(providerID, free)).toBeUndefined()
        }).pipe(Effect.provide(layer)),
      ),
    )
}

it.effect("a model's speeds are offered only while the model is", () =>
  Effect.gen(function* () {
    const providers = yield* Provider.Service
    const models = yield* Model.Service
    const base = Model.ID.make("base")
    const fast = Model.ID.make("base-fast")
    const orphan = Model.ID.make("gone-fast")
    yield* providers.transform((editor) => {
      editor.update(other, () => {})
      editor.models.update(other, base, () => {})
      editor.models.update(other, fast, (model) => {
        model.experimental = { speed: { base, id: "fast", faster: true } }
      })
      // Its model was removed, for example by a provider that does not offer it.
      editor.models.update(other, orphan, (model) => {
        model.experimental = { speed: { base: Model.ID.make("gone"), id: "fast", faster: true } }
      })
    })
    const available = () => models.available().pipe(Effect.map((list) => list.map((model) => model.id).sort()))
    expect(yield* available()).toEqual([base, fast])

    // Disabling the model, as a workspace's settings do by its ID, takes its speeds with it.
    yield* models.transform((editor) => editor.update(other, base, (model) => void (model.enabled = false)))
    expect(yield* available()).toEqual([])
  }).pipe(Effect.provide(layer)),
)

it.effect("an existing session reports its unavailable last model instead of picking the default", () =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const bus = yield* Bus.Service
    const store = yield* SessionStore.Service
    const models = yield* Model.Service
    const providers = yield* Provider.Service
    const runner = yield* SessionRunnerModel.Service
    const sessionID = Session.ID.create()
    const previous = Model.Ref.make({ providerID: other, id: local })
    const fallback = Model.Ref.make({ providerID: Provider.ID.opencode, id: free })
    const build = Agent.ID.make("build")
    yield* providers.transform((editor) => {
      editor.update(other, () => {})
      editor.models.update(other, local, () => {})
      editor.update(Provider.ID.opencode, () => {})
      editor.models.update(Provider.ID.opencode, free, (model) => {
        model.package = "@opencode/ai/providers/openai"
      })
    })
    yield* models.transform((editor) => editor.default.set(fallback.providerID, fallback.id))

    yield* db.insert(ProjectTable).values({ id: Project.ID.global, worktree: ref.directory, sandboxes: [] }).run()
    yield* bus.publish(SessionEvent.Created, {
      sessionID,
      projectID: Project.ID.global,
      location: { directory: ref.directory },
      slug: "model-recovery",
      version: "test",
    })
    const session = yield* store.get(sessionID)
    if (!session) return yield* Effect.die("Expected a persisted session")
    const select = () => runner.select(session, models.available)
    expect((yield* select()).info.id).toBe(free)

    const assistantMessageID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: build,
      model: previous,
      started: 0,
    })
    yield* bus.publish(SessionEvent.Step.Ended, {
      sessionID,
      assistantMessageID,
      finish: "stop",
      cost: Money.USD.zero,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    })
    expect((yield* select()).info.id).toBe(local)

    const availability = (enabled: boolean) =>
      models.transform((editor) => editor.update(other, local, (model) => void (model.enabled = enabled)))
    yield* availability(false)
    expect(yield* select().pipe(Effect.result)).toMatchObject({
      _tag: "Failure",
      failure: { _tag: "SessionRunnerModel.ModelUnavailableError", providerID: other, modelID: local },
    })
    expect((yield* runner.select({ ...session, model: fallback }, models.available)).info.id).toBe(free)

    yield* availability(true)
    expect((yield* select()).info.id).toBe(local)
  }).pipe(Effect.provide(layer)),
)

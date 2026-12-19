import { describe, expect, test } from "bun:test"
import { Effect, Fiber, Layer } from "effect"
import { Bus } from "@opencode/core/bus"
import { Agent } from "@opencode/core/agent"
import { Identity } from "@opencode/core/identity"
import { ModelResolver } from "@opencode/core/model-resolver"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Provider } from "@opencode/core/provider"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { Model } from "@opencode/schema/model"
import { SessionSchema } from "@opencode/core/session/schema"

const makeModel = (id: string, providerID: string): Model.Info =>
  ({
    id: Model.ID.make(id),
    providerID: Provider.ID.make(providerID),
    name: id,
    capabilities: {
      temperature: true,
      reasoning: false,
      attachment: false,
      toolcall: true,
      input: { text: true, audio: false, image: false, video: false, pdf: false },
      output: { text: true, audio: false, image: false, video: false, pdf: false },
      interleaved: false,
    },
    cost: { input: 0, output: 0, cache: { read: 0, write: 0 } },
    limit: { context: 65536, output: 8192 },
    status: "active",
    options: {},
    headers: {},
    release_date: "2026-01-01",
    api: { id, url: "http://127.0.0.1:11435/v1", npm: "@ai-sdk/openai-compatible" },
  }) as unknown as Model.Info

const makeSession = (id: string): SessionSchema.Info =>
  ({
    id: SessionSchema.ID.make(id),
    agent: Agent.ID.make("build"),
  }) as unknown as SessionSchema.Info

describe("SessionRunnerModel.select", () => {
  test("waits for model.updated when catalog is initially empty and resolves once available", async () => {
    let models: Model.Info[] = []
    const listeners = new Set<(event: { type: string }) => Effect.Effect<void>>()

    const busLayer = Layer.succeed(Bus.Service, {
      listen: (fn: (event: { type: string }) => Effect.Effect<void>) =>
        Effect.sync(() => {
          listeners.add(fn)
          return Effect.sync(() => {
            listeners.delete(fn)
          })
        }),
    } as unknown as Bus.Interface)

    const resolverLayer = Layer.succeed(ModelResolver.Service, {
      fallback: () => Effect.sync(() => models[0]),
    } as unknown as ModelResolver.Interface)

    const agentLayer = Layer.succeed(Agent.Service, {
      select: () => Effect.succeed({ info: undefined }),
    } as unknown as Agent.Interface)

    const hooksLayer = Layer.succeed(PluginHooks.Service, {} as unknown as PluginHooks.Interface)
    const storeLayer = Layer.succeed(SessionStore.Service, {
      lastModel: () => Effect.succeed(undefined),
    } as unknown as SessionStore.Interface)
    const providerLayer = Layer.succeed(Provider.Service, {
      get: () => Effect.succeed(undefined),
    } as unknown as Provider.Interface)
    const identityLayer = Layer.succeed(Identity.Service, {} as unknown as Identity.Interface)

    const testLayer = SessionRunnerModel.layer.pipe(
      Layer.provide(
        Layer.mergeAll(busLayer, resolverLayer, agentLayer, hooksLayer, storeLayer, providerLayer, identityLayer),
      ),
    )

    const result = await Effect.runPromise(
      Effect.gen(function* () {
        const svc = yield* SessionRunnerModel.Service
        const fiber = yield* svc
          .select(makeSession("ses_test_race"), () => Effect.sync(() => models))
          .pipe(Effect.forkChild)

        yield* Effect.yieldNow
        models = [makeModel("qwen3.5:4b-ctx64k", "ollama")]
        for (const fn of listeners) {
          yield* fn({ type: "model.updated" })
        }
        return yield* Fiber.join(fiber)
      }).pipe(Effect.provide(testLayer)),
    )

    expect(result.info.id).toBe(Model.ID.make("qwen3.5:4b-ctx64k"))
  })

  test("fails with ModelNotSelectedError when model.updated fires but catalog remains empty", async () => {
    const listeners = new Set<(event: { type: string }) => Effect.Effect<void>>()

    const busLayer = Layer.succeed(Bus.Service, {
      listen: (fn: (event: { type: string }) => Effect.Effect<void>) =>
        Effect.sync(() => {
          listeners.add(fn)
          return Effect.sync(() => {
            listeners.delete(fn)
          })
        }),
    } as unknown as Bus.Interface)

    const resolverLayer = Layer.succeed(ModelResolver.Service, {
      fallback: () => Effect.succeed(undefined),
    } as unknown as ModelResolver.Interface)

    const agentLayer = Layer.succeed(Agent.Service, {
      select: () => Effect.succeed({ info: undefined }),
    } as unknown as Agent.Interface)

    const hooksLayer = Layer.succeed(PluginHooks.Service, {} as unknown as PluginHooks.Interface)
    const storeLayer = Layer.succeed(SessionStore.Service, {
      lastModel: () => Effect.succeed(undefined),
    } as unknown as SessionStore.Interface)
    const providerLayer = Layer.succeed(Provider.Service, {
      get: () => Effect.succeed(undefined),
    } as unknown as Provider.Interface)
    const identityLayer = Layer.succeed(Identity.Service, {} as unknown as Identity.Interface)

    const testLayer = SessionRunnerModel.layer.pipe(
      Layer.provide(
        Layer.mergeAll(busLayer, resolverLayer, agentLayer, hooksLayer, storeLayer, providerLayer, identityLayer),
      ),
    )

    const exit = await Effect.runPromiseExit(
      Effect.gen(function* () {
        const svc = yield* SessionRunnerModel.Service
        const fiber = yield* svc
          .select(makeSession("ses_test_empty"), () => Effect.succeed([]))
          .pipe(Effect.forkChild)

        yield* Effect.yieldNow
        for (const fn of listeners) {
          yield* fn({ type: "model.updated" })
        }
        return yield* Fiber.join(fiber)
      }).pipe(Effect.provide(testLayer)),
    )

    expect(exit._tag).toBe("Failure")
  }, { timeout: 20_000 })
})

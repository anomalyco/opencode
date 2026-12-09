import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { Provider } from "../src/provider.js"
import { Model } from "@opencode/schema/model"
import { AcpBackend } from "../src/session/acp/backend.js"
import { antigravityBackend } from "../src/plugin/provider/antigravity/backend.js"
import { antigravityRoute } from "../src/plugin/provider/antigravity/models.js"

function providerLayer(pkg: string | undefined) {
  return Layer.succeed(
    Provider.Service,
    Provider.Service.of({
      get: () =>
        Effect.succeed(
          pkg === undefined
            ? undefined
            : {
                id: Provider.ID.antigravity,
                name: "Antigravity",
                activation: "enabled",
                package: pkg,
              },
        ),
    } as never),
  )
}

describe("AcpBackend provider ownership", () => {
  test("matches built-in ACP provider with empty package and skips custom providers with a package", async () => {
    const builtin = await Effect.runPromise(
      Effect.gen(function* () {
        const backends = yield* AcpBackend.Service
        expect(yield* backends.get(Provider.ID.antigravity, undefined, "@ai-sdk/openai-compatible")).toBeUndefined()
        return yield* backends.get(Provider.ID.antigravity)
      }).pipe(Effect.provide(AcpBackend.layer([antigravityBackend]).pipe(Layer.provide(providerLayer(""))))),
    )
    expect(builtin?.id).toBe(antigravityBackend.id)

    const custom = await Effect.runPromise(
      Effect.gen(function* () {
        const backends = yield* AcpBackend.Service
        return {
          backend: yield* backends.get(Provider.ID.antigravity),
          has: yield* backends.has(Provider.ID.antigravity),
        }
      }).pipe(
        Effect.provide(
          AcpBackend.layer([antigravityBackend]).pipe(Layer.provide(providerLayer("@ai-sdk/openai-compatible"))),
        ),
      ),
    )
    expect(custom).toEqual({ backend: undefined, has: false })
  })

  test("resolves catalogModelID from the exact model when an earlier model variant shares the same alias", () => {
    const models = [
      {
        ...Model.Info.default(Provider.ID.antigravity, Model.ID.make("legacy-group")),
        modelID: Model.ID.make("legacy-group-high"),
        variants: [{ id: Model.VariantID.make("high"), settings: { acpModelID: "explicit-model" } }],
      },
      {
        ...Model.Info.default(Provider.ID.antigravity, Model.ID.make("explicit-model")),
        modelID: Model.ID.make("explicit-wire-id"),
        variants: [],
      },
    ]

    const routed = antigravityRoute(
      models,
      Model.Ref.make({ providerID: Provider.ID.antigravity, id: Model.ID.make("explicit-model") }),
    )
    expect(routed).toEqual({ modelID: "explicit-wire-id", catalogModelID: Model.ID.make("explicit-model") })
  })
})

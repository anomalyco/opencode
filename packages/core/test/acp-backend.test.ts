import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { Provider } from "../src/provider.js"
import { AcpBackend } from "../src/session/acp/backend.js"
import { antigravityBackend } from "../src/plugin/provider/antigravity/backend.js"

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
})

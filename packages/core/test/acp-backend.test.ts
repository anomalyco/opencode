import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { Provider } from "../src/provider.js"
import { Model } from "@opencode/schema/model"
import { AcpBackend } from "../src/session/acp/backend.js"
import { generateTitle } from "../src/session/acp/title.js"
import { antigravityBackend, antigravityOutputError } from "../src/plugin/provider/antigravity/backend.js"
import { antigravityRoute } from "../src/plugin/provider/antigravity/models.js"
import { it } from "./lib/effect.js"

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

  test("identifies Antigravity quota banners without rejecting normal text", () => {
    const quota =
      "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h21m49s.\n"
    expect(antigravityOutputError(quota)).toBe(quota.trim())
    expect(antigravityOutputError("⚠️ Quota exceeded. Resets in 5m.")).toBe("⚠️ Quota exceeded. Resets in 5m.")
    expect(antigravityOutputError("⚠ Rate limit handling in ACP")).toBeUndefined()
    expect(antigravityOutputError("⚠ Fix quota reached handling in ACP")).toBeUndefined()
    expect(antigravityOutputError("⚠ Login required for the new onboarding flow")).toBeUndefined()
    expect(antigravityOutputError("Fix quota reached handling in ACP")).toBeUndefined()
    expect(antigravityOutputError("⚠ Individual quota reached.\nAdditional summary details.")).toBeUndefined()
  })

  it.effect("ignores Antigravity quota banners during ACP title generation", () =>
    Effect.gen(function* () {
      const fakeBackend = (reply: string): AcpBackend.Descriptor => ({
        ...antigravityBackend,
        connect: async (_command, _cwd, handlers) => ({
          sessionId: "acp-session-1",
          image: false,
          closed: Promise.resolve(),
          prompt: async () => {
            await handlers.sessionUpdate({
              sessionId: "acp-session-1",
              update: {
                sessionUpdate: "agent_message_chunk",
                content: { type: "text", text: reply },
              },
            })
            return { stopReason: "end_turn" }
          },
          cancel: async () => {},
          close: async () => {},
        }),
      })

      const cases: ReadonlyArray<{ readonly reply: string; readonly expected: string | undefined }> = [
        {
          reply:
            "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 6h.\n",
          expected: undefined,
        },
        { reply: "⚠ Rate limit handling in ACP\n", expected: "⚠ Rate limit handling in ACP" },
        { reply: "Tighten sidebar spacing\n", expected: "Tighten sidebar spacing" },
      ]

      for (const entry of cases) {
        const title = yield* generateTitle({
          backend: fakeBackend(entry.reply),
          cwd: "/tmp",
          text: "Tighten sidebar spacing",
        })
        expect(title).toBe(entry.expected)
      }
    }),
  )
})

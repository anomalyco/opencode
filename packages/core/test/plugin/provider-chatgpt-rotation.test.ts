import { expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber } from "effect"
import { TestClock } from "effect/testing"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { App } from "@opencode/core/app"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { refresh } from "@opencode/core/plugin/provider/chatgpt"
import { testEffect } from "../lib/effect"

const it = testEffect(LayerNode.compile(LayerNode.group([Integration.node, Credential.node])))

// Reproduction for #71395. Like OpenAI, the token endpoint rotates the refresh token on every use and rejects a used
// one with invalid_grant. Its first answer arrives only after OpenCode's 30 second refresh timeout.
it.effect("keeps the rotated refresh token when the token endpoint answers after the refresh timeout", () =>
  Effect.gen(function* () {
    const integrations = yield* Integration.Service
    const credentials = yield* Credential.Service
    const rotated = yield* Deferred.make<void>()
    const release = Promise.withResolvers<void>()
    const state = { valid: "refresh-1", issued: 1 }
    const server = yield* Effect.acquireRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: async (request) => {
            const token = new URLSearchParams(await request.text()).get("refresh_token")
            if (token !== state.valid) return Response.json({ error: "invalid_grant" }, { status: 400 })
            state.issued++
            state.valid = `refresh-${state.issued}`
            const body = {
              access_token: `access-${state.issued}`,
              refresh_token: state.valid,
              expires_in: 3600,
              scope: "chatgpt.tokens.use.direct",
            }
            if (state.issued === 2) {
              Deferred.doneUnsafe(rotated, Exit.void)
              await release.promise
            }
            return Response.json(body)
          },
        }),
      ),
      (server) => Effect.sync(() => (release.resolve(), server.stop(true))),
    )
    const integrationID = Integration.ID.make("openai")
    const methodID = Integration.MethodID.make("chatgpt-token-sharing")
    yield* integrations.transform((editor) =>
      editor.method.update({
        integrationID,
        method: { id: methodID, type: "oauth", label: "Sign in with ChatGPT" },
        authorize: () => Effect.die("unused sign-in"),
        refresh: (value) => refresh(value, App.make(), `http://localhost:${server.port}`),
      }),
    )
    const stored = yield* credentials.create({
      integrationID,
      value: Credential.OAuth.make({
        type: "oauth",
        methodID,
        access: "access-1",
        refresh: "refresh-1",
        expires: 1,
        metadata: { clientID: "oaiapp_issued" },
      }),
    })
    const connection = { type: "credential" as const, id: stored.id, label: stored.label, method: "oauth" as const }

    const first = yield* integrations.connection.resolve(connection).pipe(Effect.flip, Effect.forkScoped)
    yield* Deferred.await(rotated)
    yield* TestClock.adjust("30 seconds")
    expect(yield* Fiber.join(first)).toBeInstanceOf(Integration.AuthorizationError)
    release.resolve()

    // The server has already spent refresh-1, so the next request only works if refresh-2 was kept.
    expect(yield* integrations.connection.resolve(connection)).toMatchObject({ access: "access-2" })
  }),
)

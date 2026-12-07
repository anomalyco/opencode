export * as WebSearchProvider from "./provider.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { Credential } from "@opencode/schema/credential"
import type { WebSearch } from "@opencode/schema/websearch"
import { Effect, Scope } from "effect"
import { HttpClient } from "effect/http"

/** Registers a web search provider backed by an API key integration with the same ID and name. */
export const register = Effect.fn("WebSearchProvider.register")(function* (
  ctx: Context,
  provider: {
    readonly id: string
    readonly name: string
    readonly env: string
    readonly execute: (
      input: WebSearch.ProviderInput,
      credential: Credential.Value | undefined,
    ) => Effect.Effect<readonly WebSearch.Result[], unknown>
  },
) {
  yield* ctx.integration.transform((editor) => {
    editor.update(provider.id, (integration) => (integration.name = provider.name))
    editor.method.update({
      integrationID: provider.id,
      method: { type: "key" },
    })
    editor.method.update({
      integrationID: provider.id,
      method: { type: "env", names: [provider.env] },
    })
  })
  yield* ctx.websearch.transform((editor) => {
    editor.add({
      id: provider.id,
      name: provider.name,
      execute: (input) =>
        Effect.gen(function* () {
          const connection = yield* ctx.integration.connection.active(provider.id)
          const credential = connection ? yield* ctx.integration.connection.resolve(connection) : undefined
          return yield* provider.execute(input, credential)
        }),
    })
  })
})

/** Defines a built-in HTTP-backed web search provider plugin. */
export const definePlugin = (provider: {
  readonly id: string
  readonly name: string
  readonly env: string
  readonly execute: (
    input: WebSearch.ProviderInput,
    credential: Credential.Value | undefined,
    http: HttpClient.HttpClient,
    ctx: Context,
  ) => Effect.Effect<readonly WebSearch.Result[], unknown>
}) =>
  define<HttpClient.HttpClient | Scope.Scope>({
    id: `opencode.websearch.${provider.id}`,
    effect: Effect.fn(`WebSearch.${provider.id}`)(function* (ctx) {
      const http = yield* HttpClient.HttpClient
      yield* register(ctx, {
        id: provider.id,
        name: provider.name,
        env: provider.env,
        execute: (input, credential) => provider.execute(input, credential, http, ctx),
      })
    }),
  })

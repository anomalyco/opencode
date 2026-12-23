export * as WebSearchProvider from "./provider.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { Credential } from "@opencode/schema/credential"
import type { WebSearch } from "@opencode/schema/websearch"
import { Effect, Scope, Stream } from "effect"
import { HttpClient } from "effect/http"

/** Registers a web search provider backed by an API key integration with the same ID and name. */
export const register = Effect.fn("WebSearchProvider.register")(function* (
  ctx: Context,
  provider: {
    readonly id: string
    readonly name: string
    readonly env: string
    /** Lists the provider only while a non-empty API key resolves. */
    readonly requiresKey?: boolean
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
  const credential = Effect.gen(function* () {
    const connection = yield* ctx.integration.connection.active(provider.id)
    return connection ? yield* ctx.integration.connection.resolve(connection) : undefined
  })
  const hasKey = credential.pipe(
    Effect.map(isKey),
    Effect.orElseSucceed(() => false),
  )
  const state = { listed: provider.requiresKey ? yield* hasKey : true }
  yield* ctx.websearch.transform((editor) => {
    if (!state.listed) return
    editor.add({
      id: provider.id,
      name: provider.name,
      execute: (input) =>
        Effect.gen(function* () {
          const value = yield* credential
          if (provider.requiresKey && !isKey(value))
            return yield* Effect.fail(new Error(`Connect ${provider.name} with an API key to use web search`))
          return yield* provider.execute(input, value)
        }),
    })
  })
  if (!provider.requiresKey) return
  yield* ctx.event.subscribe({ types: ["credential.switched"] }).pipe(
    Stream.filter((event) => String(event.data.integrationID) === provider.id),
    Stream.runForEach(() =>
      Effect.gen(function* () {
        state.listed = yield* hasKey
        yield* ctx.websearch.reload()
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
})

const isKey = (value: Credential.Value | undefined) => value?.type === "key" && value.key !== ""

/** Defines a built-in HTTP-backed web search provider plugin. */
export const definePlugin = (provider: {
  readonly id: string
  readonly name: string
  readonly env: string
  readonly requiresKey?: boolean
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
        requiresKey: provider.requiresKey,
        execute: (input, credential) => provider.execute(input, credential, http, ctx),
      })
    }),
  })

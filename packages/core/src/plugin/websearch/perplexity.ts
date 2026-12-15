export * as WebSearchPerplexity from "./perplexity.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Effect, Schema, Scope, Stream } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Flag } from "../../flag.js"
import { WebSearchMcp } from "./mcp.js"

export const endpoint = "https://api.perplexity.ai/search"

const ID = "perplexity"
const NAME = "Perplexity"

const SearchResponse = Schema.Struct({
  results: Schema.Array(
    Schema.Struct({
      title: Schema.String,
      url: Schema.String,
      snippet: Schema.String,
      date: Schema.NullOr(Schema.String).pipe(Schema.optional),
    }),
  ),
})

export const Plugin = define<HttpClient.HttpClient | Scope.Scope | Flag.Service>({
  id: `opencode.websearch.${ID}`,
  effect: Effect.fn(`WebSearch.${ID}`)(function* (ctx) {
    if (!(yield* Flag.enabled("perplexity_websearch"))) return
    const http = yield* HttpClient.HttpClient
    yield* ctx.integration.transform((editor) => {
      editor.update(ID, (integration) => (integration.name = NAME))
      editor.method.update({
        integrationID: ID,
        method: { type: "key" },
      })
      editor.method.update({
        integrationID: ID,
        method: { type: "env", names: ["PERPLEXITY_API_KEY"] },
      })
    })

    // Only a resolved, non-empty key can search, so another credential type on the integration lists no provider.
    const key = Effect.fn(`WebSearch.${ID}.key`)(function* () {
      const connection = yield* ctx.integration.connection.active(ID)
      const credential = connection ? yield* ctx.integration.connection.resolve(connection) : undefined
      return credential?.type === "key" && credential.key ? credential.key : undefined
    })
    const connected = key().pipe(
      Effect.map((value) => value !== undefined),
      Effect.orElseSucceed(() => false),
    )
    const state = { connected: yield* connected }

    yield* ctx.websearch.transform((editor) => {
      if (!state.connected) return
      editor.add({
        id: ID,
        name: NAME,
        execute: (input) =>
          Effect.gen(function* () {
            const apiKey = yield* key()
            if (!apiKey) return yield* Effect.fail(new Error("Connect Perplexity with an API key to use web search"))
            const request = WebSearchMcp.postJson(
              endpoint,
              {
                query: input.query,
                max_results: 8,
              },
              {
                "User-Agent": App.useragent(ctx.app),
                "X-Pplx-Integration": `opencode/${ctx.app.version}`,
                Authorization: `Bearer ${apiKey}`,
              },
              "application/json",
            )
            const response = yield* HttpClient.withScope(HttpClient.filterStatusOk(http))
              .execute(request)
              .pipe(
                Effect.flatMap(HttpClientResponse.schemaBodyJson(SearchResponse)),
                WebSearchMcp.withTimeout("Perplexity web search"),
              )
            return response.results.map((item) => {
              const published = item.date ? Date.parse(item.date) : undefined
              return {
                url: item.url,
                title: item.title,
                ...(item.snippet ? { content: item.snippet } : {}),
                time: { ...(published !== undefined && Number.isFinite(published) ? { published } : {}) },
              }
            })
          }),
      })
    })

    yield* ctx.event.subscribe({ types: ["credential.switched"] }).pipe(
      Stream.filter((event) => String(event.data.integrationID) === ID),
      Stream.runForEach(() =>
        Effect.gen(function* () {
          state.connected = yield* connected
          yield* ctx.websearch.reload()
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
  }),
})

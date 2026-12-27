export * as WebSearchPerplexity from "./perplexity.js"

import { Effect, Schema } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { WebSearchMcp } from "./mcp.js"
import { WebSearchProvider } from "./provider.js"

export const endpoint = "https://api.perplexity.ai/search"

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

export const Plugin = WebSearchProvider.definePlugin({
  id: "perplexity",
  name: "Perplexity",
  env: "PERPLEXITY_API_KEY",
  requiresKey: true,
  execute: (input, credential, http, ctx) =>
    Effect.gen(function* () {
      const request = WebSearchMcp.postJson(
        endpoint,
        { query: input.query, max_results: 8 },
        {
          "User-Agent": App.useragent(ctx.app),
          "X-Pplx-Integration": `opencode/${ctx.app.version}`,
          ...(credential?.type === "key" ? { Authorization: `Bearer ${credential.key}` } : {}),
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

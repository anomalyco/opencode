export * as WebSearchContext from "./context.js"

import { Effect, Schema } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { WebSearchMcp } from "./mcp.js"
import { WebSearchProvider } from "./provider.js"

export const endpoint = "https://api.context.dev/v1/search"

const SearchResponse = Schema.Struct({
  results: Schema.Array(
    Schema.Struct({
      title: Schema.optional(Schema.String),
      url: Schema.String,
      description: Schema.optional(Schema.String),
    }),
  ),
})

export const Plugin = WebSearchProvider.definePlugin({
  id: "context",
  name: "Context.dev",
  env: "CONTEXTDEV_API_KEY",
  execute: (input, credential, http, ctx) =>
    Effect.gen(function* () {
      const request = WebSearchMcp.postJson(
        endpoint,
        {
          query: input.query.trim().slice(0, 500),
          limit: 8,
        },
        {
          "User-Agent": App.useragent(ctx.app),
          ...(credential?.type === "key" ? { Authorization: `Bearer ${credential.key}` } : {}),
        },
        "application/json",
      )
      const response = yield* HttpClient.withScope(HttpClient.filterStatusOk(http))
        .execute(request)
        .pipe(
          Effect.flatMap(HttpClientResponse.schemaBodyJson(SearchResponse)),
          WebSearchMcp.withTimeout("Context.dev web search"),
        )
      return response.results.map((item) => ({
        url: item.url,
        title: item.title ?? item.url,
        ...(item.description ? { content: item.description } : {}),
        time: {},
      }))
    }),
})

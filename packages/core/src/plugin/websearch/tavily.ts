export * as WebSearchTavily from "./tavily.js"

import { Effect, Schema } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { WebSearchMcp } from "./mcp.js"
import { WebSearchProvider } from "./provider.js"

export const endpoint = "https://api.tavily.com/search"

const SearchResponse = Schema.Struct({
  results: Schema.Array(
    Schema.Struct({
      title: Schema.String,
      url: Schema.String,
      content: Schema.String,
    }),
  ),
})

export const Plugin = WebSearchProvider.definePlugin({
  id: "tavily",
  name: "Tavily",
  env: "TAVILY_API_KEY",
  execute: (input, credential, http, ctx) =>
    Effect.gen(function* () {
      const request = WebSearchMcp.postJson(
        endpoint,
        {
          query: input.query,
          search_depth: "basic",
          chunks_per_source: 3,
          max_results: 8,
        },
        {
          "User-Agent": App.useragent(ctx.app),
          "X-Client-Name": "opencode2",
          ...(credential?.type === "key"
            ? { Authorization: `Bearer ${credential.key}` }
            : { "X-Tavily-Access-Mode": "keyless" }),
        },
        "application/json",
      )
      const response = yield* HttpClient.withScope(HttpClient.filterStatusOk(http))
        .execute(request)
        .pipe(
          Effect.flatMap(HttpClientResponse.schemaBodyJson(SearchResponse)),
          WebSearchMcp.withTimeout("Tavily web search"),
        )
      return response.results.map((item) => ({
        url: item.url,
        title: item.title,
        ...(item.content ? { content: item.content } : {}),
        time: {},
      }))
    }),
})

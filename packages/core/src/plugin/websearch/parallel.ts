export * as WebSearchParallel from "./parallel.js"

import { Effect, Schema } from "effect"
import { App } from "../../app.js"
import { WebSearchMcp } from "./mcp.js"
import { WebSearchProvider } from "./provider.js"

export const endpoint = "https://search.parallel.ai/mcp"

const McpInput = Schema.Struct({
  objective: Schema.String,
  search_queries: Schema.Array(Schema.String),
})

const McpOutput = Schema.Struct({
  ...WebSearchMcp.TextOutput.fields,
  structuredContent: Schema.Struct({
    results: Schema.Array(
      Schema.Struct({
        url: Schema.String,
        title: Schema.NullOr(Schema.String).pipe(Schema.optional),
        publish_date: Schema.NullOr(Schema.String).pipe(Schema.optional),
        excerpts: Schema.Array(Schema.String),
      }),
    ),
  }),
})

export const Plugin = WebSearchProvider.definePlugin({
  id: "parallel",
  name: "Parallel",
  env: "PARALLEL_API_KEY",
  execute: (input, credential, http, ctx) =>
    Effect.gen(function* () {
      const result = yield* WebSearchMcp.call(
        http,
        endpoint,
        "web_search",
        { input: McpInput, output: McpOutput },
        {
          objective: input.query,
          search_queries: [input.query],
        },
        {
          "User-Agent": App.useragent(ctx.app),
          ...(credential?.type === "key" ? { Authorization: `Bearer ${credential.key}` } : {}),
        },
      )
      return (
        result?.structuredContent.results.map((item) => {
          const published = item.publish_date ? Date.parse(item.publish_date) : undefined
          return {
            url: item.url,
            ...(item.title ? { title: item.title } : {}),
            ...(item.excerpts.length ? { content: item.excerpts.join("\n\n") } : {}),
            time: { ...(published !== undefined && Number.isFinite(published) ? { published } : {}) },
          }
        }) ?? []
      )
    }),
})

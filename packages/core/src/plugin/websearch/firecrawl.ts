export * as WebSearchFirecrawl from "./firecrawl.js"

import { Effect, Option, Schema } from "effect"
import { App } from "../../app.js"
import { WebSearchMcp } from "./mcp.js"
import { WebSearchProvider } from "./provider.js"

export const endpoint = "https://mcp.firecrawl.dev/v2/mcp"

const McpInput = Schema.Struct({
  query: Schema.String,
  limit: Schema.Number.pipe(Schema.optional),
})

const SearchResponse = Schema.fromJsonString(
  Schema.Struct({
    data: Schema.Struct({
      web: Schema.Array(
        Schema.Struct({
          url: Schema.String,
          title: Schema.NullOr(Schema.String).pipe(Schema.optional),
          description: Schema.NullOr(Schema.String).pipe(Schema.optional),
        }),
      ),
    }),
  }),
)
const decodeSearchResponse = Schema.decodeUnknownOption(SearchResponse)

export const Plugin = WebSearchProvider.definePlugin({
  id: "firecrawl",
  name: "Firecrawl",
  env: "FIRECRAWL_API_KEY",
  execute: (input, credential, http, ctx) =>
    Effect.gen(function* () {
      const result = yield* WebSearchMcp.call(
        http,
        endpoint,
        "firecrawl_search",
        { input: McpInput, output: WebSearchMcp.TextOutput },
        { query: input.query, limit: 8 },
        {
          "User-Agent": App.useragent(ctx.app),
          ...(credential?.type === "key" ? { Authorization: `Bearer ${credential.key}` } : {}),
        },
      )
      const content = result?.content.find((item) => item.text)
      const response = content ? Option.getOrUndefined(decodeSearchResponse(content.text)) : undefined
      return (
        response?.data.web.map((item) => ({
          url: item.url,
          ...(item.title ? { title: item.title } : {}),
          ...(item.description ? { content: item.description } : {}),
          time: {},
        })) ?? []
      )
    }),
})

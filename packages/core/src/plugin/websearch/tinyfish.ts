export * as WebSearchTinyFish from "./tinyfish.js"

import { Effect, Option, Schema } from "effect"
import { HttpClient } from "effect/http"
import { App } from "../../app.js"
import { WebSearchMcp } from "./mcp.js"
import { WebSearchProvider } from "./provider.js"

export const endpoint = "https://agent.tinyfish.ai/mcp"

const McpInput = Schema.Struct({
  query: Schema.String,
})

const SearchResponse = Schema.fromJsonString(
  Schema.Struct({
    results: Schema.Array(
      Schema.Struct({
        url: Schema.String,
        title: Schema.String,
        snippet: Schema.String,
      }),
    ),
  }),
)
const decodeSearchResponse = Schema.decodeUnknownOption(SearchResponse)

export const Plugin = WebSearchProvider.definePlugin({
  id: "tinyfish",
  name: "TinyFish",
  env: "TINYFISH_API_KEY",
  execute: (input, credential, http, ctx) =>
    Effect.gen(function* () {
      const headers = {
        "User-Agent": App.useragent(ctx.app),
        ...(credential?.type === "key" ? { "X-API-Key": credential.key } : { "X-TinyFish-Access-Mode": "keyless" }),
      }
      // Keyed requests are rejected without the `Mcp-Session-Id` returned by `initialize`; keyless ones are not.
      const session = credential?.type === "key" ? yield* initialize(http, headers) : undefined
      const result = yield* WebSearchMcp.call(
        http,
        endpoint,
        "search",
        { input: McpInput, output: WebSearchMcp.TextOutput },
        { query: input.query },
        { ...headers, ...(session === undefined ? {} : { "Mcp-Session-Id": session }) },
      )
      const content = result?.content.find((item) => item.text)
      const response = content ? Option.getOrUndefined(decodeSearchResponse(content.text)) : undefined
      return (
        response?.results.map((item) => ({
          url: item.url,
          title: item.title,
          ...(item.snippet ? { content: item.snippet } : {}),
          time: {},
        })) ?? []
      )
    }),
})

const initialize = (http: HttpClient.HttpClient, headers: Record<string, string>) =>
  Effect.gen(function* () {
    const client = HttpClient.withScope(HttpClient.filterStatusOk(http))
    const response = yield* client.execute(
      WebSearchMcp.postJson(
        endpoint,
        {
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion: "2025-06-18",
            capabilities: {},
            clientInfo: { name: "opencode", version: "1.0" },
          },
        },
        headers,
      ),
    )
    yield* WebSearchMcp.readBody(response, "initialize")
    const session = response.headers["mcp-session-id"]
    if (session === undefined)
      return yield* Effect.fail(new Error("TinyFish MCP initialize did not return an Mcp-Session-Id header"))
    yield* client.execute(
      WebSearchMcp.postJson(
        endpoint,
        { jsonrpc: "2.0", method: "notifications/initialized" },
        { ...headers, "Mcp-Session-Id": session },
      ),
    )
    return session
  }).pipe(WebSearchMcp.withTimeout("TinyFish initialize"))

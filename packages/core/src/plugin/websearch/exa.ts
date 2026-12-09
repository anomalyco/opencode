export * as WebSearchExa from "./exa.js"

import { Effect, Schema } from "effect"
import { WebSearchMcp } from "./mcp.js"
import { WebSearchProvider } from "./provider.js"

export const endpoint = "https://mcp.exa.ai/mcp"

const McpInput = Schema.Struct({
  query: Schema.String,
  numResults: Schema.Number.pipe(Schema.optional),
})

export const Plugin = WebSearchProvider.definePlugin({
  id: "exa",
  name: "Exa",
  env: "EXA_API_KEY",
  execute: (input, credential, http) =>
    Effect.gen(function* () {
      const url = new URL(endpoint)
      if (credential?.type === "key") url.searchParams.set("exaApiKey", credential.key)
      const result = yield* WebSearchMcp.call(
        http,
        url.toString(),
        "web_search_exa",
        { input: McpInput, output: WebSearchMcp.TextOutput },
        { query: input.query, numResults: 8 },
      )
      const content = result?.content.find((item) => item.text)
      return content ? parseResults(content.text) : []
    }),
})

function parseResults(text: string) {
  return text.split(/\n\n---\n\n/).flatMap((block) => {
    const url = block.match(/^URL:\s*(.+)$/m)?.[1]?.trim()
    if (!url) return []
    const title = block.match(/^Title:\s*(.+)$/m)?.[1]?.trim()
    const publishedText = block.match(/^Published:\s*(.+)$/m)?.[1]?.trim()
    const published = publishedText && publishedText !== "N/A" ? Date.parse(publishedText) : undefined
    const content = block.match(/^(?:Highlights|Text):\s*\n?([\s\S]*)$/m)?.[1]?.trim()
    return [
      {
        url,
        ...(title && title !== "N/A" ? { title } : {}),
        ...(content ? { content } : {}),
        time: { ...(published !== undefined && Number.isFinite(published) ? { published } : {}) },
      },
    ]
  })
}

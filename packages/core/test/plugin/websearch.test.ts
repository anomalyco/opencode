import { beforeEach, describe, expect } from "bun:test"
import { Effect, Schema } from "effect"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { WebSearch } from "@opencode/core/websearch"
import { WebSearchExa } from "@opencode/core/plugin/websearch/exa"
import { WebSearchFirecrawl } from "@opencode/core/plugin/websearch/firecrawl"
import { WebSearchMcp } from "@opencode/core/plugin/websearch/mcp"
import { WebSearchParallel } from "@opencode/core/plugin/websearch/parallel"
import { WebSearchPerplexity } from "@opencode/core/plugin/websearch/perplexity"
import { WebSearchTavily } from "@opencode/core/plugin/websearch/tavily"
import { WebSearchTinyFish } from "@opencode/core/plugin/websearch/tinyfish"
import { Document, Info } from "@opencode/schema/config"
import { withEnv } from "../fixture/env"
import { eventually } from "../lib/eventually"
import { host, integrationHost, webSearchHost } from "./host"
import {
  requests,
  signals,
  resetWebSearchFixture,
  setResponseHeaders,
  webSearchIntegrationTest,
} from "./websearch-fixture"

beforeEach(() => {
  resetWebSearchFixture(
    `event: message\ndata: ${JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      result: {
        content: [
          {
            type: "text",
            text: "Title: Effect\nURL: https://effect.website\nPublished: 2026-07-25T00:00:00.000Z\nAuthor: N/A\nHighlights:\nEffect documentation",
            _meta: { searchTime: 123 },
          },
        ],
      },
    })}\n\n`,
  )
})

const it = webSearchIntegrationTest

// The flag is off outside local and dev builds, so each Perplexity test sets it the way a user would.
const perplexityFlag = Effect.fn(function* (enabled: boolean) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: Schema.decodeUnknownSync(Info)({ experimental: { perplexity_websearch: enabled } }),
    }),
  ])
})

describe("built-in web search providers", () => {
  // Exa stands in for Parallel and Firecrawl, which share its WebSearchMcp request path.
  ;[WebSearchExa.Plugin, WebSearchTavily.Plugin, WebSearchTinyFish.Plugin].forEach((plugin) => {
    it.effect(`releases rate-limited HTTP requests for ${plugin.id} before caching their errors`, () =>
      Effect.gen(function* () {
        resetWebSearchFixture("Rate limited", 429)
        const integrations = yield* Integration.Service
        const websearch = yield* WebSearch.Service
        yield* plugin.effect(host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }))
        yield* websearch.select("random")
        expect(yield* websearch.query({ query: "limited" }).pipe(Effect.flip)).toBeInstanceOf(WebSearch.RequestError)
        expect(signals).toHaveLength(1)
        expect(signals[0]?.aborted).toBe(true)
      }),
    )
  })

  ;[WebSearchExa.Plugin, WebSearchParallel.Plugin, WebSearchFirecrawl.Plugin, WebSearchTinyFish.Plugin].forEach(
    (plugin) => {
      it.effect(`reports MCP tool errors from ${plugin.id} instead of empty results`, () =>
        Effect.gen(function* () {
          const message = "You've hit the free MCP rate limit."
          resetWebSearchFixture(
            `event: message\ndata: ${JSON.stringify({
              jsonrpc: "2.0",
              id: 1,
              result: { isError: true, content: [{ type: "text", text: message }] },
            })}\n\n`,
          )
          const integrations = yield* Integration.Service
          const websearch = yield* WebSearch.Service
          yield* plugin.effect(host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }))
          const [provider] = yield* websearch.providers()
          const error = yield* websearch.query({ query: "limited", providerID: provider?.id }).pipe(Effect.flip)
          expect(error).toBeInstanceOf(WebSearch.RequestError)
          if (!(error instanceof WebSearch.RequestError)) return
          expect(error.cause).toBeInstanceOf(WebSearchMcp.ToolError)
          expect(error.cause).toMatchObject({ message })
        }),
      )
    },
  )

  it.effect("registers a provider without an integration", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const websearch = yield* WebSearch.Service
      const registration = yield* webSearchHost(websearch).transform((editor) => {
        editor.add({
          id: "test-websearch",
          name: "Test Web Search",
          execute: (input) => Effect.succeed([{ url: "https://example.com", content: input.query, time: {} }]),
        })
      })

      expect(yield* integrations.get(Integration.ID.make("test-websearch"))).toBeUndefined()
      expect(yield* websearch.providers()).toContainEqual({
        id: WebSearch.ID.make("test-websearch"),
        name: "Test Web Search",
      })
      yield* registration.dispose
      expect(yield* websearch.providers()).not.toContainEqual({
        id: WebSearch.ID.make("test-websearch"),
        name: "Test Web Search",
      })
    }),
  )

  it.effect("registers Firecrawl with the standard key method", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const websearch = yield* WebSearch.Service
      yield* WebSearchFirecrawl.Plugin.effect(
        host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
      )

      expect(yield* integrations.get(Integration.ID.make("firecrawl"))).toMatchObject({
        id: "firecrawl",
        name: "Firecrawl",
        methods: [{ type: "key" }, { type: "env", names: ["FIRECRAWL_API_KEY"] }],
      })
    }),
  )

  it.effect("registers Exa with its MCP schema", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const websearch = yield* WebSearch.Service
      yield* WebSearchExa.Plugin.effect(
        host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
      )

      const info = yield* integrations.get(Integration.ID.make("exa"))
      expect(info).toMatchObject({
        id: "exa",
        name: "Exa",
        methods: [{ type: "key" }, { type: "env", names: ["EXA_API_KEY"] }],
      })
      yield* integrations.connection.key({ integrationID: Integration.ID.make("exa"), key: "exa secret" })
      expect(yield* websearch.query({ query: "effect typescript", providerID: WebSearch.ID.make("exa") })).toEqual(
        new WebSearch.Response({
          providerID: WebSearch.ID.make("exa"),
          results: [
            {
              url: "https://effect.website",
              title: "Effect",
              content: "Effect documentation",
              time: { published: Date.parse("2026-07-25T00:00:00.000Z") },
            },
          ],
        }),
      )
      expect(requests).toEqual([
        {
          url: `${WebSearchExa.endpoint}?exaApiKey=exa+secret`,
          headers: expect.any(Object),
          body: {
            jsonrpc: "2.0",
            id: 1,
            method: "tools/call",
            params: {
              name: "web_search_exa",
              arguments: { query: "effect typescript", numResults: 8 },
            },
          },
        },
      ])
    }),
  )

  it.effect("registers Parallel and keeps its credential in the authorization header", () =>
    Effect.gen(function* () {
      resetWebSearchFixture(
        JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          result: {
            content: [{ type: "text", text: "search results" }],
            structuredContent: {
              search_id: "search_1",
              results: [
                {
                  url: "https://effect.website",
                  title: "Effect",
                  publish_date: null,
                  excerpts: ["Effect documentation"],
                },
              ],
              warnings: null,
              usage: [{ name: "sku_search", count: 1 }],
              session_id: "ses_parallel",
            },
          },
        }),
      )
      const integrations = yield* Integration.Service
      const websearch = yield* WebSearch.Service
      yield* WebSearchParallel.Plugin.effect(
        host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
      )
      expect(yield* integrations.get(Integration.ID.make("parallel"))).toMatchObject({
        methods: [{ type: "key" }, { type: "env", names: ["PARALLEL_API_KEY"] }],
      })
      yield* integrations.connection.key({
        integrationID: Integration.ID.make("parallel"),
        key: "parallel-secret",
      })

      const output = yield* websearch.query({
        query: "effect layers",
        providerID: WebSearch.ID.make("parallel"),
      })
      expect(output).toEqual(
        new WebSearch.Response({
          providerID: WebSearch.ID.make("parallel"),
          results: [
            {
              url: "https://effect.website",
              title: "Effect",
              content: "Effect documentation",
              time: {},
            },
          ],
        }),
      )
      expect(requests[0]).toMatchObject({
        url: WebSearchParallel.endpoint,
        headers: { authorization: "Bearer parallel-secret" },
        body: {
          jsonrpc: "2.0",
          id: 1,
          method: "tools/call",
          params: {
            name: "web_search",
            arguments: {
              objective: "effect layers",
              search_queries: ["effect layers"],
            },
          },
        },
      })
      expect(JSON.stringify(output)).not.toContain("parallel-secret")
    }),
  )

  it.effect("registers Tavily with keyless and keyed Search API access", () =>
    Effect.gen(function* () {
      resetWebSearchFixture(
        JSON.stringify({
          query: "effect typescript",
          results: [
            {
              url: "https://effect.website",
              title: "Effect",
              content: "Effect documentation",
              score: 0.99,
            },
          ],
        }),
      )
      const integrations = yield* Integration.Service
      const websearch = yield* WebSearch.Service
      yield* WebSearchTavily.Plugin.effect(
        host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
      )

      expect(yield* integrations.get(Integration.ID.make("tavily"))).toMatchObject({
        id: "tavily",
        name: "Tavily",
        methods: [{ type: "key" }, { type: "env", names: ["TAVILY_API_KEY"] }],
      })
      const query = {
        query: "effect typescript",
        providerID: WebSearch.ID.make("tavily"),
      }
      expect(yield* websearch.query(query)).toEqual(
        new WebSearch.Response({
          providerID: WebSearch.ID.make("tavily"),
          results: [
            {
              url: "https://effect.website",
              title: "Effect",
              content: "Effect documentation",
              time: {},
            },
          ],
        }),
      )
      expect(requests[0]).toMatchObject({
        url: WebSearchTavily.endpoint,
        headers: { "x-client-name": "opencode2", "x-tavily-access-mode": "keyless" },
        body: {
          query: "effect typescript",
          search_depth: "basic",
          chunks_per_source: 3,
          max_results: 8,
        },
      })
      expect(requests[0]?.headers.authorization).toBeUndefined()

      yield* integrations.connection.key({
        integrationID: Integration.ID.make("tavily"),
        key: "tavily-secret",
      })
      yield* websearch.query(query)
      expect(requests[1]).toMatchObject({
        headers: { authorization: "Bearer tavily-secret", "x-client-name": "opencode2" },
      })
      expect(requests[1]?.headers["x-tavily-access-mode"]).toBeUndefined()
    }),
  )

  it.effect("offers Perplexity web search only while a key is connected", () =>
    withEnv({ PERPLEXITY_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        yield* perplexityFlag(true)
        resetWebSearchFixture(
          JSON.stringify({
            id: "search_1",
            results: [
              {
                url: "https://effect.website",
                title: "Effect",
                snippet: "Effect documentation",
                date: "2026-07-25",
                last_updated: "2026-07-26",
              },
              {
                url: "https://effect.website/docs",
                title: "Effect Docs",
                snippet: "Getting started",
                last_updated: "2026-07-26",
              },
            ],
          }),
        )
        const bus = yield* Bus.Service
        const integrations = yield* Integration.Service
        const websearch = yield* WebSearch.Service
        yield* WebSearchPerplexity.Plugin.effect(
          host({
            integration: integrationHost(integrations),
            websearch: webSearchHost(websearch),
            event: { subscribe: () => bus.subscribe([Credential.Event.Switched]) as never },
          }),
        )

        expect(yield* integrations.get(Integration.ID.make("perplexity"))).toMatchObject({
          id: "perplexity",
          name: "Perplexity",
          methods: [{ type: "key" }, { type: "env", names: ["PERPLEXITY_API_KEY"] }],
        })
        expect(yield* websearch.providers()).toEqual([])

        yield* integrations.connection.key({
          integrationID: Integration.ID.make("perplexity"),
          key: "perplexity-secret",
        })
        expect(yield* eventually(websearch.providers(), (providers) => providers.length > 0)).toEqual([
          { id: WebSearch.ID.make("perplexity"), name: "Perplexity" },
        ])
        const output = yield* websearch.query({
          query: "effect typescript",
          providerID: WebSearch.ID.make("perplexity"),
        })
        expect(output).toEqual(
          new WebSearch.Response({
            providerID: WebSearch.ID.make("perplexity"),
            results: [
              {
                url: "https://effect.website",
                title: "Effect",
                content: "Effect documentation",
                time: { published: Date.parse("2026-07-25") },
              },
              {
                url: "https://effect.website/docs",
                title: "Effect Docs",
                content: "Getting started",
                time: {},
              },
            ],
          }),
        )
        expect(requests[0]).toMatchObject({
          url: WebSearchPerplexity.endpoint,
          headers: { authorization: "Bearer perplexity-secret", "x-pplx-integration": "opencode/test" },
          body: {
            query: "effect typescript",
            max_results: 8,
          },
        })
        expect(JSON.stringify(output)).not.toContain("perplexity-secret")

        const active = yield* integrations.connection.active(Integration.ID.make("perplexity"))
        if (active?.type !== "credential") return yield* Effect.fail(new Error("Expected a stored key"))
        const error = yield* websearch
          .query(
            { query: "after disconnect", providerID: WebSearch.ID.make("perplexity") },
            { onProvider: () => integrations.connection.remove(active.id) },
          )
          .pipe(Effect.flip)
        expect(error).toBeInstanceOf(WebSearch.RequestError)
        expect(requests).toHaveLength(1)
        yield* eventually(websearch.providers(), (providers) => providers.length === 0)
      }),
    ),
  )

  it.effect("lists Perplexity web search when PERPLEXITY_API_KEY is set in the environment", () =>
    withEnv({ PERPLEXITY_API_KEY: "perplexity-env-secret" }, () =>
      Effect.gen(function* () {
        yield* perplexityFlag(true)
        resetWebSearchFixture(
          JSON.stringify({
            id: "search_env",
            results: [
              {
                url: "https://effect.website",
                title: "Effect",
                snippet: "Effect documentation",
                date: "2026-07-25",
              },
            ],
          }),
        )
        const integrations = yield* Integration.Service
        const websearch = yield* WebSearch.Service
        yield* WebSearchPerplexity.Plugin.effect(
          host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
        )

        expect(yield* websearch.providers()).toContainEqual({
          id: WebSearch.ID.make("perplexity"),
          name: "Perplexity",
        })
        yield* websearch.query({
          query: "effect typescript",
          providerID: WebSearch.ID.make("perplexity"),
        })
        expect(requests[0]).toMatchObject({
          url: WebSearchPerplexity.endpoint,
          headers: { authorization: "Bearer perplexity-env-secret", "x-pplx-integration": "opencode/test" },
          body: {
            query: "effect typescript",
            max_results: 8,
          },
        })
      }),
    ),
  )

  it.effect("registers nothing for Perplexity while its flag is off, even with a key connected", () =>
    withEnv({ PERPLEXITY_API_KEY: "perplexity-env-secret" }, () =>
      Effect.gen(function* () {
        yield* perplexityFlag(false)
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        const websearch = yield* WebSearch.Service
        yield* credentials.create({
          integrationID: Integration.ID.make("perplexity"),
          value: Credential.Key.make({ type: "key", key: "perplexity-secret" }),
        })
        yield* WebSearchPerplexity.Plugin.effect(
          host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
        )

        expect(yield* integrations.get(Integration.ID.make("perplexity"))).toBeUndefined()
        expect(yield* websearch.providers()).toEqual([])
      }),
    ),
  )

  ;[
    Credential.External.make({ type: "external", methodID: Integration.MethodID.make("sso") }),
    Credential.Key.make({ type: "key", key: "" }),
  ].forEach((value) => {
    it.effect(`registers no Perplexity web search for a connected ${value.type} credential without a usable key`, () =>
      withEnv({ PERPLEXITY_API_KEY: undefined }, () =>
        Effect.gen(function* () {
          yield* perplexityFlag(true)
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const websearch = yield* WebSearch.Service
          yield* credentials.create({ integrationID: Integration.ID.make("perplexity"), value })
          yield* WebSearchPerplexity.Plugin.effect(
            host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
          )

          expect(yield* integrations.connection.active(Integration.ID.make("perplexity"))).toBeDefined()
          expect(yield* websearch.providers()).toEqual([])
        }),
      ),
    )
  })

  it.effect("releases rate-limited HTTP requests for Perplexity before caching their errors", () =>
    withEnv({ PERPLEXITY_API_KEY: "perplexity-env-secret" }, () =>
      Effect.gen(function* () {
        yield* perplexityFlag(true)
        resetWebSearchFixture("Rate limited", 429)
        const integrations = yield* Integration.Service
        const websearch = yield* WebSearch.Service
        yield* WebSearchPerplexity.Plugin.effect(
          host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
        )
        const error = yield* websearch
          .query({ query: "limited", providerID: WebSearch.ID.make("perplexity") })
          .pipe(Effect.flip)
        expect(error).toBeInstanceOf(WebSearch.RequestError)
        expect(signals).toHaveLength(1)
        expect(signals[0]?.aborted).toBe(true)
      }),
    ),
  )

  it.effect("registers TinyFish with keyless and keyed MCP search access", () =>
    Effect.gen(function* () {
      resetWebSearchFixture(
        JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          result: {
            content: [
              {
                type: "text",
                text: JSON.stringify({
                  query: "effect typescript",
                  results: [
                    {
                      position: 1,
                      site_name: "effect.website",
                      snippet: "Effect documentation",
                      title: "Effect",
                      url: "https://effect.website",
                    },
                  ],
                  total_results: 1,
                  page: 0,
                }),
              },
            ],
          },
        }),
      )
      const integrations = yield* Integration.Service
      const websearch = yield* WebSearch.Service
      yield* WebSearchTinyFish.Plugin.effect(
        host({ integration: integrationHost(integrations), websearch: webSearchHost(websearch) }),
      )

      expect(yield* integrations.get(Integration.ID.make("tinyfish"))).toMatchObject({
        id: "tinyfish",
        name: "TinyFish",
        methods: [{ type: "key" }, { type: "env", names: ["TINYFISH_API_KEY"] }],
      })
      expect(yield* websearch.query({ query: "effect typescript", providerID: WebSearch.ID.make("tinyfish") })).toEqual(
        new WebSearch.Response({
          providerID: WebSearch.ID.make("tinyfish"),
          results: [
            {
              url: "https://effect.website",
              title: "Effect",
              content: "Effect documentation",
              time: {},
            },
          ],
        }),
      )
      expect(requests[0]).toMatchObject({
        url: WebSearchTinyFish.endpoint,
        headers: { "x-tinyfish-access-mode": "keyless" },
        body: {
          jsonrpc: "2.0",
          id: 1,
          method: "tools/call",
          params: {
            name: "search",
            arguments: { query: "effect typescript" },
          },
        },
      })
      expect(requests[0]?.headers.authorization).toBeUndefined()

      yield* integrations.connection.key({
        integrationID: Integration.ID.make("tinyfish"),
        key: "tinyfish-secret",
      })
      setResponseHeaders({ "mcp-session-id": "ses_tinyfish" })
      yield* websearch.query({ query: "effect typescript", providerID: WebSearch.ID.make("tinyfish") })
      expect(requests[1]?.body).toMatchObject({ method: "initialize" })
      expect(requests[2]?.body).toMatchObject({ method: "notifications/initialized" })
      expect(requests[3]).toMatchObject({
        headers: { "x-api-key": "tinyfish-secret", "mcp-session-id": "ses_tinyfish" },
        body: { method: "tools/call" },
      })
      expect(requests[3]?.headers["x-tinyfish-access-mode"]).toBeUndefined()
    }),
  )
})

describe("WebSearchMcp.parseResponse", () => {
  const output = Schema.Struct({ value: Schema.String })
  const events = (...messages: object[]) =>
    messages.map((message) => `event: message\ndata: ${JSON.stringify(message)}\n\n`).join("")

  it.effect("reads compact and multiline SSE data fields as complete MCP responses", () =>
    Effect.gen(function* () {
      const compact = 'data:{"id":1,"result":{"value":"compact"}}\n\n'
      const multiline = 'event: message\r\ndata: {"id":1,\r\ndata:"result":{"value":"split"}}\r\n\r\n'
      expect(yield* WebSearchMcp.parseResponse(compact, output)).toEqual({ value: "compact" })
      expect(yield* WebSearchMcp.parseResponse(multiline, output)).toEqual({ value: "split" })
      expect(yield* WebSearchMcp.parseResponse(compact.trimEnd(), output)).toEqual({ value: "compact" })
    }),
  )

  it.effect("skips notifications and requests sent ahead of the response (#61887)", () =>
    Effect.gen(function* () {
      const body = events(
        { jsonrpc: "2.0", method: "notifications/message", params: { level: "info", data: "searching" } },
        { jsonrpc: "2.0", id: 7, method: "ping" },
        { jsonrpc: "2.0", id: 1, result: { value: "found" } },
      )
      expect(yield* WebSearchMcp.parseResponse(body, output)).toEqual({ value: "found" })
      expect(
        (yield* WebSearchMcp.parseResponse(
          events({ jsonrpc: "2.0", id: 1, error: { code: -32000, message: "quota exceeded" } }),
          output,
        ).pipe(Effect.flip)).message,
      ).toBe("quota exceeded")
    }),
  )
})

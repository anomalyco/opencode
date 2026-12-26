import { describe, expect } from "bun:test"
import { Context, Effect, Layer, Schema } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { Flag } from "@opencode/core/flag"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Permission } from "@opencode/core/permission"
import { KV } from "@opencode/core/kv"
import { Form } from "@opencode/core/form"
import { WebSearch } from "@opencode/core/websearch"
import { Session } from "@opencode/core/session"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { Tool } from "@opencode/core/tool"
import { WebSearchTool } from "@opencode/core/tool/plugin/websearch"
import { WebSearchMcp } from "@opencode/core/plugin/websearch/mcp"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { toolIdentity, executeTool, registerToolPlugin, toolDefinitions, toolNodeReplacements } from "./lib/tool"
import { webSearchHost } from "./plugin/host"
import { TestWebSearch } from "./lib/websearch"

const webSearchToolNode = makeLocationNode({
  name: "test/websearch-tool-plugin",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      const websearch = yield* WebSearch.Service
      yield* registerToolPlugin(WebSearchTool.Plugin, {
        websearch: webSearchHost(websearch),
      })
    }),
  ),
  deps: [Tool.node, Permission.node, WebSearch.node, Form.node, Config.node, Flag.node],
})

const sessionID = Session.ID.make("ses_websearch_test")
const providers = [
  { id: WebSearch.ID.make("exa"), name: "Exa" },
  { id: WebSearch.ID.make("parallel"), name: "Parallel" },
]

class Fixture {
  assertions: Permission.AssertInput[] = []
  events: string[] = []
  formRequests: Form.CreateInput[] = []
  formResponse: Form.TerminalState = { status: "cancelled" }
  formResponses: Form.TerminalState[] = []
  formWait = Effect.void
  error: unknown
  results: readonly WebSearch.Result[] = [
    { url: "https://example.com", title: "Search results", content: "search results", time: {} },
  ]
}

const it = testEffect(Layer.mergeAll(TestWebSearch.layer, Layer.succeed(Flag.Overrides, undefined)))
const codeModeIt = testEffect(Layer.mergeAll(TestWebSearch.layer, Layer.succeed(Flag.Overrides, "full_codemode")))
const setup = Effect.gen(function* () {
  const fixture = new Fixture()
  const websearch = yield* TestWebSearch.Service
  const kv = yield* KV.Service
  yield* websearch.transform((editor) =>
    providers.forEach((provider) =>
      editor.add({
        ...provider,
        execute: () =>
          Effect.gen(function* () {
            fixture.events.push("query")
            if (fixture.error !== undefined) return yield* Effect.fail(fixture.error)
            return fixture.results
          }),
      }),
    ),
  )
  const context = yield* Layer.build(
    AppNodeBuilder.build(LayerNode.group([Tool.node, webSearchToolNode]), [
      ...toolNodeReplacements(
        permissionLayer({
          assert: (input) =>
            Effect.sync(() => {
              fixture.events.push("permission")
              fixture.assertions.push(input)
            }),
        }),
      ),
      WebSearch.node.replace(Layer.succeed(WebSearch.Service, websearch)),
      Form.node.replace(
        Layer.mock(Form.Service, {
          ask: (input) =>
            Effect.gen(function* () {
              fixture.formRequests.push(input)
              yield* fixture.formWait
              return fixture.formResponses.shift() ?? fixture.formResponse
            }),
        }),
      ),
    ]),
  )
  return Object.assign(fixture, { websearch, kv, registry: Context.get(context, Tool.Service) })
})

describe("WebSearchTool registration", () => {
  it.effect("asserts permission before delegating to WebSearch", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      const registry = fixture.registry
      yield* fixture.websearch.select(WebSearch.ID.make("exa"))

      expect((yield* toolDefinitions(registry)).map((tool) => tool.name)).toEqual(["websearch", "execute"])
      expect(
        yield* executeTool(registry, {
          sessionID,
          ...toolIdentity,
          call: {
            type: "tool-call",
            id: "call-search",
            name: "websearch",
            input: { query: "effect typescript" },
          },
        }),
      ).toMatchObject({
        status: "completed",
        output: [{ url: "https://example.com", title: "Search results", content: "search results" }],
        content: [{ type: "text", text: "## [Search results](https://example.com)\n\nsearch results" }],
      })
      expect(fixture.assertions).toMatchObject([
        {
          sessionID,
          action: "websearch",
          resources: ["effect typescript"],
          save: ["*"],
          metadata: { query: "effect typescript" },
        },
      ])
      expect(fixture.websearch.queries).toEqual([
        {
          query: "effect typescript",
          providerID: undefined,
        },
      ])
      expect(fixture.events).toEqual(["permission", "query"])
      expect(fixture.websearch.sessionIDs).toEqual([sessionID])
    }),
  )

  codeModeIt.effect("pins websearch in the Code Mode catalog with full_codemode", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      const snapshot = yield* fixture.registry.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["execute"])
      expect(snapshot.codeModeCatalog?.tools).toMatchObject([{ type: "tool", name: "websearch", pinned: true }])
    }),
  )

  it.effect("returns flat results and keeps the provider in metadata", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      yield* fixture.websearch.select(WebSearch.ID.make("parallel"))
      fixture.results = [
        {
          url: "https://effect.website",
          title: "Effect",
          content: "parallel results",
          time: { published: Date.parse("2026-07-25T00:00:00.000Z") },
        },
      ]
      const registry = fixture.registry

      expect(
        yield* executeTool(registry, {
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-parallel", name: "websearch", input: { query: "effect layers" } },
        }),
      ).toEqual({
        status: "completed",
        output: [
          {
            url: "https://effect.website",
            title: "Effect",
            content: "parallel results",
            published: Date.parse("2026-07-25T00:00:00.000Z"),
          },
        ],
        content: [
          {
            type: "text",
            text: "## [Effect](https://effect.website)\nPublished: 2026-07-25T00:00:00.000Z\n\nparallel results",
          },
        ],
        metadata: { provider: "parallel" },
      })
    }),
  )

  it.effect("uses the concise no-results fallback", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      yield* fixture.websearch.select(WebSearch.ID.make("exa"))
      fixture.results = []
      const registry = fixture.registry

      expect(
        yield* executeTool(registry, {
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-empty", name: "websearch", input: { query: "nothing" } },
        }),
      ).toMatchObject({
        status: "completed",
        output: [],
        content: [{ type: "text", text: WebSearchTool.NO_RESULTS }],
      })
    }),
  )

  it.effect("asks once and uses the default provider when web search is first enabled", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      fixture.formResponse = { status: "answered", answer: { choice: "allow" } }
      const registry = fixture.registry

      const first = yield* executeTool(registry, {
        sessionID,
        ...toolIdentity,
        call: { type: "tool-call", id: "call-enable", name: "websearch", input: { query: "effect" } },
      })
      expect(first.status).toBe("completed")
      expect(["exa", "parallel"]).toContain(first.metadata?.provider)
      expect(fixture.websearch.sessionIDs).toEqual([sessionID, sessionID])
      expect(yield* fixture.kv.get(WebSearch.ProviderKey)).toBe("random")
      expect(fixture.websearch.queries).toHaveLength(2)
      expect(fixture.formRequests).toEqual([
        {
          sessionID,
          title: "Web Search",
          metadata: { kind: "websearch.provider" },
          fields: [
            {
              key: "choice",
              description: "Allow OpenCode to search the web for up-to-date information?",
              type: "string",
              required: true,
              custom: false,
              options: [
                {
                  value: "allow",
                  label: "Allow search via Exa, Parallel",
                },
                {
                  value: "choose",
                  label: "Choose another provider",
                },
                { value: "disable", label: "Disable web search" },
              ],
            },
          ],
        },
      ])

      const second = yield* executeTool(registry, {
        sessionID,
        ...toolIdentity,
        call: { type: "tool-call", id: "call-enabled", name: "websearch", input: { query: "effect schema" } },
      })
      expect(second.status).toBe("completed")
      expect(["exa", "parallel"]).toContain(second.metadata?.provider)
      expect(second.metadata?.provider).toBe(first.metadata?.provider)
      expect(fixture.formRequests).toHaveLength(1)
      expect(fixture.websearch.queries).toHaveLength(3)
    }),
  )

  it.effect("honors automatic consent when the configured provider is unavailable", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      yield* fixture.websearch.transform((editor) => editor.default.set(WebSearch.ID.make("missing")))
      fixture.formResponse = { status: "answered", answer: { choice: "allow" } }
      const result = yield* executeTool(fixture.registry, {
        sessionID,
        ...toolIdentity,
        call: { type: "tool-call", id: "call-missing", name: "websearch", input: { query: "effect" } },
      })
      expect(result.status).toBe("completed")
      expect(yield* fixture.kv.get(WebSearch.ProviderKey)).toBe("random")
      expect(result.metadata?.provider).toBe(
        (yield* fixture.websearch.query({ query: "next" }, { sessionID })).providerID,
      )
      expect(fixture.formRequests).toHaveLength(1)
    }),
  )

  it.effect("asks a second form when choosing another provider", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      fixture.formResponses.push(
        { status: "answered", answer: { choice: "choose" } },
        { status: "answered", answer: { provider: "parallel" } },
      )
      const registry = fixture.registry

      expect(
        yield* executeTool(registry, {
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-choose", name: "websearch", input: { query: "effect" } },
        }),
      ).toMatchObject({ status: "completed", metadata: { provider: "parallel" } })
      expect(yield* fixture.kv.get(WebSearch.ProviderKey)).toBe(WebSearch.ID.make("parallel"))
      expect(fixture.websearch.queries).toHaveLength(2)
      expect(fixture.websearch.queries[1]?.providerID).toBe(WebSearch.ID.make("parallel"))
      expect(fixture.formRequests[1]).toEqual({
        sessionID,
        title: "Choose a web search provider",
        metadata: { kind: "websearch.provider" },
        fields: [
          {
            key: "provider",
            description: "Choose a provider for web search.",
            type: "string",
            required: true,
            custom: false,
            options: [
              { value: "exa", label: "Exa" },
              { value: "parallel", label: "Parallel" },
            ],
          },
        ],
      })
    }),
  )

  it.effect("shares provider consent across concurrent searches", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      fixture.formResponse = { status: "answered", answer: { choice: "allow" } }
      fixture.formWait = fixture.websearch.wait(5)
      const registry = fixture.registry

      const results = yield* Effect.all(
        Array.from({ length: 5 }, (_, index) =>
          executeTool(registry, {
            sessionID,
            ...toolIdentity,
            call: {
              type: "tool-call",
              id: `call-concurrent-${index}`,
              name: "websearch",
              input: { query: `effect ${index}` },
            },
          }),
        ),
        { concurrency: "unbounded" },
      )

      expect(results.every((item) => item.status === "completed")).toBe(true)
      expect(fixture.formRequests).toHaveLength(1)
      expect(yield* fixture.kv.get(WebSearch.ProviderKey)).toBe("random")
    }),
  )

  it.effect("persists the choice to disable web search", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      fixture.formResponse = { status: "answered", answer: { choice: "disable" } }
      const registry = fixture.registry

      expect(
        yield* executeTool(registry, {
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-disable", name: "websearch", input: { query: "effect" } },
        }),
      ).toMatchObject({ status: "error" })
      expect(yield* fixture.kv.get(WebSearch.ProviderKey)).toBe(false)
      expect(yield* fixture.websearch.default().pipe(Effect.flip)).toBeInstanceOf(WebSearch.DisabledError)
      expect(fixture.websearch.queries).toHaveLength(1)
    }),
  )

  it.effect("keeps provider progress, output, and metadata accurate across automatic failover", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      yield* fixture.websearch.select("random")
      const first = (yield* fixture.websearch.query({ query: "seed" }, { sessionID })).providerID
      yield* fixture.websearch.transform((editor) =>
        editor.add({
          id: first,
          name: first,
          execute: () => Effect.fail(TestWebSearch.httpError()),
        }),
      )
      const progress: Tool.Metadata[] = []
      const tools = yield* fixture.registry.snapshot()
      const result = yield* tools.execute({
        sessionID,
        ...toolIdentity,
        call: { type: "tool-call", id: "call-failover", name: "websearch", input: { query: "effect" } },
        progress: (metadata) =>
          Effect.sync(() => {
            progress.push(metadata)
          }),
      })
      const replacement = WebSearch.ID.make(first === "exa" ? "parallel" : "exa")
      expect(progress).toEqual([{ provider: first }, { provider: replacement }])
      expect(result).toMatchObject({
        output: [{ url: "https://example.com", title: "Search results", content: "search results" }],
        metadata: { provider: replacement },
      })
      expect(fixture.formRequests).toEqual([])
      expect((yield* fixture.websearch.query({ query: "next" }, { sessionID })).providerID).toBe(replacement)
    }),
  )

  it.effect("does not reopen consent when all automatic providers are cooling down", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      yield* fixture.websearch.select("random")
      fixture.error = TestWebSearch.httpError()
      const tools = yield* fixture.registry.snapshot()
      yield* Effect.forEach(["first", "cooling"], (query) =>
        Effect.gen(function* () {
          const error = yield* tools
            .execute({
              sessionID,
              ...toolIdentity,
              call: { type: "tool-call", id: `call-${query}`, name: "websearch", input: { query } },
            })
            .pipe(Effect.flip)
          expect(toSessionError(error)).toEqual({
            type: "tool.execution",
            message: expect.stringMatching(/^Web search rate limited \(HTTP 429\) via (exa|parallel)$/),
          })
          expect(error.metadata).toMatchObject({ provider: expect.stringMatching(/^(exa|parallel)$/) })
        }),
      )
      expect(fixture.events.filter((event) => event === "query")).toHaveLength(2)
      expect(fixture.formRequests).toEqual([])
    }),
  )

  it.effect("explains disabled provider configuration", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      const tools = yield* fixture.registry.snapshot()
      yield* fixture.websearch.select(false)
      const disabled = yield* tools
        .execute({
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-provider-disabled", name: "websearch", input: { query: "effect" } },
        })
        .pipe(Effect.flip)
      expect(toSessionError(disabled)).toEqual({
        type: "tool.execution",
        message: "Web search is disabled. Set websearch.provider or choose a provider to enable it.",
      })
    }),
  )

  it.effect("explains when no web search provider is configured", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      yield* fixture.websearch.transform((editor) => {
        editor.list().forEach((provider) => editor.remove(provider.id))
      })
      const tools = yield* fixture.registry.snapshot()
      const error = yield* tools
        .execute({
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-provider-required", name: "websearch", input: { query: "effect" } },
        })
        .pipe(Effect.flip)
      expect(toSessionError(error)).toEqual({
        type: "tool.execution",
        message: "No web search provider is configured. Connect a provider or set a search API key (https://opencode.ai/docs/websearch).",
      })
    }),
  )

  it.effect("reports the provider message for MCP tool errors", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      const tools = yield* fixture.registry.snapshot()
      yield* fixture.websearch.select(WebSearch.ID.make("exa"))
      fixture.error = new WebSearchMcp.ToolError({ message: "You've hit the free MCP rate limit." })
      const error = yield* tools
        .execute({
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-mcp-error", name: "websearch", input: { query: "effect" } },
        })
        .pipe(Effect.flip)
      expect(toSessionError(error)).toEqual({
        type: "tool.execution",
        message: "Web search failed via exa: You've hit the free MCP rate limit.",
      })
      expect(error.metadata).toEqual({ provider: "exa" })
    }),
  )

  it.effect("reports safe HTTP failures with the attempted provider", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      const registry = fixture.registry
      const tools = yield* registry.snapshot()
      yield* fixture.websearch.transform((editor) =>
        editor.add({
          id: WebSearch.ID.make("opencode"),
          name: "OpenCode Web Search",
          execute: () => Effect.fail(fixture.error),
        }),
      )

      yield* Effect.forEach(
        [
          { provider: "exa", status: 402, message: "Web search request failed (HTTP 402) via exa" },
          {
            provider: "opencode",
            status: 402,
            message:
              "OpenCode Web Search requires payment (HTTP 402). Check workspace credits in Console → Settings → Billing or choose another websearch.provider.",
          },
          { provider: "exa", status: 403, message: "Web search request failed (HTTP 403) via exa" },
          {
            provider: "exa",
            status: 429,
            retryAfter: "120",
            message: "Web search rate limited (HTTP 429) via exa (Retry-After: 120)",
          },
          { provider: "exa", status: 429, message: "Web search rate limited (HTTP 429) via exa" },
          { provider: "exa", status: 401, message: "Web search authentication failed (HTTP 401) via exa" },
          { provider: "opencode", status: 401, message: "Web search authentication failed (HTTP 401) via opencode" },
          { provider: "opencode", status: 429, message: "Web search rate limited (HTTP 429) via opencode" },
        ],
        ({ provider, status, retryAfter, message }, index) =>
          Effect.gen(function* () {
            yield* fixture.websearch.select(WebSearch.ID.make(provider))
            fixture.error = TestWebSearch.httpError(status, retryAfter, "https://mcp.exa.ai/mcp?exaApiKey=secret")
            const progress: Tool.Metadata[] = []
            const error = yield* tools
              .execute({
                sessionID,
                ...toolIdentity,
                call: {
                  type: "tool-call",
                  id: `call-http-${index}`,
                  name: "websearch",
                  input: { query: "effect" },
                },
                progress: (metadata) => Effect.sync(() => progress.push(metadata)),
              })
              .pipe(Effect.flip)

            const sessionError = toSessionError(error)
            expect(sessionError).toEqual({ type: "tool.execution", message })
            expect(sessionError.message).not.toContain("secret")
            expect(error.metadata).toEqual({ provider })
            expect(progress).toEqual([{ provider }])
          }),
        { discard: true },
      )
    }),
  )

  it.effect("reports provider and safe cause for non-HTTP request failures", () =>
    Effect.gen(function* () {
      const fixture = yield* setup
      const tools = yield* fixture.registry.snapshot()
      yield* fixture.websearch.select(WebSearch.ID.make("exa"))
      const schemaError = yield* Schema.decodeUnknownEffect(Schema.Number)("sensitive response body").pipe(Effect.flip)
      const cases = [
        {
          name: "transport",
          error: TestWebSearch.transportError(
            new Error("fetch failed for https://mcp.exa.ai/mcp?exaApiKey=secret"),
            "https://mcp.exa.ai/mcp?exaApiKey=secret",
          ),
          message: "Web search network error via exa: fetch failed for https://mcp.exa.ai/mcp?exaApiKey=REDACTED",
          absent: "secret",
        },
        {
          name: "decode",
          error: TestWebSearch.decodeError(200, "sensitive response body"),
          message: "Web search invalid response (HTTP 200) via exa",
          absent: "sensitive response body",
        },
        {
          name: "timeout",
          error: new Error("Tavily web search request timed out"),
          message: "Web search failed via exa: Tavily web search request timed out",
        },
        {
          name: "schema",
          error: schemaError,
          message: "Web search invalid response via exa",
          absent: "sensitive response body",
        },
        {
          name: "provider",
          error: new Error("OpenCode Console connection changed"),
          message: "Web search failed via exa: OpenCode Console connection changed",
        },
      ]
      yield* Effect.forEach(
        cases,
        (item, index) =>
          Effect.gen(function* () {
            fixture.error = item.error
            const error = yield* tools
              .execute({
                sessionID,
                ...toolIdentity,
                call: {
                  type: "tool-call",
                  id: `call-${item.name}-${index}`,
                  name: "websearch",
                  input: { query: "effect" },
                },
              })
              .pipe(Effect.flip)
            const sessionError = toSessionError(error)
            expect(sessionError).toEqual({ type: "tool.execution", message: item.message })
            if (item.absent) expect(sessionError.message).not.toContain(item.absent)
            expect(error.metadata).toEqual({ provider: "exa" })
          }),
        { discard: true },
      )
    }),
  )

  it.effect("redacts credentials, truncates details, and covers remaining request error categories", () =>
    Effect.gen(function* () {
      const requestError = (cause: unknown) =>
        new WebSearch.RequestError({ providerID: WebSearch.ID.make("exa"), cause })

      const redacted = WebSearch.describeRequestError(
        requestError(
          TestWebSearch.transportError(
            new Error(
              'Authorization: Basic dXNlcjpwYXNz, Bearer sk-abc123 apiKey=secret1 token:secret2 "token":"secret3" https://user:pw@host/x wss://user:pw@host',
            ),
          ),
        ),
      )
      expect(redacted).toContain("Authorization: REDACTED")
      expect(redacted).toContain("Bearer REDACTED")
      expect(redacted).toContain("apiKey=REDACTED")
      expect(redacted).toContain("token:REDACTED")
      expect(redacted).toContain('"token":"REDACTED"')
      expect(redacted).toContain("https://REDACTED:REDACTED@host/x")
      expect(redacted).toContain("wss://REDACTED:REDACTED@host")
      for (const secret of ["dXNlcjpwYXNz", "sk-abc123", "secret1", "secret2", "secret3", "user:pw"])
        expect(redacted).not.toContain(secret)

      expect(WebSearch.describeRequestError(requestError(new Error("x".repeat(1000))))).toBe(
        `Web search failed via exa: ${"x".repeat(300)}…`,
      )

      expect(WebSearch.describeRequestError(requestError(TestWebSearch.emptyBodyError(204)))).toBe(
        "Web search empty response (HTTP 204) via exa",
      )
      expect(WebSearch.describeRequestError(requestError(TestWebSearch.invalidUrlError(new Error("bad url"))))).toBe(
        "Web search invalid request URL via exa: bad url",
      )

      const schemaError = yield* Schema.decodeUnknownEffect(Schema.Number)("sensitive request body").pipe(Effect.flip)
      const encodeMessage = WebSearch.describeRequestError(requestError(TestWebSearch.encodeError(schemaError)))
      expect(encodeMessage).toBe("Web search request encoding error via exa")
      expect(encodeMessage).not.toContain("sensitive request body")

      const syntaxMessage = WebSearch.describeRequestError(
        requestError(new SyntaxError('Unexpected token in JSON: "sensitive response body"')),
      )
      expect(syntaxMessage).toBe("Web search invalid response via exa")
      expect(syntaxMessage).not.toContain("sensitive response body")

      const nested = Object.assign(new Error("connection failed"), { code: "ECONNREFUSED" })
      const fetchError = Object.assign(new Error("fetch failed"), { cause: nested })
      expect(WebSearch.describeRequestError(requestError(TestWebSearch.transportError(fetchError)))).toBe(
        "Web search network error via exa: fetch failed: connection failed: ECONNREFUSED",
      )
      expect(
        WebSearch.describeRequestError(
          requestError(TestWebSearch.transportError(new Error("fetch failed"), undefined, "   ")),
        ),
      ).toBe("Web search network error via exa: fetch failed")
      expect(WebSearch.describeRequestError(requestError(Object.assign(new Error(""), { _tag: "Plugin.Error" })))).toBe(
        "Web search failed via exa: Plugin.Error",
      )
    }),
  )
})

import { expect } from "bun:test"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { define } from "@opencode/plugin/effect/plugin"
import { Context, Effect, Layer, Schema } from "effect"
import { HttpEffect, HttpRouter, HttpServer } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { TestWebSearch } from "../../core/test/lib/websearch"
import { createEmbeddedRoutes } from "../src/routes"
import { pluginsLoaded } from "./fixture/routes"

it.live("returns safe provider diagnostics from the web search route", () =>
  Effect.gen(function* () {
    const directory = yield* tmpdirScoped()
    const context = yield* Layer.build(
      createEmbeddedRoutes({
        database: { path: ":memory:" },
        models: { fetch: false },
        config: { directory: directory.path, project: false, content: "{}" },
        fs: { filewatcher: false },
      }).pipe(Layer.provide(HttpServer.layerServices)),
    )
    const sdk = Context.get(context, SdkPlugins.Service)
    const failure: { error: unknown } = { error: undefined }
    yield* sdk.register(
      define({
        id: "failing-websearch",
        effect: (ctx) =>
          ctx.websearch
            .transform((editor) => {
              editor.add({
                id: "exa",
                name: "Exa",
                execute: () => Effect.fail(failure.error),
              })
            })
            .pipe(Effect.asVoid, Effect.orDie),
      }),
    )
    const handler = Context.get(context, HttpRouter.HttpRouter)
      .asHttpEffect()
      .pipe(HttpEffect.toWebHandlerWith(context))
    yield* pluginsLoaded(context, directory.path)
    const schemaError = yield* Schema.decodeUnknownEffect(Schema.Number)("sensitive response body").pipe(Effect.flip)
    const cases = [
      {
        name: "rate-limit",
        error: TestWebSearch.httpError(429, "120", "https://mcp.exa.ai/mcp?exaApiKey=secret"),
        message: "Web search rate limited (HTTP 429) via exa (Retry-After: 120)",
        absent: "secret",
      },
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
      (item) =>
        Effect.gen(function* () {
          failure.error = item.error
          const url = new URL("/api/websearch", "http://opencode.local")
          url.searchParams.set("location[directory]", directory.path)
          const response = yield* Effect.promise(() =>
            handler(
              new Request(url, {
                method: "POST",
                headers: { "content-type": "application/json" },
                body: JSON.stringify({ query: "effect", providerID: "exa" }),
              }),
            ),
          )
          const body = (yield* Effect.promise(() => response.json())) as {
            _tag: string
            service?: string
            message: string
          }
          expect(response.status).toBe(503)
          expect(body).toMatchObject({ _tag: "ServiceUnavailableError", service: "exa", message: item.message })
          if (item.absent) expect(body.message).not.toContain(item.absent)
        }),
      { discard: true },
    )
  }),
)

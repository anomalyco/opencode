import { expect } from "bun:test"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { define } from "@opencode/plugin/effect/plugin"
import { Context, Effect, Layer } from "effect"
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
    const failure = TestWebSearch.httpError(429, "120", "https://mcp.exa.ai/mcp?exaApiKey=secret")
    const sdk = Context.get(context, SdkPlugins.Service)
    yield* sdk.register(
      define({
        id: "failing-websearch",
        effect: (ctx) =>
          ctx.websearch
            .transform((editor) => {
              editor.add({
                id: "exa",
                name: "Exa",
                execute: () => Effect.fail(failure),
              })
            })
            .pipe(Effect.asVoid, Effect.orDie),
      }),
    )
    const handler = Context.get(context, HttpRouter.HttpRouter)
      .asHttpEffect()
      .pipe(HttpEffect.toWebHandlerWith(context))
    yield* pluginsLoaded(context, directory.path)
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
    expect(body).toMatchObject({
      _tag: "ServiceUnavailableError",
      service: "exa",
      message: "Web search rate limited (HTTP 429) via exa (Retry-After: 120)",
    })
    expect(body.message).not.toContain("secret")
  }),
)

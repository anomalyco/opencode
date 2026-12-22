import { expect } from "bun:test"
import { Context, Effect, Layer, Schema } from "effect"
import { HttpEffect, HttpRouter, HttpServer } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { eventually } from "../../core/test/lib/eventually"
import { createRoutes } from "../src/routes"

const decodeRuntimes = Schema.decodeUnknownSync(
  Schema.Struct({ data: Schema.Array(Schema.Struct({ providerID: Schema.String, available: Schema.Boolean })) }),
)

it.live(
  "searches and pulls through a local runtime",
  () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped("opencode-local-model-")
      const llmman = yield* Effect.acquireRelease(
        Effect.sync(() =>
          Bun.serve({
            port: 0,
            fetch: (request) => {
              const path = new URL(request.url).pathname
              if (path === "/api/tags") return Response.json({ models: [] })
              if (path === "/llmman/search")
                return Response.json({ models: [{ name: "docker.io/ai/smollm2", size: 5, fit: 120 }] })
              if (path === "/api/pull") return new Response('{"status":"success"}\n')
              return new Response("Not found", { status: 404 })
            },
          }),
        ),
        (server) => Effect.promise(() => server.stop(true)),
      )
      const context = yield* Layer.build(
        createRoutes({
          password: "secret",
          database: { path: ":memory:" },
          models: { fetch: false },
          fs: { filewatcher: false },
          config: {
            directory: tmp.path,
            project: false,
            content: JSON.stringify({
              experimental: { local_models: true },
              providers: { llmman: { settings: { baseURL: `${llmman.url.origin}/v1` } } },
              plugins: ["-opencode.provider.ollama"],
            }),
          },
        }).pipe(Layer.provide(HttpServer.layerServices)),
      )
      const handler = Context.get(context, HttpRouter.HttpRouter)
        .asHttpEffect()
        .pipe(HttpEffect.toWebHandlerWith(context))
      const request = (route: string, body?: unknown) =>
        Effect.promise((signal) => {
          const url = new URL(route, "http://opencode.local")
          url.searchParams.set("location[directory]", tmp.path)
          return handler(
            new Request(url, {
              method: body === undefined ? "GET" : "POST",
              headers: { authorization: `Basic ${btoa("opencode:secret")}`, "content-type": "application/json" },
              body: body === undefined ? undefined : JSON.stringify(body),
              signal,
            }),
          )
        })

      yield* eventually(
        request("/api/experimental/local-model/runtime").pipe(
          Effect.flatMap((response) => Effect.promise(() => response.json())),
          Effect.map((body) => decodeRuntimes(body).data),
        ),
        (runtimes) => runtimes.some((runtime) => runtime.providerID === "llmman" && runtime.available),
      )
      const search = yield* request("/api/experimental/local-model/search?providerID=llmman&query=smol")
      expect(yield* Effect.promise(() => search.json())).toMatchObject({
        data: [{ name: "docker.io/ai/smollm2", size: 5, fit: 120 }],
      })
      const unknown = yield* request("/api/experimental/local-model/search?providerID=nope")
      expect(unknown.status).toBe(400)
      const pull = yield* request("/api/experimental/local-model/pull", { providerID: "llmman", model: "smollm2" })
      expect(pull.headers.get("content-type")).toContain("text/event-stream")
      expect(yield* Effect.promise(() => pull.text())).toContain('data: {"type":"success"}')
    }),
  15_000,
)

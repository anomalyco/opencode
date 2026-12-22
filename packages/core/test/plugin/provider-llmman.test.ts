import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { LlmmanPlugin, make } from "@opencode/core/plugin/provider/llmman"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { Provider } from "@opencode/core/provider"
import { Document, Info } from "@opencode/schema/config"
import { Config } from "@opencode/core/config"
import { LocalModel } from "@opencode/core/local-model"
import { describe, expect } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

const addPlugin = Effect.fn(function* (origin: string) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: Schema.decodeUnknownSync(Info)({ experimental: { local_models: true } }),
    }),
  ])
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* make(origin, "1 hour").effect(host)
  const runtimes = yield* LocalModel.Service
  const runtime = yield* runtimes.get(Provider.ID.make("llmman"))
  if (!runtime?.search) return yield* Effect.die("llmman registered no runtime")
  return { ...runtime, search: runtime.search }
})

function serve(fetch: (request: Request, url: URL) => Response | Promise<Response>) {
  return Effect.acquireRelease(
    Effect.sync(() => Bun.serve({ port: 0, fetch: (request) => fetch(request, new URL(request.url)) })),
    (server) => Effect.promise(() => server.stop(true)),
  )
}

function tag(name: string) {
  return {
    name,
    model: name,
    modified_at: "2026-01-01T00:00:00+00:00",
    size: 1_000_000,
    digest: `sha256:${name}`,
    details: { format: "gguf", family: "llama", parameter_size: "360M", quantization_level: "Q4_K_M" },
  }
}

describe("LlmmanPlugin", () => {
  it.live("searches the registries with memory fit", () =>
    Effect.gen(function* () {
      const requests: string[] = []
      const server = yield* serve((_, url) => {
        if (url.pathname === "/api/tags") return Response.json({ models: [] })
        requests.push(url.pathname + url.search)
        if (url.pathname === "/llmman/search/model") {
          if (url.searchParams.get("name") === "docker.io/ai/missing")
            return Response.json({ error: "no such repository" }, { status: 502 })
          return Response.json({
            variants: [
              { name: "docker.io/ai/smollm2:q4", tag: "q4", size: 600, fit: 4, default: true },
              // An older llmman sends no fit per variant.
              { name: "docker.io/ai/smollm2:mlx", tag: "mlx", size: null, default: false, unsupported: true },
            ],
          })
        }
        return Response.json({
          models: [{ name: "docker.io/ai/smollm2", pulls: 7, likes: null, updated: null, size: null, fit: null }],
        })
      })
      const runtime = yield* addPlugin(server.url.origin)

      expect(yield* runtime.search.query("small llm")).toEqual([{ name: "docker.io/ai/smollm2", pulls: 7 }])
      yield* runtime.search.query("")
      expect(yield* runtime.search.variants("docker.io/ai/smollm2")).toEqual([
        { name: "docker.io/ai/smollm2:q4", tag: "q4", size: 600, fit: 4, default: true, unsupported: false },
        { name: "docker.io/ai/smollm2:mlx", tag: "mlx", default: false, unsupported: true },
      ])
      expect(yield* runtime.search.variants("docker.io/ai/missing").pipe(Effect.flip)).toMatchObject({
        message: "no such repository",
      })
      expect(requests.slice(0, 3)).toEqual([
        "/llmman/search?q=small+llm&limit=15&fit=1",
        "/llmman/search/popular?limit=15&fit=1",
        "/llmman/search/model?name=docker.io%2Fai%2Fsmollm2&fit=1",
      ])
    }),
  )

  it.live("has a pulled model selectable when the pull succeeds", () =>
    Effect.gen(function* () {
      const pulled: string[] = []
      const server = yield* serve(async (request, url) => {
        if (url.pathname === "/api/tags") return Response.json({ models: pulled.map(tag) })
        if (url.pathname === "/api/show") return Response.json({ capabilities: ["completion"] })
        const body = (await request.json()) as { model: string }
        if (body.model === "missing") return Response.json({ error: "model not found: missing" }, { status: 404 })
        if (body.model === "broken") return new Response('{"status":"pulling manifest"}\n{"error":"disk full"}\n')
        if (body.model === "short") return new Response('{"status":"pulling manifest"}\n')
        pulled.push(`${body.model}:latest`)
        return new Response(
          '{"status":"pulling manifest"}\n{"status":"pulling","total":10,"completed":4}\n{"status":"success"}\n',
        )
      })
      const runtime = yield* addPlugin(server.url.origin)
      const models = yield* Model.Service
      const pull = (name: string) => runtime.pull(name).pipe(Stream.runCollect)

      expect(yield* pull("docker.io/ai/smollm2")).toEqual([
        { type: "progress", status: "pulling manifest" },
        { type: "progress", status: "pulling", total: 10, completed: 4 },
        { type: "success", modelID: Model.ID.make("docker.io/ai/smollm2:latest") },
      ])
      expect(yield* models.get(Provider.ID.make("llmman"), Model.ID.make("docker.io/ai/smollm2:latest"))).toBeDefined()
      expect((yield* pull("missing")).at(-1)).toEqual({ type: "error", message: "model not found: missing" })
      expect((yield* pull("broken")).at(-1)).toEqual({ type: "error", message: "disk full" })
      expect((yield* pull("short")).at(-1)).toEqual({ type: "error", message: "The pull ended early" })
    }),
  )

  it.live("discovers models through llmman's Ollama endpoints", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: (request) => {
            if (new URL(request.url).pathname === "/api/tags")
              return Response.json({
                models: [
                  {
                    name: "docker.io/ai/smollm2:latest",
                    model: "docker.io/ai/smollm2:latest",
                    modified_at: "2026-01-01T00:00:00+00:00",
                    size: 1_000_000,
                    digest: "sha256:1",
                    details: {
                      parent_model: "",
                      format: "gguf",
                      family: "llama",
                      families: ["llama"],
                      parameter_size: "360M",
                      quantization_level: "Q4_K_M",
                    },
                  },
                ],
              })
            return Response.json({
              capabilities: ["completion", "tools"],
              model_info: { "llama.context_length": 8192 },
            })
          },
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const plugin = yield* Plugin.Service
          const host = yield* PluginHost.make(plugin, "test")
          const providers = yield* Provider.Service
          const models = yield* Model.Service
          const providerID = Provider.ID.make("llmman")
          expect(ProviderPlugins.map((item) => item.id)).toContain(LlmmanPlugin.id)
          yield* make(server.url.origin, "1 hour").effect(host)

          expect(
            yield* eventually(
              models.get(providerID, Model.ID.make("docker.io/ai/smollm2:latest")),
              (model) => model !== undefined,
            ),
          ).toMatchObject({
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            limit: { context: 8192 },
          })
          expect(yield* providers.get(providerID)).toMatchObject({
            name: "llmman",
            settings: { baseURL: `${server.url.origin}/v1`, provider: "llmman", apiKey: "" },
          })
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )
})

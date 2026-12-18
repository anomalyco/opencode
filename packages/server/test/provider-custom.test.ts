import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { CatalogEntry } from "@opencode/schema/model"
import { Effect, Schema } from "effect"
import { eventually } from "../../core/test/lib/eventually"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { startServer } from "./fixture/server"

const acme = {
  id: "acme",
  name: "Acme Gateway",
  package: "@opencode/ai/providers/openai-compatible",
  baseURL: "https://llm.acme.example/v1",
  apiKey: "sk-acme",
  headers: { "x-team": "core" },
  models: [{ id: "qwen3-coder", name: "Qwen 3 Coder" }, { id: "llama-4" }],
}

// Starts a live server and waits for background plugin reload of /api/model after the config edit.
it.live(
  "creates a custom provider in global config and stores its key as a credential",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-provider-custom-")))
      const config = path.join(tmp.path, "opencode.jsonc")
      yield* Effect.promise(() => fs.writeFile(config, `{\n  // keep this comment\n  "shell": "bash"\n}\n`))
      const server = yield* startServer(tmp.path)
      const url = (route: string) => {
        const result = new URL(route, server.base)
        result.searchParams.set("location[directory]", tmp.path)
        return result
      }
      const create = (body: unknown) =>
        Effect.promise(() =>
          fetch(url("/api/experimental/provider/custom"), {
            method: "POST",
            headers: { ...server.headers, "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        )
      const get = (route: string) =>
        Effect.promise(() => fetch(url(route), { headers: server.headers }).then((response) => response.json()))

      expect((yield* create(acme)).status).toBe(204)

      const text = yield* Effect.promise(() => fs.readFile(config, "utf8"))
      expect(text).toContain("// keep this comment")
      expect(text).toContain('"shell": "bash"')
      expect(text).not.toContain("sk-acme")
      expect(Bun.JSONC.parse(text)).toMatchObject({
        providers: {
          acme: {
            name: "Acme Gateway",
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: "https://llm.acme.example/v1" },
            headers: { "x-team": "core" },
            models: { "qwen3-coder": { name: "Qwen 3 Coder" }, "llama-4": {} },
          },
        },
      })
      expect(yield* get("/api/credential")).toMatchObject({
        data: [{ integrationID: "acme", label: "Acme Gateway" }],
      })
      // Providers and models reload from the config change in the background, like a hand edit.
      const models = yield* eventually(get("/api/model"), (body) => JSON.stringify(body).includes('"providerID":"acme"'))
      expect(models).toMatchObject({
        data: expect.arrayContaining([
          expect.objectContaining({ providerID: "acme", id: "qwen3-coder", name: "Qwen 3 Coder" }),
        ]),
      })

      const again = yield* create(acme)
      expect(again.status).toBe(409)
      expect(yield* Effect.promise(() => again.json())).toMatchObject({ _tag: "ConflictError", resource: "acme" })

      // Creating a second provider without an API key or headers succeeds without writing a credential.
      const local = yield* create({
        id: "local-vllm",
        name: "Local vLLM",
        package: "@opencode/ai/providers/anthropic-compatible",
        baseURL: "http://127.0.0.1:8000/v1",
        models: [{ id: "local-model" }],
      })
      expect(local.status).toBe(204)
      const creds = yield* get("/api/credential")
      expect(JSON.stringify(creds)).not.toContain("local-vllm")
    }),
  15_000,
)

// Starts a live server and waits for the catalog plugin to populate `openai` before asserting 409.
it.live(
  "rejects catalog IDs, arbitrary packages and malformed input",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-provider-custom-invalid-")))
      const server = yield* startServer(tmp.path)
      const url = (route: string) => {
        const result = new URL(route, server.base)
        result.searchParams.set("location[directory]", tmp.path)
        return result
      }
      const create = (body: unknown) =>
        Effect.promise(() =>
          fetch(url("/api/experimental/provider/custom"), {
            method: "POST",
            headers: { ...server.headers, "content-type": "application/json" },
            body: JSON.stringify(body),
          }).then((response) => response.status),
        )
      // Catalog integrations come from plugins, which load after the server starts answering.
      yield* eventually(
        Effect.promise(() =>
          fetch(url("/api/integration"), { headers: server.headers }).then((response) => response.text()),
        ),
        (body) => body.includes('"id":"openai"'),
      )

      expect(yield* create({ ...acme, id: "openai" })).toBe(409)
      expect(yield* create({ ...acme, package: "file:///tmp/provider.js" })).toBe(400)
      expect(yield* create({ ...acme, id: "Acme Gateway" })).toBe(400)
      expect(yield* create({ ...acme, baseURL: "llm.acme.example" })).toBe(400)
      expect(yield* create({ ...acme, headers: { "": "value" } })).toBe(400)
      expect(yield* create({ ...acme, models: [] })).toBe(400)
      expect(yield* create({ ...acme, models: undefined })).toBe(400)
      expect(yield* create({ ...acme, models: [{ id: "m", context: 0 }] })).toBe(400)
      expect(yield* create({ ...acme, discovery: { format: "openai", path: "no-leading-slash" }, models: [] })).toBe(400)
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).not.toContain("opencode.jsonc")
    }),
  15_000,
)

// Starts a live server and verifies model limits, capabilities, discovery, and models.dev catalog search.
it.live(
  "persists model limits, capabilities, and discovery, and searches the models.dev catalog",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-provider-custom-meta-")))
      const config = path.join(tmp.path, "opencode.jsonc")
      const server = yield* startServer(tmp.path)
      const url = (route: string) => {
        const result = new URL(route, server.base)
        result.searchParams.set("location[directory]", tmp.path)
        return result
      }
      const create = (body: unknown) =>
        Effect.promise(() =>
          fetch(url("/api/experimental/provider/custom"), {
            method: "POST",
            headers: { ...server.headers, "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        )
      const get = (route: string) =>
        Effect.promise(() => fetch(url(route), { headers: server.headers }).then((response) => response.json()))

      const catalogRaw: unknown = yield* Effect.promise(() =>
        fetch(new URL("/api/experimental/model/catalog?q=claude", server.base), { headers: server.headers }).then((r) =>
          r.json(),
        ),
      )
      const catalog = Schema.decodeUnknownSync(Schema.Array(CatalogEntry))(catalogRaw)
      expect(catalog.length).toBeGreaterThan(0)
      expect(catalog.length).toBeLessThanOrEqual(20)
      expect(catalog[0].id.length).toBeGreaterThan(0)
      expect(catalog[0].context).toBeGreaterThan(0)
      expect(catalog[0].output).toBeGreaterThan(0)
      const ids = catalog.map((item) => item.id.toLowerCase())
      expect(new Set(ids).size).toBe(ids.length)
      const defaultCatalog = Schema.decodeUnknownSync(Schema.Array(CatalogEntry))(
        yield* Effect.promise(() =>
          fetch(new URL("/api/experimental/model/catalog", server.base), { headers: server.headers }).then((r) => r.json()),
        ),
      )
      expect(defaultCatalog.length).toBeGreaterThan(0)
      expect(defaultCatalog.length).toBeLessThanOrEqual(12)

      const res = yield* create({
        id: "tuned",
        name: "Tuned",
        package: "@opencode/ai/providers/openai-compatible",
        baseURL: "https://tuned.example/v1",
        models: [
          {
            id: "r1-mini",
            name: "R1 Mini",
            context: 65_536,
            output: 8_192,
            tools: false,
            images: false,
            reasoning: true,
          },
          { id: "plain", reasoning: false },
        ],
      })
      expect(res.status).toBe(204)
      const models = yield* eventually(get("/api/model"), (body) => JSON.stringify(body).includes('"providerID":"tuned"'))
      expect(models).toMatchObject({
        data: expect.arrayContaining([
          expect.objectContaining({
            providerID: "tuned",
            id: "r1-mini",
            name: "R1 Mini",
            limit: expect.objectContaining({ context: 65_536, output: 8_192 }),
            capabilities: expect.objectContaining({ tools: false, input: ["text"] }),
            variants: expect.arrayContaining([expect.objectContaining({ id: "medium" })]),
          }),
          expect.objectContaining({
            providerID: "tuned",
            id: "plain",
            variants: [],
          }),
        ]),
      })

      const gateway = yield* Effect.acquireRelease(
        Effect.sync(() =>
          Bun.serve({
            hostname: "127.0.0.1",
            port: 0,
            fetch: (req) => {
              if (new URL(req.url).pathname === "/api/v1/models")
                return Response.json({
                  data: [{ id: "auto-coder", context_length: 131_072, max_output_tokens: 16_384 }],
                })
              return new Response("not found", { status: 404 })
            },
          }),
        ),
        (srv) => Effect.sync(() => srv.stop(true)),
      )
      const disc = yield* create({
        id: "auto-gw",
        name: "Auto Gateway",
        package: "@opencode/ai/providers/openai-compatible",
        baseURL: `http://127.0.0.1:${gateway.port}/v1`,
        discovery: { format: "openrouter", path: "/api/v1/models" },
      })
      expect(disc.status).toBe(204)
      const parsed = Bun.JSONC.parse(yield* Effect.promise(() => fs.readFile(config, "utf8")))
      expect(parsed).toMatchObject({
        providers: {
          "auto-gw": {
            discovery: { format: "openrouter", path: "/api/v1/models" },
          },
        },
      })
      const discovered = yield* eventually(get("/api/model"), (body) => JSON.stringify(body).includes('"providerID":"auto-gw"'))
      expect(discovered).toMatchObject({
        data: expect.arrayContaining([
          expect.objectContaining({
            providerID: "auto-gw",
            id: "auto-coder",
            limit: expect.objectContaining({ context: 131_072, output: 16_384 }),
          }),
        ]),
      })
    }),
  15_000,
)
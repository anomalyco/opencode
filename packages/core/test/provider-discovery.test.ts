import { expect } from "bun:test"
import { Effect, Exit } from "effect"
import { FetchHttpClient } from "effect/http"
import { ProviderDiscovery } from "../src/provider-discovery"
import { it } from "./lib/effect"

const serve = (handler: (request: Request) => Response) =>
  Effect.acquireRelease(
    Effect.sync(() => Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: handler })),
    (server) => Effect.promise(() => server.stop(true)),
  )

it.live("lists OpenAI-compatible models with a bearer key, sorted by id", () =>
  Effect.gen(function* () {
    const seen: { path: string; auth: string | null }[] = []
    const server = yield* serve((request) => {
      seen.push({ path: new URL(request.url).pathname, auth: request.headers.get("authorization") })
      return Response.json({ object: "list", data: [{ id: "zeta-coder" }, { id: "alpha-chat", owned_by: "acme" }] })
    })
    const models = yield* ProviderDiscovery.discover({
      api: "openai",
      baseURL: `http://127.0.0.1:${server.port}/v1/`,
      key: "sk-test",
    })
    expect(models).toEqual([{ id: "alpha-chat" }, { id: "zeta-coder" }])
    expect(seen).toEqual([{ path: "/v1/models", auth: "Bearer sk-test" }])
  }).pipe(Effect.provide(FetchHttpClient.layer)),
)

it.live("lists Anthropic-compatible models with their display names across pages", () =>
  Effect.gen(function* () {
    const seen: { after: string | null; key: string | null; version: string | null }[] = []
    const server = yield* serve((request) => {
      const after = new URL(request.url).searchParams.get("after_id")
      seen.push({ after, key: request.headers.get("x-api-key"), version: request.headers.get("anthropic-version") })
      return after
        ? Response.json({ data: [{ id: "claude-b", display_name: "Claude B" }], has_more: false, last_id: "claude-b" })
        : Response.json({ data: [{ id: "claude-a", display_name: "Claude A" }], has_more: true, last_id: "claude-a" })
    })
    const models = yield* ProviderDiscovery.discover({
      api: "anthropic",
      baseURL: `http://127.0.0.1:${server.port}/v1`,
      key: "sk-ant",
    })
    expect(models).toEqual([
      { id: "claude-a", name: "Claude A" },
      { id: "claude-b", name: "Claude B" },
    ])
    expect(seen).toEqual([
      { after: null, key: "sk-ant", version: "2023-06-01" },
      { after: "claude-a", key: "sk-ant", version: "2023-06-01" },
    ])
  }).pipe(Effect.provide(FetchHttpClient.layer)),
)

it.live("fails with the provider's status and message when the key is rejected", () =>
  Effect.gen(function* () {
    const server = yield* serve(() => Response.json({ error: { message: "Invalid API key" } }, { status: 401 }))
    const exit = yield* ProviderDiscovery.discover({
      api: "openai",
      baseURL: `http://127.0.0.1:${server.port}/v1`,
      key: "bad",
    }).pipe(Effect.exit)
    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) expect(String(exit.cause)).toContain("401")
    if (Exit.isFailure(exit)) expect(String(exit.cause)).toContain("Invalid API key")
  }).pipe(Effect.provide(FetchHttpClient.layer)),
)

it.live("fails clearly when the response is not a model list", () =>
  Effect.gen(function* () {
    const server = yield* serve(() => new Response("<html>login</html>", { headers: { "content-type": "text/html" } }))
    const error = yield* ProviderDiscovery.discover({
      api: "openai",
      baseURL: `http://127.0.0.1:${server.port}`,
    }).pipe(Effect.flip)
    expect(error.message).toContain("model list")
  }).pipe(Effect.provide(FetchHttpClient.layer)),
)

import { describe, expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { DIRECTORIES, remote, world } from "./harness"

const it = testEffect(Layer.empty)

const shared = Effect.gen(function* () {
  const server = yield* serve({ era: "modern" })
  const places = yield* world
  const servers = { fixture: remote(server.url, { pool: true }) }
  const a = yield* places.open({ directory: DIRECTORIES[0], servers })
  const b = yield* places.open({ directory: DIRECTORIES[1], servers })
  for (const place of [a, b]) expect(yield* place.settled("fixture")).toEqual({ status: "connected" })
  return { server, a: a.mcp, b: b.mcp }
})

const reply = (id: unknown, result: Record<string, unknown>) =>
  Response.json({
    jsonrpc: "2.0",
    id,
    result: { resultType: "complete", ttlMs: 600_000, cacheScope: "private", ...result },
  })

describe("pooled MCP resource cache", () => {
  it.live("retries failed templates after reconnect while keeping the fresh resources cached", () =>
    Effect.gen(function* () {
      const { server, a, b } = yield* shared
      let lists = 0
      let templates = 0
      server.intercept((_, body) => {
        if (body?.method === "resources/list")
          return reply(body.id, { resources: [{ uri: "docs://readme", name: `list${++lists}` }] })
        if (body?.method !== "resources/templates/list") return undefined
        if (++templates === 2)
          return Response.json({ jsonrpc: "2.0", id: body.id, error: { code: -32603, message: "unavailable" } })
        return reply(body.id, { resourceTemplates: [{ uriTemplate: "docs://{id}", name: `template${templates}` }] })
      })

      expect(yield* a.resourceCatalog()).toMatchObject({ templates: [{ name: "template1" }] })
      yield* b.connect("fixture")
      expect([lists, templates]).toEqual([1, 1])
      expect(yield* a.resourceCatalog()).toMatchObject({ resources: [{ name: "list2" }], templates: [] })
      expect(yield* b.resourceCatalog()).toMatchObject({ templates: [{ name: "template3" }] })
      expect(yield* a.resourceCatalog()).toMatchObject({ templates: [{ name: "template3" }] })
      expect([lists, templates]).toEqual([2, 3])
    }),
  )

  for (const order of ["before", "after"]) {
    it.live(`keeps an old list out of the cache when it finishes ${order} the next catalog read`, () =>
      Effect.gen(function* () {
        const { server, a, b } = yield* shared
        const entered = Deferred.makeUnsafe<void>()
        const gate = Promise.withResolvers<void>()
        yield* Effect.addFinalizer(() => Effect.sync(() => gate.resolve()))
        let lists = 0
        server.intercept(async (_, body) => {
          if (body?.method !== "resources/list") return undefined
          const name = `list${++lists}`
          if (lists === 1) {
            Deferred.doneUnsafe(entered, Exit.void)
            await gate.promise
          }
          return reply(body.id, { resources: [{ uri: "docs://readme", name }] })
        })

        // An earlier refresh finishing must not consume the next reconnect's invalidation.
        if (order === "before") yield* b.connect("fixture")
        const pending = yield* a.resourceCatalog().pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(entered)
        yield* b.connect("fixture")
        if (order === "after") expect(yield* b.resourceCatalog()).toMatchObject({ resources: [{ name: "list2" }] })
        gate.resolve()
        expect(yield* Fiber.join(pending)).toMatchObject({ resources: [{ name: "list1" }] })
        expect(yield* b.resourceCatalog()).toMatchObject({ resources: [{ name: "list2" }] })
        expect(lists).toBe(2)
      }),
    )
  }
})

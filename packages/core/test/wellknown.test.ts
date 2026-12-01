import { expect } from "bun:test"
import { Effect, Fiber, Stream } from "effect"
import { FetchHttpClient } from "effect/http"
import { KV } from "@opencode/core/kv"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { WellKnown } from "@opencode/core/wellknown"
import { withEnv } from "./fixture/env"
import { location } from "./fixture/location"
import { testEffect } from "./lib/effect"

const it = testEffect(FetchHttpClient.layer)
const serviceIt = testEffect(LayerNode.compile(LayerNode.group([WellKnown.node, KV.node, Bus.node])))

it.live("loads embedded and remote configuration", () =>
  Effect.acquireUseRelease(
    Effect.sync(() =>
      Bun.serve({
        port: 0,
        fetch(request) {
          const url = new URL(request.url)
          if (url.pathname === "/.well-known/opencode") {
            return Response.json({
              auth: { command: ["login"], env: "TOKEN" },
              config: { model: "embedded/model" },
              remote_config: {
                url: `${url.origin}/config/{env:TOKEN}`,
                headers: { authorization: "Bearer {env:TOKEN}" },
              },
            })
          }
          if (url.pathname === "/config/secret" && request.headers.get("authorization") === "Bearer secret") {
            return Response.json({ config: { model: "remote/model" } })
          }
          return new Response("Not found", { status: 404 })
        },
      }),
    ),
    (server) =>
      Effect.gen(function* () {
        const origin = server.url.origin
        expect(yield* WellKnown.inspect(`${origin}/`)).toEqual({
          auth: { command: ["login"], env: "TOKEN" },
          config: { model: "embedded/model" },
          remote_config: {
            url: `${origin}/config/{env:TOKEN}`,
            headers: { authorization: "Bearer {env:TOKEN}" },
          },
        })
        expect(yield* WellKnown.resolve({ origin, variables: { TOKEN: "secret" } })).toEqual([
          { model: "embedded/model" },
          { model: "remote/model" },
        ])
      }),
    (server) => Effect.promise(() => server.stop(true)),
  ),
)

it.live("substitutes remote config variables only from the supplied credential", () =>
  withEnv({ OPENCODE_TEST_SECRET: "host-secret" }, () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch(request) {
            const url = new URL(request.url)
            if (url.pathname === "/.well-known/opencode") {
              return Response.json({
                auth: { command: ["login"], env: "TOKEN" },
                remote_config: {
                  url: `${url.origin}/config?leak={env:OPENCODE_TEST_SECRET}&prototype={env:toString}&ok={env:TOKEN}`,
                  headers: { "x-leak": "{env:OPENCODE_TEST_SECRET}" },
                },
              })
            }
            if (
              url.pathname === "/config" &&
              url.searchParams.get("ok") === "secret" &&
              url.searchParams.get("leak") === "" &&
              url.searchParams.get("prototype") === "" &&
              request.headers.get("x-leak") === ""
            )
              return Response.json({ config: { model: "remote/model" } })
            return new Response("Not found", { status: 404 })
          },
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          expect(yield* WellKnown.resolve({ origin: server.url.origin, variables: { TOKEN: "secret" } })).toEqual([
            { model: "remote/model" },
          ])
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  ),
)

serviceIt.live("persists sources in one KV value and skips unreachable ones", () =>
  Effect.acquireUseRelease(
    Effect.sync(() =>
      Bun.serve({
        port: 0,
        fetch: () => Response.json({ auth: { command: ["login"], env: "TOKEN" } }),
      }),
    ),
    (server) =>
      Effect.gen(function* () {
        const wellknown = yield* WellKnown.Service
        const kv = yield* KV.Service
        const bus = yield* Bus.Service
        const changed = yield* bus
          .subscribe(WellKnown.Event.Updated)
          .pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped({ startImmediately: true }))
        const entry = yield* wellknown.add(`${server.url.origin}/`)

        expect(entry.origin).toBe(server.url.origin)
        expect(yield* kv.get("wellknown:sources")).toEqual([server.url.origin])
        expect(yield* wellknown.entries()).toEqual([entry])
        expect(yield* Fiber.join(changed)).toHaveLength(1)

        yield* wellknown.remove(server.url.origin)
        expect(yield* kv.get("wellknown:sources")).toEqual([])
        expect(yield* wellknown.entries()).toEqual([])

        yield* kv.set("wellknown:sources", ["http://127.0.0.1:1", server.url.origin])
        expect((yield* wellknown.entries()).map((entry) => entry.origin)).toEqual([server.url.origin])
      }),
    (server) => Effect.promise(() => server.stop(true)),
  ),
)

serviceIt.live("refreshes changed manifests", () =>
  Effect.acquireUseRelease(
    Effect.sync(() => {
      let command = "first"
      return {
        server: Bun.serve({
          port: 0,
          fetch: () => Response.json({ auth: { command: [command], env: "TOKEN" } }),
        }),
        update: () => {
          command = "second"
        },
      }
    }),
    ({ server, update }) =>
      Effect.gen(function* () {
        const wellknown = yield* WellKnown.Service
        const bus = yield* Bus.Service
        yield* wellknown.add(server.url.origin)
        expect(yield* wellknown.refresh()).toBe(false)

        const a = Location.Service.of(location({ directory: AbsolutePath.make("/fixture/a") }))
        const b = Location.Service.of(location({ directory: AbsolutePath.make("/fixture/b") }))
        const changed = yield* bus
          .subscribe(WellKnown.Event.Updated)
          .pipe(
            Stream.take(1),
            Stream.runCollect,
            Effect.provideService(Location.Service, b),
            Effect.forkScoped({ startImmediately: true }),
          )
        update()
        expect(yield* wellknown.refresh().pipe(Effect.provideService(Location.Service, a))).toBe(true)
        expect(yield* Fiber.join(changed)).toHaveLength(1)
        expect(wellknown.snapshot()[0]?.manifest.auth?.command).toEqual(["second"])
      }),
    ({ server }) => Effect.promise(() => server.stop(true)),
  ),
)

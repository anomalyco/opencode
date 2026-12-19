import { AI } from "@opencode/ai/effect"
import { describe, expect } from "bun:test"
import { createServer, type Server } from "node:http"
import { networkInterfaces } from "node:os"
import type { AddressInfo } from "node:net"
import { Effect, Layer } from "effect"
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http"
import { withProxy } from "../src/effect/app-node-platform.js"
import { it } from "./lib/effect"

// Bun's fetch, like the proxy environment variables, never routes a loopback target through a proxy, so the target
// answers on the machine's own LAN address instead.
const lanAddress = Object.values(networkInterfaces())
  .flat()
  .find((item) => item?.family === "IPv4" && !item.internal)?.address

// A local HTTP proxy as `fetch`'s `proxy` option uses one: each request arrives with its full target URL, and the proxy
// answers for the target. `proxied` records every target URL the proxy was handed.
const localProxy = (proxied: string[]) =>
  Effect.acquireRelease(
    Effect.promise(
      () =>
        new Promise<Server>((resolve) => {
          const server = createServer((request, response) => {
            proxied.push(request.url ?? "")
            response.writeHead(200, { "content-type": "text/plain" })
            response.end("from the proxy")
          })
          server.listen(0, "127.0.0.1", () => resolve(server))
        }),
    ),
    (server) => Effect.promise(() => new Promise<void>((resolve) => server.close(() => resolve()))),
  )

const origin = (server: Server) => `http://127.0.0.1:${(server.address() as AddressInfo).port}`

const target = Effect.acquireRelease(
  Effect.sync(() => Bun.serve({ port: 0, fetch: () => new Response("from the target") })),
  (server) => Effect.promise(() => server.stop(true)),
)

describe("provider proxy", () => {
  it.live("sends a request through the provider's proxy, and the next one directly", () =>
    Effect.gen(function* () {
      const proxied: string[] = []
      const proxy = yield* localProxy(proxied)
      const served = yield* target
      const client = withProxy.pipe(Layer.provide(FetchHttpClient.layer))
      const url = `http://${lanAddress}:${served.port}/v1/models`

      const through = yield* HttpClient.execute(HttpClientRequest.get(url)).pipe(
        Effect.provide(client),
        Effect.provideService(FetchHttpClient.Fetch, globalThis.fetch),
        Effect.provideService(AI.CurrentProxy, origin(proxy)),
      )
      expect(yield* through.text).toBe("from the proxy")
      expect(proxied).toEqual([url])

      const direct = yield* HttpClient.execute(HttpClientRequest.get(url)).pipe(
        Effect.provide(client),
        Effect.provideService(FetchHttpClient.Fetch, globalThis.fetch),
      )
      expect(yield* direct.text).toBe("from the target")
      expect(proxied).toEqual([url])
    }),
  )

  it.live("the provider's proxy replaces the environment's proxy for its requests", () =>
    Effect.gen(function* () {
      const proxied: string[] = []
      const proxy = yield* localProxy(proxied)
      const served = yield* target
      // Nothing listens on this port, so a request that used the environment's proxy would fail to connect.
      yield* Effect.acquireRelease(
        Effect.sync(() => {
          const previous = process.env.HTTP_PROXY
          process.env.HTTP_PROXY = "http://127.0.0.1:9"
          return previous
        }),
        (previous) =>
          Effect.sync(() => {
            if (previous === undefined) delete process.env.HTTP_PROXY
            else process.env.HTTP_PROXY = previous
          }),
      )
      const client = withProxy.pipe(Layer.provide(FetchHttpClient.layer))

      const through = yield* HttpClient.execute(
        HttpClientRequest.get(`http://${lanAddress}:${served.port}/v1/models`),
      ).pipe(
        Effect.provide(client),
        Effect.provideService(FetchHttpClient.Fetch, globalThis.fetch),
        Effect.provideService(AI.CurrentProxy, origin(proxy)),
      )
      expect(yield* through.text).toBe("from the proxy")
      expect(proxied).toEqual([`http://${lanAddress}:${served.port}/v1/models`])
    }),
  )

  it.live("the provider's proxy replaces the environment's NO_PROXY for its requests", () =>
    Effect.gen(function* () {
      const proxied: string[] = []
      const proxy = yield* localProxy(proxied)
      const served = yield* target
      // NO_PROXY names the target's host, so it would bypass even an explicit proxy without the provider's own
      // setting; the request must still go through the provider's proxy.
      yield* Effect.acquireRelease(
        Effect.sync(() => {
          const previous = process.env.NO_PROXY
          process.env.NO_PROXY = lanAddress
          return previous
        }),
        (previous) =>
          Effect.sync(() => {
            if (previous === undefined) delete process.env.NO_PROXY
            else process.env.NO_PROXY = previous
          }),
      )
      const client = withProxy.pipe(Layer.provide(FetchHttpClient.layer))

      const through = yield* HttpClient.execute(HttpClientRequest.get(`http://${lanAddress}:${served.port}/v1/models`)).pipe(
        Effect.provide(client),
        Effect.provideService(FetchHttpClient.Fetch, globalThis.fetch),
        Effect.provideService(AI.CurrentProxy, origin(proxy)),
      )
      expect(yield* through.text).toBe("from the proxy")
      expect(proxied).toEqual([`http://${lanAddress}:${served.port}/v1/models`])
    }),
  )
})

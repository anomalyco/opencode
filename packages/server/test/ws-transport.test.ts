import { expect } from "bun:test"
import { Effect } from "effect"
import { HttpServer } from "effect/http"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { OpenCode, createWebSocketFetch } from "../../client/src/promise/index"
import { OpenCode as EffectOpenCode, webSocketHttpClientLayer } from "../../client/src/effect/index"
import { it } from "../../core/test/lib/effect"
import { ServerProcess } from "../src/process"

const authHeader = `Basic ${btoa("opencode:secret")}`

const startTestServer = Effect.gen(function* () {
  const directory = yield* Effect.acquireRelease(
    Effect.promise(() => fs.mkdtemp(path.join(os.tmpdir(), "opencode-ws-transport-"))),
    (dir) => Effect.promise(() => fs.rm(dir, { recursive: true, force: true })),
  )
  const server = yield* ServerProcess.start<never, never>({
    hostname: "127.0.0.1",
    port: 0,
    password: "secret",
    app: { version: "test-version" },
    database: { path: ":memory:" },
    models: { fetch: false },
    config: { directory, project: false, content: "{}" },
    fs: { filewatcher: false },
  })
  const baseUrl = HttpServer.formatAddress(server.address)
  return { directory, baseUrl }
})

it.live(
  "multiplexes HTTP requests, errors, binary bodies, and SSE streams over a single WebSocket",
  () =>
    Effect.gen(function* () {
      const { directory, baseUrl } = yield* startTestServer

      yield* Effect.promise(async () => {
        let socketCount = 0
        const CountingWebSocket = class extends WebSocket {
          constructor(url: string | URL, protocols?: string | string[]) {
            socketCount += 1
            super(url, protocols)
          }
        }

        const client = OpenCode.make({
          baseUrl,
          headers: { authorization: authHeader },
          transport: "ws",
          WebSocket: CountingWebSocket as unknown as typeof WebSocket,
        })

        try {
          // Concurrent requests share one persistent WebSocket.
          const [info1, info2, sessions] = await Promise.all([
            client.server.info(),
            client.server.info(),
            client.session.list(),
          ])
          expect(info1.version).toBe("test-version")
          expect(info2.version).toBe("test-version")
          expect(Array.isArray(sessions.data)).toBe(true)
          expect(socketCount).toBe(1)

          // Declared error status propagates identically to HTTP.
          await expect(client.session.get({ sessionID: "ses_does_not_exist" })).rejects.toMatchObject({
            _tag: "SessionNotFoundError",
          })

          // Binary write and read round-trip cleanly over the same socket.
          const payload = new Uint8Array([0, 1, 2, 127, 128, 254, 255])
          await client.experimental.file.write({
            location: { directory },
            path: "bin-test.dat",
            payload,
          })
          const readBack = await client.file.read({
            location: { directory },
            path: "bin-test.dat",
          })
          expect(Array.from(readBack)).toEqual(Array.from(payload))
          expect(socketCount).toBe(1)

          // SSE event stream works over the same WebSocket and cancels cleanly.
          const controller = new AbortController()
          const stream = client.event.subscribe({ signal: controller.signal })
          const received: Array<string> = []
          const reader = (async () => {
            for await (const event of stream) {
              received.push(event.type)
              if (event.type === "session.created") {
                controller.abort()
                break
              }
            }
          })()

          // Give subscription a moment to attach, then create a session over the same WS.
          await new Promise((resolve) => setTimeout(resolve, 100))
          const created = await client.session.create({ location: { directory } })
          expect(created.id).toBeTruthy()
          await reader

          expect(received).toContain("session.created")
          expect(socketCount).toBe(1)
        } finally {
          client[Symbol.dispose]()
        }
      })
    }),
  20_000,
)

it.live(
  "enforces auth, origin checks, path validation, and ping/pong on /api/ws",
  () =>
    Effect.gen(function* () {
      const { baseUrl } = yield* startTestServer

      yield* Effect.promise(async () => {
        // Unauthenticated HTTP/upgrade request gets 401.
        const unauth = await fetch(new URL("/api/ws", baseUrl))
        expect(unauth.status).toBe(401)

        // Cross-origin request gets 403.
        const crossOrigin = await fetch(new URL("/api/ws", baseUrl), {
          headers: {
            authorization: authHeader,
            origin: "https://evil.example",
            "sec-fetch-site": "cross-site",
          },
        })
        expect(crossOrigin.status).toBe(403)

        // Raw WebSocket frame checks: ping/pong, invalid path, recursive /api/ws.
        const wsUrl = new URL("/api/ws", baseUrl)
        wsUrl.protocol = "ws:"
        wsUrl.searchParams.set("auth_token", btoa("opencode:secret"))
        const ws = new WebSocket(wsUrl)
        const messages: Array<Record<string, unknown>> = []
        await new Promise<void>((resolve, reject) => {
          ws.addEventListener("open", () => resolve(), { once: true })
          ws.addEventListener("error", () => reject(new Error("WebSocket failed to open")), { once: true })
        })
        ws.addEventListener("message", (event) => {
          messages.push(JSON.parse(String(event.data)) as Record<string, unknown>)
        })

        try {
          ws.send(JSON.stringify({ type: "ping" }))
          ws.send(JSON.stringify({ type: "req", id: "bad-path", method: "GET", path: "//evil.example/api/info" }))
          ws.send(JSON.stringify({ type: "req", id: "recursive", method: "GET", path: "/api/ws" }))

          await waitFor(() => messages.length >= 3)
          expect(messages.some((m) => m.type === "pong")).toBe(true)
          expect(messages.find((m) => m.id === "bad-path")?.status).toBe(400)
          expect(messages.find((m) => m.id === "recursive")?.status).toBe(400)
        } finally {
          ws.close()
        }
      })
    }),
  20_000,
)

it.live(
  "supports Effect client via webSocketHttpClientLayer and reconnects after socket drop",
  () =>
    Effect.gen(function* () {
      const { baseUrl } = yield* startTestServer

      // Effect client over WebSocket transport.
      const info = yield* Effect.gen(function* () {
        const client = yield* EffectOpenCode.make({ baseUrl })
        return yield* client.server.info()
      }).pipe(
        Effect.provide(
          webSocketHttpClientLayer({
            url: baseUrl,
            headers: { authorization: authHeader },
            pingIntervalMs: 0,
          }),
        ),
      )
      expect(info.version).toBe("test-version")

      // Reconnect after forced socket drop.
      yield* Effect.promise(async () => {
        const sockets: Array<WebSocket> = []
        const TrackingWebSocket = class extends WebSocket {
          constructor(url: string | URL, protocols?: string | string[]) {
            super(url, protocols)
            sockets.push(this)
          }
        }
        const transport = createWebSocketFetch({
          url: baseUrl,
          headers: { authorization: authHeader },
          WebSocket: TrackingWebSocket as unknown as typeof WebSocket,
          pingIntervalMs: 0,
        })
        try {
          const first = await transport.fetch(new URL("/api/info", baseUrl))
          expect(first.status).toBe(200)
          expect(sockets.length).toBe(1)

          // Simulate unexpected drop.
          sockets[0]!.close(1000)
          await waitFor(() => sockets[0]!.readyState === WebSocket.CLOSED)

          // Next request transparently opens a new socket.
          const second = await transport.fetch(new URL("/api/info", baseUrl))
          expect(second.status).toBe(200)
          expect(sockets.length).toBe(2)
        } finally {
          transport.close()
        }
      })
    }),
  20_000,
)

async function waitFor(predicate: () => boolean, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs
  while (!predicate()) {
    if (Date.now() >= deadline) throw new Error("Timed out waiting for condition")
    await new Promise((resolve) => setTimeout(resolve, 20))
  }
}

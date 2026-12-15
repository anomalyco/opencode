import { NodeHttpServer, NodeHttpServerRequest } from "@effect/platform-node"
import { WebSocketServer } from "@effect/platform-node-shared/NodeWS"
import { Surface } from "@opencode/core/experimental/surface"
import { Effect, Option } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { createServer, IncomingMessage } from "node:http"
import https from "node:https"
import { authorizedRequest } from "../../middleware/authorization"
import { RequestSite } from "../../request-site"

const base = "/api/experimental/surface"

// Isolated development listener: never route a demo credential to the user's Home API.
export const listen = Effect.fn("Surface.listen")(function* (
  registry: Surface.Registry,
  password: string,
  options: { port: number; host: string; tls?: { cert: Buffer; key: Buffer }; viewer?: string },
) {
  const native = !!options.tls
  if (!password || (!native && options.host !== "127.0.0.1"))
    return yield* Effect.fail(Error("Unsafe surface listener"))
  const http = yield* NodeHttpServer.make(() => (options.tls ? https.createServer(options.tls) : createServer()), {
    host: options.host,
    port: options.port,
  })
  if (http.address._tag !== "InetAddressV4") return yield* Effect.fail(Error("TCP required"))
  const host = options.host + ":" + http.address.port
  const origin = (native ? "https://" : "http://") + host
  const auth = { username: "opencode", password: Option.some(password) }
  const sockets = new WebSocketServer({ noServer: true, perMessageDeflate: false, maxPayload: 4096 })
  yield* Effect.addFinalizer(() =>
    Effect.sync(() => {
      for (const socket of sockets.clients) socket.terminate()
      sockets.close()
    }),
  )
  const deny = HttpServerResponse.empty({ status: 403 })
  const headers = {
    "cache-control": "no-store",
    "referrer-policy": "no-referrer",
    "content-security-policy":
      "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self' ws://" +
      host +
      "; img-src blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
  }
  yield* http
    .serve(
      Effect.gen(function* () {
        const req = yield* HttpServerRequest.HttpServerRequest
        const h = req.headers
        if (h.host !== host || req.url.includes("?")) return deny
        if (!native && req.method === "GET" && req.url === "/" && options.viewer)
          return HttpServerResponse.text(options.viewer, { headers, contentType: "text/html" })
        if (native ? h.origin !== undefined : h.origin !== origin) return deny
        const upgrade =
          req.method === "GET" && req.url === base + "/connect" && h.upgrade?.toLowerCase() === "websocket"
        if ((native || !upgrade) && !(yield* authorizedRequest(req, auth))) return deny
        if (req.method === "POST" && req.url === base + "/list")
          return HttpServerResponse.jsonUnsafe(registry.list(), { headers })
        if (req.method === "POST" && req.url === base + "/ticket") {
          const ticket = registry.ticket(h["x-surface-id"] ?? "", origin, (h["x-surface-input"] ?? "").split(","))
          return ticket ? HttpServerResponse.jsonUnsafe({ ticket }, { headers }) : deny
        }
        const match = /^surface\.v1,\s*(t-[\w-]{43})$/.exec(h["sec-websocket-protocol"] ?? "")
        if (!upgrade || !match || Option.isNone(yield* Effect.option(req.upgrade))) return deny
        const incoming = NodeHttpServerRequest.toIncomingMessage(req)
        if (!(incoming instanceof IncomingMessage) || incoming.httpVersionMajor !== 1) return deny
        return yield* Effect.callback<HttpServerResponse.HttpServerResponse>((resume) => {
          const finish = () => {
            session?.stop()
            resume(Effect.succeed(HttpServerResponse.empty()))
          }
          let send: (data: string | Uint8Array) => void = () => {}
          const session = registry.consume(match[1], origin, (data) => send(data))
          if (!session) return resume(Effect.succeed(deny))
          incoming.socket.once("close", finish)
          sockets.handleUpgrade(incoming, incoming.socket, Buffer.alloc(0), (ws) => {
            send = (data) => {
              if (ws.bufferedAmount > 4 * 1024 * 1024) return close()
              ws.send(data)
            }
            const close = () => {
              session.stop()
              ws.terminate()
            }
            ws.on("error", close)
            ws.once("close", () => {
              session.stop()
              clearInterval(timer)
              finish()
            })
            ws.on("message", (raw, binary) => {
              if (binary || Buffer.byteLength(String(raw)) > 4096) return close()
              void session.receive(String(raw)).catch(close)
            })
            let pong = performance.now()
            let ping = pong
            ws.on("pong", () => {
              pong = performance.now()
            })
            const timer = setInterval(() => {
              const now = performance.now()
              if (!session.live() || now - pong > 20000) return close()
              if (now - ping > 5000) {
                ping = now
                ws.ping()
              }
              session.capture()?.catch(close)
            }, 66)
            session.ready()
          })
          return Effect.sync(() => {
            session.stop()
            incoming.socket.destroy()
          })
        })
      }).pipe(RequestSite.middleware()),
    )
    .pipe(Effect.provide(NodeHttpServer.layerHttpServices))
  return origin
})

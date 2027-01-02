import { expect } from "bun:test"
import { WebSocket } from "@effect/platform-node-shared/NodeWS"
import { BrowserTunnelHost, StreamWire } from "@opencode/core/experimental/browser-tunnel/index"
import {
  BROWSER_TUNNEL_CONNECTION_HEADER,
  BROWSER_TUNNEL_GRANT_PATH,
  BROWSER_TUNNEL_PATH,
  BROWSER_TUNNEL_PROTOCOL_HEADER,
  BROWSER_TUNNEL_TICKET_HEADER,
  BROWSER_TUNNEL_TOKEN_PATH,
} from "@opencode/protocol/groups/experimental/browser-tunnel"
import { PTY_CONNECT_TOKEN_HEADER, PTY_CONNECT_TOKEN_HEADER_VALUE } from "@opencode/protocol/groups/pty"
import { Effect, Schedule } from "effect"
import { HttpServer } from "effect/http"
import { once } from "node:events"
import { connect } from "node:net"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerProcess } from "../src/process"

const authHeader = `Basic ${btoa("opencode:secret")}`

// Refusals are HTTP responses. Reading them before any WebSocket exists avoids runtime-specific WS error events.
const upgradeStatus = (url: URL, headers: Record<string, string>) =>
  Effect.promise(async () => {
    const socket = connect(Number(url.port), url.hostname)
    try {
      socket.write(
        [
          `GET ${url.pathname}${url.search} HTTP/1.1`,
          `Host: ${url.host}`,
          "Connection: Upgrade",
          "Upgrade: websocket",
          "Sec-WebSocket-Version: 13",
          "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
          ...Object.entries(headers).map(([key, value]) => `${key}: ${value}`),
          "",
          "",
        ].join("\r\n"),
      )
      let response = ""
      for await (const chunk of socket) {
        response += chunk.toString("latin1")
        if (response.includes("\r\n")) return Number(response.split(" ", 2)[1])
      }
      throw new Error("Upgrade ended without an HTTP response")
    } finally {
      socket.destroy()
    }
  })

const echoServer = Effect.acquireRelease(
  Effect.sync(() =>
    Bun.listen({
      hostname: "127.0.0.1",
      port: 0,
      socket: {
        data(socket, chunk) {
          socket.end(chunk)
        },
      },
    }),
  ),
  (listener) => Effect.sync(() => listener.stop(true)),
)

const bootServer = (configContent?: Record<string, unknown>) =>
  Effect.gen(function* () {
    const directory = (yield* tmpdirScoped("opencode-browser-tunnel-")).path
    const server = yield* ServerProcess.start<never, never>({
      hostname: "127.0.0.1",
      port: 0,
      password: "secret",
      app: { version: "test-version", channel: "latest" },
      database: { path: ":memory:" },
      models: { fetch: false },
      fs: { filewatcher: false },
      config: {
        directory,
        project: false,
        ...(configContent ? { content: JSON.stringify(configContent) } : {}),
      },
    })
    return { base: HttpServer.formatAddress(server.address) }
  })

const postJson = (base: string, pathname: string, body: unknown, headers: Record<string, string> = {}) =>
  Effect.promise(() =>
    fetch(new URL(pathname, base), {
      method: "POST",
      headers: { "content-type": "application/json", ...headers },
      body: JSON.stringify(body),
    }),
  )

const mintTicket = (base: string, connectionID: string, authorization = authHeader) =>
  Effect.gen(function* () {
    const res = yield* postJson(
      base,
      BROWSER_TUNNEL_TOKEN_PATH,
      { connectionID, protocol: 1 },
      { authorization, [PTY_CONNECT_TOKEN_HEADER]: PTY_CONNECT_TOKEN_HEADER_VALUE },
    )
    expect(res.status).toBe(200)
    return (yield* Effect.promise(() => res.json())) as {
      ticket: string
      expiresIn: number
      protocol: number
      path: string
    }
  })

const openSocket = (url: URL, headers: Record<string, string>) =>
  Effect.acquireRelease(
    Effect.sync(() => {
      const ws = new URL(url)
      ws.protocol = "ws:"
      return new WebSocket(ws, { headers })
    }),
    (ws) => Effect.sync(() => ws.terminate()),
  )

const exchange = (socket: WebSocket, frame: StreamWire.Frame & { readonly streamID: number }) =>
  Effect.promise(
    () =>
      new Promise<StreamWire.Frame>((resolve, reject) => {
        const onMessage = (raw: Uint8Array) => {
          const decoded = StreamWire.decodeFrame(raw)
          if ("streamID" in decoded && decoded.streamID === frame.streamID) {
            socket.off("message", onMessage)
            socket.off("error", onError)
            resolve(decoded)
          }
        }
        const onError = (error: Error) => {
          socket.off("message", onMessage)
          reject(error)
        }
        socket.on("message", onMessage)
        socket.once("error", onError)
        socket.send(StreamWire.encodeFrame(frame))
      }),
  )

it.live(
  "mints per-connection single-use tickets, enforces egress policy and grants, and replaces only matching connectionIDs",
  () =>
    Effect.gen(function* () {
      const env = yield* bootServer()

      // Token endpoint enforces server auth, CSRF header, and Origin.
      const unauth = yield* postJson(env.base, BROWSER_TUNNEL_TOKEN_PATH, { connectionID: "first", protocol: 1 })
      expect(unauth.status).toBe(401)
      yield* Effect.promise(() => unauth.text())

      const noHeader = yield* postJson(
        env.base,
        BROWSER_TUNNEL_TOKEN_PATH,
        { connectionID: "first", protocol: 1 },
        { authorization: authHeader },
      )
      expect(noHeader.status).toBe(403)
      yield* Effect.promise(() => noHeader.text())

      const badOrigin = yield* postJson(
        env.base,
        BROWSER_TUNNEL_TOKEN_PATH,
        { connectionID: "first", protocol: 1 },
        {
          authorization: authHeader,
          [PTY_CONNECT_TOKEN_HEADER]: PTY_CONNECT_TOKEN_HEADER_VALUE,
          origin: "https://untrusted.example",
        },
      )
      expect(badOrigin.status).toBe(403)
      yield* Effect.promise(() => badOrigin.text())

      const issued = yield* mintTicket(env.base, "first")
      expect(issued.path).toBe(BROWSER_TUNNEL_PATH)
      expect(issued.protocol).toBe(1)
      expect(issued.expiresIn).toBe(30)

      const url = new URL(issued.path, env.base)
      const headers = {
        [BROWSER_TUNNEL_CONNECTION_HEADER]: "first",
        [BROWSER_TUNNEL_PROTOCOL_HEADER]: "1",
        [BROWSER_TUNNEL_TICKET_HEADER]: issued.ticket,
      }

      // Upgrade refuses query-string tickets, empty tickets, mismatched bindings, and untrusted origins.
      const queryTicket = new URL(url)
      queryTicket.searchParams.set("ticket", issued.ticket)
      expect(yield* upgradeStatus(queryTicket, headers)).toBe(403)
      expect(
        yield* upgradeStatus(url, { ...headers, [BROWSER_TUNNEL_TICKET_HEADER]: "", authorization: authHeader }),
      ).toBe(403)
      expect(yield* upgradeStatus(url, { ...headers, [BROWSER_TUNNEL_CONNECTION_HEADER]: "other" })).toBe(403)
      expect(yield* upgradeStatus(url, { ...headers, [BROWSER_TUNNEL_PROTOCOL_HEADER]: "2" })).toBe(403)
      expect(yield* upgradeStatus(url, { ...headers, origin: "https://untrusted.example" })).toBe(403)

      const info = yield* Effect.promise(() => fetch(new URL("/api/info", env.base), { headers }))
      expect(info.status).toBe(401)
      yield* Effect.promise(() => info.text())

      // Grant works on a pending connection, rejects unauthenticated/untrusted/unknown/reserved targets.
      const grantUnauth = yield* postJson(env.base, BROWSER_TUNNEL_GRANT_PATH, {
        connectionID: "first",
        target: { host: "10.0.0.5", port: 4000 },
      })
      expect(grantUnauth.status).toBe(401)
      yield* Effect.promise(() => grantUnauth.text())

      const grantBadOrigin = yield* postJson(
        env.base,
        BROWSER_TUNNEL_GRANT_PATH,
        { connectionID: "first", target: { host: "10.0.0.5", port: 4000 } },
        { authorization: authHeader, origin: "https://untrusted.example" },
      )
      expect(grantBadOrigin.status).toBe(403)
      yield* Effect.promise(() => grantBadOrigin.text())

      const grantUnknown = yield* postJson(
        env.base,
        BROWSER_TUNNEL_GRANT_PATH,
        { connectionID: "missing", target: { host: "10.0.0.5", port: 4000 } },
        { authorization: authHeader },
      )
      expect(grantUnknown.status).toBe(403)
      yield* Effect.promise(() => grantUnknown.text())

      const grantMetadata = yield* postJson(
        env.base,
        BROWSER_TUNNEL_GRANT_PATH,
        { connectionID: "first", target: { host: "169.254.169.254", port: 80 } },
        { authorization: authHeader },
      )
      expect(grantMetadata.status).toBe(403)
      yield* Effect.promise(() => grantMetadata.text())

      const grantReservedPort = yield* postJson(
        env.base,
        BROWSER_TUNNEL_GRANT_PATH,
        { connectionID: "first", target: { host: "127.0.0.1", port: Number(url.port) } },
        { authorization: authHeader },
      )
      expect(grantReservedPort.status).toBe(403)
      yield* Effect.promise(() => grantReservedPort.text())

      const grantOk = yield* postJson(
        env.base,
        BROWSER_TUNNEL_GRANT_PATH,
        { connectionID: "first", target: { host: "10.0.0.5", port: 4000 }, ports: [24678] },
        { authorization: authHeader },
      )
      expect(grantOk.status).toBe(204)

      // Valid upgrade succeeds; replaying the single-use ticket fails.
      const socket = yield* openSocket(url, headers)
      yield* Effect.promise(() => once(socket, "open"))
      expect(yield* upgradeStatus(url, headers)).toBe(403)

      const echo = yield* echoServer
      expect(
        yield* exchange(socket, {
          type: StreamWire.FrameType.OPEN,
          streamID: 1,
          host: "127.0.0.1",
          port: echo.port,
          initialWindow: 4096,
        }),
      ).toMatchObject({ type: StreamWire.FrameType.OPENED, streamID: 1 })
      const ping = { type: StreamWire.FrameType.DATA, streamID: 1, data: Uint8Array.of(120) } as const
      expect(yield* exchange(socket, ping)).toEqual(ping)

      // Egress policy blocks the server's own reserved port and cloud metadata addresses.
      expect(
        yield* exchange(socket, {
          type: StreamWire.FrameType.OPEN,
          streamID: 3,
          host: "127.0.0.1",
          port: Number(url.port),
          initialWindow: 4096,
        }),
      ).toMatchObject({ type: StreamWire.FrameType.RESET, streamID: 3, code: StreamWire.ResetCode.POLICY_DENIED })
      expect(
        yield* exchange(socket, {
          type: StreamWire.FrameType.OPEN,
          streamID: 5,
          host: "169.254.169.254",
          port: 80,
          initialWindow: 4096,
        }),
      ).toMatchObject({ type: StreamWire.FrameType.RESET, streamID: 5, code: StreamWire.ResetCode.POLICY_DENIED })

      // A distinct connectionID coexists without replacing the first socket.
      const secondTicket = yield* mintTicket(env.base, "second")
      const secondSocket = yield* openSocket(url, {
        [BROWSER_TUNNEL_CONNECTION_HEADER]: "second",
        [BROWSER_TUNNEL_PROTOCOL_HEADER]: "1",
        [BROWSER_TUNNEL_TICKET_HEADER]: secondTicket.ticket,
      })
      yield* Effect.promise(() => once(secondSocket, "open"))
      expect(socket.readyState).toBe(WebSocket.OPEN)

      // Upgrading again with the same connectionID replaces the prior socket with 4002.
      const replaceTicket = yield* mintTicket(env.base, "first")
      const closed = once(socket, "close")
      const replacement = yield* openSocket(url, {
        [BROWSER_TUNNEL_CONNECTION_HEADER]: "first",
        [BROWSER_TUNNEL_PROTOCOL_HEADER]: "1",
        [BROWSER_TUNNEL_TICKET_HEADER]: replaceTicket.ticket,
      })
      yield* Effect.promise(() => once(replacement, "open"))
      const [code] = yield* Effect.promise(() => closed)
      expect(code).toBe(BrowserTunnelHost.CLOSE_ATTACHMENT_REPLACED)
      expect(secondSocket.readyState).toBe(WebSocket.OPEN)

      // Closing the only socket for a connection drops its entry so subsequent grants fail closed.
      const secondClosed = once(secondSocket, "close")
      secondSocket.close(1000, "done")
      yield* Effect.promise(() => secondClosed)
      const statusAfterClose = yield* postJson(
        env.base,
        BROWSER_TUNNEL_GRANT_PATH,
        { connectionID: "second", target: { host: "10.0.0.5", port: 4000 } },
        { authorization: authHeader },
      ).pipe(
        Effect.flatMap((res) => Effect.promise(() => res.text()).pipe(Effect.as(res.status))),
        Effect.repeat({
          until: (status) => status === 403,
          schedule: Schedule.spaced("20 millis").pipe(Schedule.upTo({ duration: "2 seconds" })),
        }),
      )
      expect(statusAfterClose).toBe(403)
    }),
  20_000,
)

it.live(
  "binds browser tunnel tickets, grants, and active sockets to the issuing device principal and terminates on revocation",
  () =>
    Effect.gen(function* () {
      const env = yield* bootServer({ experimental: { devices: true } })
      const url = new URL(BROWSER_TUNNEL_PATH, env.base)

      // Pair a client device to obtain an ocdev_* token and its dev_* ID.
      const pairRes = yield* postJson(env.base, "/api/pair", {}, { authorization: authHeader })
      expect(pairRes.status).toBe(200)
      const { code } = (yield* Effect.promise(() => pairRes.json())) as { code: string }
      const connectRes = yield* Effect.promise(() =>
        fetch(new URL(`/auth/connect/${encodeURIComponent(code)}?name=Laptop`, env.base), {
          headers: { accept: "application/json" },
        }),
      )
      expect(connectRes.status).toBe(200)
      const { token } = (yield* Effect.promise(() => connectRes.json())) as { token: string }
      const deviceAuth = `Basic ${btoa(`opencode:${token}`)}`

      const listRes = yield* Effect.promise(() =>
        fetch(new URL("/api/experimental/device", env.base), { headers: { authorization: deviceAuth } }),
      )
      expect(listRes.status).toBe(200)
      const list = (yield* Effect.promise(() => listRes.json())) as {
        data: Array<{ id: string; current: boolean }>
      }
      const deviceId = list.data.find((d) => d.current)?.id
      expect(deviceId).toBeDefined()

      // Device opens an active tunnel and holds an unredeemed ticket for a second connection.
      const activeTicket = yield* mintTicket(env.base, "dev-active", deviceAuth)
      const pendingTicket = yield* mintTicket(env.base, "dev-pending", deviceAuth)
      const deviceSocket = yield* openSocket(url, {
        [BROWSER_TUNNEL_CONNECTION_HEADER]: "dev-active",
        [BROWSER_TUNNEL_PROTOCOL_HEADER]: "1",
        [BROWSER_TUNNEL_TICKET_HEADER]: activeTicket.ticket,
      })
      yield* Effect.promise(() => once(deviceSocket, "open"))

      // Another principal cannot mint tickets or add egress grants on the device's connection.
      const hijackTicket = yield* postJson(
        env.base,
        BROWSER_TUNNEL_TOKEN_PATH,
        { connectionID: "dev-active", protocol: 1 },
        { authorization: authHeader, [PTY_CONNECT_TOKEN_HEADER]: PTY_CONNECT_TOKEN_HEADER_VALUE },
      )
      expect(hijackTicket.status).toBe(403)
      const hijackGrant = yield* postJson(
        env.base,
        BROWSER_TUNNEL_GRANT_PATH,
        { connectionID: "dev-active", target: { host: "10.0.0.5", port: 4000 } },
        { authorization: authHeader },
      )
      expect(hijackGrant.status).toBe(403)

      // The password principal's own tunnel stays open across device revocation.
      const pwTicket = yield* mintTicket(env.base, "pw-active", authHeader)
      const pwSocket = yield* openSocket(url, {
        [BROWSER_TUNNEL_CONNECTION_HEADER]: "pw-active",
        [BROWSER_TUNNEL_PROTOCOL_HEADER]: "1",
        [BROWSER_TUNNEL_TICKET_HEADER]: pwTicket.ticket,
      })
      yield* Effect.promise(() => once(pwSocket, "open"))

      // Revoking the device immediately closes its active tunnel and invalidates its pending ticket.
      const deviceClosed = once(deviceSocket, "close")
      const delRes = yield* Effect.promise(() =>
        fetch(new URL(`/api/experimental/device/${deviceId}`, env.base), {
          method: "DELETE",
          headers: { authorization: authHeader },
        }),
      )
      expect(delRes.status).toBe(204)
      yield* Effect.promise(() => deviceClosed)

      const pendingStatus = yield* upgradeStatus(url, {
        [BROWSER_TUNNEL_CONNECTION_HEADER]: "dev-pending",
        [BROWSER_TUNNEL_PROTOCOL_HEADER]: "1",
        [BROWSER_TUNNEL_TICKET_HEADER]: pendingTicket.ticket,
      })
      expect([401, 403]).toContain(pendingStatus)
      expect(pwSocket.readyState).toBe(WebSocket.OPEN)
    }),
  20_000,
)

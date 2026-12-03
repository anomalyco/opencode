import { expect, test } from "bun:test"
import { request } from "node:http"
import { EgressPolicy } from "../src/egress-policy.js"
import { BrowserProxy } from "../src/proxy.js"
import { StreamMux } from "../src/stream-mux.js"
import type { BrowserTunnelHost } from "../src/tunnel-host.js"

type SocketHalf = {
  setPeer(other: SocketHalf): void
  deliver(data: Uint8Array): void
  deliverClose(code: number, reason: string): void
  readonly socket: BrowserTunnelHost.BinarySocket
}

function createSocketPair(): readonly [BrowserTunnelHost.BinarySocket, BrowserTunnelHost.BinarySocket] {
  const makeHalf = (): SocketHalf => {
    const messageListeners = new Set<(data: Uint8Array | string) => void>()
    const closeListeners = new Set<(code: number, reason: string) => void>()
    const errorListeners = new Set<(error: Error) => void>()
    let readyState = 1
    let peer: SocketHalf | undefined
    const self: SocketHalf = {
      setPeer(other: SocketHalf) {
        peer = other
      },
      deliver(data: Uint8Array) {
        if (readyState !== 1) return
        messageListeners.forEach((listener) => listener(data))
      },
      deliverClose(code: number, reason: string) {
        if (readyState === 3) return
        readyState = 3
        closeListeners.forEach((listener) => listener(code, reason))
      },
      socket: {
        get readyState() {
          return readyState
        },
        bufferedAmount: 0,
        send(data: Uint8Array, onWritten?: (error?: Error) => void) {
          const copy = new Uint8Array(data)
          queueMicrotask(() => {
            onWritten?.()
            peer?.deliver(copy)
          })
        },
        close(code = 1000, reason = "") {
          if (readyState === 3) return
          readyState = 3
          queueMicrotask(() => {
            closeListeners.forEach((listener) => listener(code, reason))
            peer?.deliverClose(code, reason)
          })
        },
        terminate() {
          self.socket.close(1006, "terminated")
        },
        onMessage(listener: (data: Uint8Array | string) => void) {
          messageListeners.add(listener)
          return () => messageListeners.delete(listener)
        },
        onClose(listener: (code: number, reason: string) => void) {
          closeListeners.add(listener)
          return () => closeListeners.delete(listener)
        },
        onError(listener: (error: Error) => void) {
          errorListeners.add(listener)
          return () => errorListeners.delete(listener)
        },
      } satisfies BrowserTunnelHost.BinarySocket,
    }
    return self
  }
  const a = makeHalf()
  const b = makeHalf()
  a.setPeer(b)
  b.setPeer(a)
  return [a.socket, b.socket] as const
}

function proxyGet(proxy: BrowserProxy.Proxy, targetUrl: string) {
  const auth = `Basic ${Buffer.from(`${proxy.credentials.username}:${proxy.credentials.password}`).toString("base64")}`
  return new Promise<{ status: number; headers: Record<string, string | string[] | undefined>; body: string }>(
    (resolve, reject) => {
      const req = request(
        {
          host: proxy.host,
          port: proxy.port,
          method: "GET",
          path: targetUrl,
          headers: {
            host: new URL(targetUrl).host,
            "proxy-authorization": auth,
          },
        },
        (res) => {
          const chunks: Buffer[] = []
          res.on("data", (chunk: Buffer) => chunks.push(chunk))
          res.on("end", () => {
            resolve({
              status: res.statusCode ?? 0,
              headers: res.headers,
              body: Buffer.concat(chunks).toString("utf8"),
            })
          })
        },
      )
      req.on("error", reject)
      req.end()
    },
  )
}

test("falls back to the reachable verified address without a second DNS lookup", async () => {
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("preview") })
  const lookups: string[] = []
  const policy = EgressPolicy.makePolicy({
    resolve: async (host) => {
      lookups.push(host)
      return [
        { address: "::1", family: 6 },
        { address: "127.0.0.1", family: 4 },
      ]
    },
  })
  try {
    const target = { host: "preview.example.invalid", port: Number(server.url.port) }
    const socket = await EgressPolicy.resolveAndConnect(target, policy)
    try {
      expect(socket.remoteAddress).toBe("127.0.0.1")
      expect(lookups).toEqual([target.host])
    } finally {
      socket.destroy()
    }
  } finally {
    await server.stop(true)
  }
})

test("split-origin loopback Vite assets work with zero config while DNS rebinding is still blocked with 502", async () => {
  const appServer = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch: () => new Response("<!doctype html><script type=module></script>", { headers: { "content-type": "text/html" } }),
  })
  const viteServer = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch: () =>
      new Response("export const ok = true", {
        headers: {
          "content-type": "application/javascript",
          "access-control-allow-origin": "http://app.dev.example",
        },
      }),
  })
  const appPort = Number(appServer.url.port)
  const vitePort = Number(viteServer.url.port)
  const pinnedHosts = new Map<string, EgressPolicy.PinnableAddressClass>([["rebind.evil.example", "public"]])
  const policy = EgressPolicy.makePolicy({
    pinnedHosts,
    hostsFilePath: "/nonexistent/hosts",
    resolve: async () => [{ address: "127.0.0.1", family: 4 }],
  })
  // Only the primary app origin was navigated (no config, no grant for assets.dev.example).
  policy.grant("app.dev.example", appPort)

  const [clientSocket, serverSocket] = createSocketPair()
  const serverMux = StreamMux.createServerMux(serverSocket, { policy })
  const clientMux = StreamMux.createClientMux(clientSocket)
  const proxy = await BrowserProxy.make({
    openStream: (target, signal) => clientMux.openStream(target, signal),
  })
  try {
    const appRes = await proxyGet(proxy, `http://app.dev.example:${appPort}/`)
    const assetRes = await proxyGet(proxy, `http://assets.dev.example:${vitePort}/main.js`)
    const rebindRes = await proxyGet(proxy, `http://rebind.evil.example:${vitePort}/main.js`)

    expect(appRes.status).toBe(200)
    expect(assetRes.status).toBe(200)
    expect(assetRes.body).toBe("export const ok = true")
    expect(assetRes.headers["access-control-allow-origin"]).toBe("http://app.dev.example")
    expect(rebindRes.status).toBe(502)
    expect(rebindRes.body).toContain("Blocked DNS rebinding")
  } finally {
    await proxy.close()
    clientMux.close()
    serverMux.close()
    await appServer.stop(true)
    await viteServer.stop(true)
  }
})

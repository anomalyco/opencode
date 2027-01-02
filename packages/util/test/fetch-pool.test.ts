import { afterEach, describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { FetchHttpClient } from "effect/http"
import type { NetworkInterfaceInfo } from "node:os"
import { fetchLayer } from "../src/effect/app-node-platform.js"
import { createFetchPool } from "../src/runtime/fetch-pool.bun.js"

const ipv4 = (address: string, internal = false): NetworkInterfaceInfo => ({
  address,
  netmask: "255.255.255.0",
  family: "IPv4",
  mac: "00:00:00:00:00:00",
  internal,
  cidr: `${address}/24`,
})

const ipv6 = (address: string, internal = false): NetworkInterfaceInfo => ({
  address,
  netmask: "ffff:ffff:ffff:ffff::",
  family: "IPv6",
  mac: "00:00:00:00:00:00",
  internal,
  cidr: `${address}/64`,
  scopeid: 0,
})

function startServer() {
  let connections = 0
  const slowReceived = Promise.withResolvers<void>()
  const releaseSlow = Promise.withResolvers<void>()
  const server = Bun.listen({
    hostname: "127.0.0.1",
    port: 0,
    socket: {
      open() {
        connections++
      },
      data(socket, data) {
        const text = data.toString()
        if (text.includes("GET /slow ")) {
          slowReceived.resolve()
          void releaseSlow.promise.then(() => {
            socket.write("HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length: 4\r\n\r\nslow")
          })
          return
        }
        socket.write("HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nok")
      },
    },
  })
  return {
    url: `http://127.0.0.1:${server.port}`,
    connections: () => connections,
    waitSlow: () => slowReceived.promise,
    releaseSlow: () => releaseSlow.resolve(),
    stop: () => {
      releaseSlow.resolve()
      server.stop(true)
    },
  }
}

let cleanup: Array<() => void> = []

afterEach(() => {
  cleanup.forEach((fn) => fn())
  cleanup = []
})

describe("fetch pool", () => {
  test("reuses keep-alive connections when network interfaces are unchanged", async () => {
    const server = startServer()
    const pool = createFetchPool({
      interfaces: () => ({ lo0: [ipv4("127.0.0.1", true)], en0: [ipv4("10.0.0.10")] }),
    })
    cleanup.push(
      () => pool.close(),
      () => server.stop(),
    )

    expect(await (await pool.fetch(`${server.url}/1`)).text()).toBe("ok")
    expect(await (await pool.fetch(`${server.url}/2`)).text()).toBe("ok")
    expect(server.connections()).toBe(1)
  })

  test("rotates the pool when a VPN interface connects or disconnects", async () => {
    const server = startServer()
    let current: Record<string, NetworkInterfaceInfo[]> = {
      lo0: [ipv4("127.0.0.1", true)],
      en0: [ipv4("10.0.0.10")],
    }
    const pool = createFetchPool({ interfaces: () => current })
    cleanup.push(
      () => pool.close(),
      () => server.stop(),
    )

    expect(await (await pool.fetch(`${server.url}/1`)).text()).toBe("ok")
    expect(server.connections()).toBe(1)

    // VPN tunnel comes up: next request must dial a fresh connection.
    current = { ...current, utun4: [ipv4("10.200.0.5")] }
    expect(await (await pool.fetch(`${server.url}/2`)).text()).toBe("ok")
    expect(server.connections()).toBe(2)

    // Subsequent request on the same VPN state reuses the new connection.
    expect(await (await pool.fetch(`${server.url}/3`)).text()).toBe("ok")
    expect(server.connections()).toBe(2)

    // VPN tunnel drops: next request dials fresh again.
    current = { lo0: [ipv4("127.0.0.1", true)], en0: [ipv4("10.0.0.10")] }
    expect(await (await pool.fetch(`${server.url}/4`)).text()).toBe("ok")
    expect(server.connections()).toBe(3)
  })

  test("ignores link-local and internal interface churn", async () => {
    const server = startServer()
    let current: Record<string, NetworkInterfaceInfo[]> = {
      lo0: [ipv4("127.0.0.1", true)],
      en0: [ipv4("10.0.0.10")],
    }
    const pool = createFetchPool({ interfaces: () => current })
    cleanup.push(
      () => pool.close(),
      () => server.stop(),
    )

    expect(await (await pool.fetch(`${server.url}/1`)).text()).toBe("ok")
    expect(server.connections()).toBe(1)

    current = {
      ...current,
      awdl0: [ipv6("fe80::1234:5678:9abc:def0")],
      llw0: [ipv4("169.254.1.2")],
      lo1: [ipv4("127.0.0.2", true)],
    }
    expect(await (await pool.fetch(`${server.url}/2`)).text()).toBe("ok")
    expect(server.connections()).toBe(1)
  })

  test("lets in-flight requests finish while new requests open a fresh connection", async () => {
    const server = startServer()
    let current: Record<string, NetworkInterfaceInfo[]> = {
      en0: [ipv4("10.0.0.10")],
    }
    const pool = createFetchPool({ interfaces: () => current })
    cleanup.push(
      () => pool.close(),
      () => server.stop(),
    )

    const slow = pool.fetch(`${server.url}/slow`).then((response) => response.text())
    await server.waitSlow()
    expect(server.connections()).toBe(1)

    current = { ...current, utun4: [ipv4("10.200.0.5")] }
    const fast = pool.fetch(`${server.url}/fast`).then((response) => response.text())
    expect(await fast).toBe("ok")
    expect(server.connections()).toBe(2)

    server.releaseSlow()
    expect(await slow).toBe("slow")

    // Once the slow request returns on the old session, the new session is still used.
    expect(await (await pool.fetch(`${server.url}/after`)).text()).toBe("ok")
    expect(server.connections()).toBe(2)
  })

  test("tolerates networkInterfaces errors without flushing the pool", async () => {
    const server = startServer()
    let fail = false
    const pool = createFetchPool({
      interfaces: () => {
        if (fail) throw new Error("getifaddrs failed")
        return { en0: [ipv4("10.0.0.10")] }
      },
    })
    cleanup.push(
      () => pool.close(),
      () => server.stop(),
    )

    expect(await (await pool.fetch(`${server.url}/1`)).text()).toBe("ok")
    fail = true
    expect(await (await pool.fetch(`${server.url}/2`)).text()).toBe("ok")
    expect(server.connections()).toBe(1)
  })

  test("fetchLayer preserves explicit and scoped fetch overrides and pools default fetch", async () => {
    const custom = (async () => new Response("custom")) as unknown as typeof globalThis.fetch
    const resolve = Effect.gen(function* () {
      return yield* FetchHttpClient.Fetch
    })

    const fromArg = await Effect.runPromise(resolve.pipe(Effect.provide(fetchLayer(custom))))
    expect(fromArg).toBe(custom)

    const fromContext = await Effect.runPromise(
      resolve.pipe(Effect.provide(fetchLayer()), Effect.provideService(FetchHttpClient.Fetch, custom)),
    )
    expect(fromContext).toBe(custom)

    const server = startServer()
    cleanup.push(() => server.stop())
    const body = await Effect.runPromise(
      Effect.gen(function* () {
        const fetch = yield* FetchHttpClient.Fetch
        expect(fetch).not.toBe(globalThis.fetch)
        return yield* Effect.promise(() => fetch(`${server.url}/layer`).then((response) => response.text()))
      }).pipe(Effect.provide(fetchLayer())),
    )
    expect(body).toBe("ok")
  })
})

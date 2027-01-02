import { expect } from "bun:test"
import { InMemoryTransport } from "@modelcontextprotocol/client"
import { McpClient } from "@opencode/core/mcp/client"
import { McpTarget } from "@opencode/core/mcp/target"
import { Cause, Effect, Exit, Fiber, FiberSet, Latch, Queue, Result, Scope } from "effect"
import { FetchHttpClient } from "effect/http"
import { hostEnvironmentLayer } from "../fixture/environment"
import { advance } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { make } from "./fixture/server"

const it = testEffect(hostEnvironmentLayer)

const connect = Effect.fnUntraced(function* () {
  const fork = yield* FiberSet.makeRuntime<never, void, never>()
  const parent = yield* Effect.scope
  const scope = yield* Scope.fork(parent)
  const [client, server] = InMemoryTransport.createLinkedPair()
  const fixture = make({}, { added: [] }, () => {})
  yield* Effect.promise(() => fixture.connect(server))
  const connection = yield* McpClient.connect({
    server: "fixture",
    target: { type: "attached", transport: client },
    directory: import.meta.dir,
  }).pipe(Scope.provide(scope))
  const closed: string[] = []
  connection.onClose((reason) => {
    closed.push(reason)
    fork(Scope.close(scope, Exit.void))
  })
  return { client, server, connection, closed }
})

it.effect("a late tool response after cancellation does not explain a later disconnect", () =>
  Effect.gen(function* () {
    const { server, connection, closed } = yield* connect()
    const calls = yield* Queue.unbounded<string | number>()
    const cancelled = Promise.withResolvers<unknown>()
    const handle = server.onmessage
    server.onmessage = (message) => {
      if (!("method" in message)) return handle?.(message)
      if (message.method === "notifications/cancelled") cancelled.resolve(message.params?.requestId)
      if (message.method === "tools/call" && "id" in message && message.params?.name === "click") {
        Queue.offerUnsafe(calls, message.id)
        return
      }
      handle?.(message)
    }

    const click = connection.callTool({ name: "click" }).pipe(Effect.forkChild)
    const first = yield* click
    const id = yield* Queue.take(calls)
    yield* Fiber.interrupt(first)
    // Let the SDK remove the aborted request in its promise finalizer before the reply arrives.
    expect(yield* Effect.promise(() => cancelled.promise)).toBe(id)
    yield* Effect.promise(() =>
      server.send({
        jsonrpc: "2.0",
        id,
        result: { isError: true, content: [{ type: "text", text: "tab is gone" }] },
      }),
    )
    expect(closed).toEqual([])
    expect((yield* connection.callTool({ name: "echo", args: { text: "ok" } })).content).toEqual([
      { type: "text", text: "ok" },
    ])

    const pending = yield* click
    yield* Queue.take(calls)
    yield* Effect.promise(() => server.close())
    expect((yield* Fiber.join(pending).pipe(Effect.flip)).message).toBe("Connection closed")
    expect(closed).toEqual(["Connection closed"])
  }),
)

it.effect("an in-flight call keeps the transport error when onClose closes the connection scope", () =>
  Effect.gen(function* () {
    const { client, server, connection, closed } = yield* connect()
    const received = yield* Latch.make()
    server.onmessage = (message) => {
      if ("method" in message && message.method === "tools/call") received.openUnsafe()
    }
    const pending = yield* connection.callTool({ name: "click" }).pipe(Effect.forkChild)
    yield* received.await
    const error = "MCP server process exited with code 1: boom"
    client.onerror?.(new Error(error))
    yield* Effect.promise(() => server.send({ jsonrpc: "2.0", id: "late", result: {} }))
    yield* Effect.promise(() => server.close())

    expect(closed).toEqual([`Connection closed: ${error}`])
    expect((yield* Fiber.join(pending).pipe(Effect.flip)).message).toBe(`Connection closed: ${error}`)
  }),
)

it.effect("intentional shutdown clears earlier transport errors", () =>
  Effect.gen(function* () {
    const closed = yield* Effect.scoped(
      Effect.gen(function* () {
        const { client, closed } = yield* connect()
        client.onerror?.(new Error("temporary failure"))
        return closed
      }),
    )
    expect(closed).toEqual(["Connection closed"])
  }),
)

it.effect("treats Bun and Node socket errors as transient while refusing permanent TLS and HTTP 400 errors", () =>
  Effect.gen(function* () {
    const target = Result.getOrThrow(
      McpTarget.remote("fixture", {
        type: "remote",
        url: "http://mcp.invalid/mcp",
        oauth: false,
        codemode: false,
      }),
    )
    const dial = Effect.fnUntraced(function* (respond: () => Promise<Response>) {
      const state = { calls: 0 }
      const stub: typeof fetch = Object.assign(
        () => {
          state.calls++
          return respond()
        },
        { preconnect: () => {} },
      )
      const running = yield* Effect.scoped(
        McpClient.connect({ server: "fixture", target, directory: import.meta.dir }),
      ).pipe(Effect.provideService(FetchHttpClient.Fetch, stub), Effect.exit, Effect.forkChild({ startImmediately: true }))
      yield* advance(() => running.pollUnsafe() !== undefined)
      const exit = yield* Fiber.join(running)
      const error = Exit.isFailure(exit) ? Cause.squash(exit.cause) : undefined
      return {
        calls: state.calls,
        refusal: error instanceof McpClient.ConnectError ? error.refusal : "not-connect-error",
        message: error instanceof McpClient.ConnectError ? error.message : "",
      }
    })

    const bunRefused = yield* dial(() =>
      Promise.reject(
        Object.assign(new Error("Unable to connect. Is the computer able to access the url?"), {
          code: "ConnectionRefused",
        }),
      ),
    )
    expect(bunRefused.refusal).toBe(undefined)
    expect(bunRefused.calls).toBe(3)
    expect(bunRefused.message).toContain("(ConnectionRefused)")

    const nodeHappyEyeballs = yield* dial(() =>
      Promise.reject(
        new TypeError("fetch failed", {
          cause: new AggregateError([
            Object.assign(new Error("connect ECONNREFUSED ::1:8080"), { code: "ECONNREFUSED" }),
          ]),
        }),
      ),
    )
    expect(nodeHappyEyeballs.refusal).toBe(undefined)
    expect(nodeHappyEyeballs.calls).toBe(3)
    expect(nodeHappyEyeballs.message).toContain("(ECONNREFUSED)")

    const expiredCert = yield* dial(() =>
      Promise.reject(Object.assign(new Error("certificate has expired"), { code: "CERT_HAS_EXPIRED" })),
    )
    expect(expiredCert.refusal).toBe("answered")
    expect(expiredCert.calls).toBe(1)
    expect(expiredCert.message).toContain("(CERT_HAS_EXPIRED)")

    const aborted = yield* dial(() =>
      Promise.reject(Object.assign(new Error("Request aborted"), { code: "UND_ERR_ABORTED" })),
    )
    expect(aborted.refusal).toBe("answered")
    expect(aborted.calls).toBe(1)

    // In auto mode, HTTP 400 on server/discover falls back once to legacy initialize, then stops without retry.
    const badRequest = yield* dial(() => Promise.resolve(new Response("bad request", { status: 400 })))
    expect(badRequest.refusal).toBe("answered")
    expect(badRequest.calls).toBe(2)
  }),
)

import { describe, expect, test } from "bun:test"
import { once } from "node:events"
import { EOL } from "node:os"
import { PassThrough } from "node:stream"
import { pluginWaitTarget, rawRequest, resolveOperation, writeBody } from "./api"

describe("api request resolution", () => {
  test("resolves an operation ID with path and query parameters", () => {
    expect(
      resolveOperation(
        {
          paths: {
            "/api/session/{sessionID}": {
              get: { operationId: "session.get" },
            },
          },
        },
        "session.get",
        { sessionID: "ses/a", workspace: "work" },
      ),
    ).toEqual({ method: "GET", path: "/api/session/ses%2Fa?workspace=work" })
  })

  test("rejects a missing path parameter", () => {
    expect(() =>
      resolveOperation(
        { paths: { "/api/session/{sessionID}": { get: { operationId: "session.get" } } } },
        "session.get",
        {},
      ),
    ).toThrow("Missing path parameter: sessionID")
  })

  test("resolves curl-like method and path input", () => {
    expect(rawRequest(["post", "/api/foo"])).toEqual({ method: "POST", path: "/api/foo" })
    expect(rawRequest(["session.list"])).toBeUndefined()
  })
})

describe("api plugin wait targeting", () => {
  test.each([
    "/api/skill",
    "/api/experimental/skill",
    "/api/experimental/skill/greet/file/SKILL.md",
    "/api/model",
    "/api/model/default",
    "/api/provider",
    "/api/integration",
    "/api/agent",
    "/api/agent/build",
    "/api/command",
    "/api/mcp",
    "/api/mcp/resource",
  ])("waits for plugin-backed path %s", (path) => {
    expect(pluginWaitTarget(new URL(path, "http://127.0.0.1:4096"), new Headers(), "GET")).toEqual({
      directory: undefined,
    })
  })

  test.each([
    ["DELETE", "/api/integration/foo/connect/oauth/bar"],
    ["POST", "/api/integration/foo/connect/key"],
    ["POST", "/api/mcp/foo/connect"],
  ])("skips waiting for mutating request %s %s", (method, path) => {
    expect(pluginWaitTarget(new URL(path, "http://127.0.0.1:4096"), new Headers(), method)).toBeUndefined()
  })

  test.each([
    "/api/plugin",
    "/api/info",
    "/openapi.json",
    "/api/session",
    "/api/models-other",
  ])("skips waiting for non-catalog path %s", (path) => {
    expect(pluginWaitTarget(new URL(path, "http://127.0.0.1:4096"), new Headers())).toBeUndefined()
  })

  test("prefers location[directory] over x-opencode-directory", () => {
    const headers = new Headers({ "x-opencode-directory": encodeURIComponent("/from-header") })
    const url = new URL("/api/skill?location%5Bdirectory%5D=%2Ffrom-query", "http://127.0.0.1:4096")
    expect(pluginWaitTarget(url, headers)).toEqual({ directory: "/from-query" })
  })

  test("falls through from empty location[directory] to decoded x-opencode-directory", () => {
    const headers = new Headers({ "x-opencode-directory": encodeURIComponent("/from header") })
    const url = new URL("/api/model?location%5Bdirectory%5D=", "http://127.0.0.1:4096")
    expect(pluginWaitTarget(url, headers)).toEqual({ directory: "/from header" })
  })

  test("falls back to raw x-opencode-directory when percent decoding fails", () => {
    const headers = new Headers({ "x-opencode-directory": "C:\\bad%ZZ\\dir" })
    expect(pluginWaitTarget(new URL("/api/skill", "http://127.0.0.1:4096"), headers)).toEqual({
      directory: "C:\\bad%ZZ\\dir",
    })
  })

  test("preserves Windows backslashes in query and header directories", () => {
    const fromQuery = new URL("/api/skill?location[directory]=C%3A%5Cwork%5Capp", "http://127.0.0.1:4096")
    expect(pluginWaitTarget(fromQuery, new Headers())).toEqual({ directory: "C:\\work\\app" })
    const fromHeader = new Headers({ "x-opencode-directory": "C:\\work\\header" })
    expect(pluginWaitTarget(new URL("/api/skill", "http://127.0.0.1:4096"), fromHeader)).toEqual({
      directory: "C:\\work\\header",
    })
    expect(
      pluginWaitTarget(new URL("/api/skill", "http://127.0.0.1:4096"), new Headers({ "x-opencode-directory": "" })),
    ).toEqual({ directory: undefined })
  })
})

describe("api response output", () => {
  test("writes streamed chunks before the response ends", async () => {
    const output = new PassThrough()
    const written: string[] = []
    output.on("data", (chunk: Buffer) => written.push(chunk.toString()))
    let controller!: ReadableStreamDefaultController<Uint8Array>
    const done = writeBody(new ReadableStream<Uint8Array>({ start: (value) => void (controller = value) }), output)

    const first = once(output, "data")
    controller.enqueue(new TextEncoder().encode('data: {"type":"server.connected"}\n\n'))
    await first
    expect(written).toEqual(['data: {"type":"server.connected"}\n\n'])

    controller.close()
    await done
    expect(written).toEqual(['data: {"type":"server.connected"}\n\n'])
  })

  test("ends output with a newline", async () => {
    const output = new PassThrough()
    const written: string[] = []
    output.on("data", (chunk: Buffer) => written.push(chunk.toString()))
    await writeBody(new Response('{"ok":true}').body, output)
    expect(written.join("")).toBe('{"ok":true}' + EOL)
  })

  test("writes binary output byte for byte", async () => {
    const output = new PassThrough()
    const written: Buffer[] = []
    output.on("data", (chunk: Buffer) => written.push(chunk))
    await writeBody(new Response(new Uint8Array([0x00, 0x01, 0xff])).body, output, false)
    expect([...Buffer.concat(written)]).toEqual([0x00, 0x01, 0xff])
  })

  test("writes text without a final newline unchanged when not adding one", async () => {
    const output = new PassThrough()
    const written: string[] = []
    output.on("data", (chunk: Buffer) => written.push(chunk.toString()))
    await writeBody(new Response("no final newline").body, output, false)
    expect(written.join("")).toBe("no final newline")
  })

  test("stops reading a stream that never ends once the output closes", async () => {
    const output = new PassThrough()
    const cancelled = Promise.withResolvers<void>()
    const body = new ReadableStream<Uint8Array>({
      start: (controller) => controller.enqueue(new TextEncoder().encode("data: first\n\n")),
      cancel: () => cancelled.resolve(),
    })
    const first = once(output, "data")
    const done = writeBody(body, output)

    await first
    output.destroy()
    await done
    await cancelled.promise
  })
})

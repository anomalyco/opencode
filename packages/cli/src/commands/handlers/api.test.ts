import { describe, expect, test } from "bun:test"
import { once } from "node:events"
import { EOL } from "node:os"
import { PassThrough } from "node:stream"
import { Effect } from "effect"
import { rawRequest, resolveOperation, resolveRequest, writeBody } from "./api"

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

  test("applies path and query parameters to a method and path", async () => {
    expect(await resolveRaw("/api/session/{sessionID}", { sessionID: "ses/a", workspace: "work" })).toEqual({
      method: "GET",
      path: "/api/session/ses%2Fa?workspace=work",
    })
  })

  test("overrides a query parameter already in the path", async () => {
    expect((await resolveRaw("/api/session?limit=5&search=a", { limit: "1" })).path).toBe(
      "/api/session?limit=1&search=a",
    )
  })

  test("rejects a missing path parameter in a method and path", async () => {
    await expect(resolveRaw("/api/session/{sessionID}", {})).rejects.toThrow("Missing path parameter: sessionID")
  })

  test("sends a query string as typed when no parameter is added to it", async () => {
    const query = '?q=a%20b&flag&filter={"a":1}'
    expect((await resolveRaw(`/api/session${query}`, {})).path).toBe(`/api/session${query}`)
  })
})

function resolveRaw(path: string, params: Record<string, string>) {
  return Effect.runPromise(resolveRequest({ url: "http://localhost" }, ["get", path], params))
}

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

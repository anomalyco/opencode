import { describe, expect, test } from "bun:test"
import { EOL } from "node:os"
import { rawRequest, resolveOperation, writeBody } from "./api"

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

describe("api response output", () => {
  test("writes streamed chunks before the response ends", async () => {
    const written: string[] = []
    const encoder = new TextEncoder()
    let controller!: ReadableStreamDefaultController<Uint8Array>
    const body = new ReadableStream<Uint8Array>({ start: (value) => void (controller = value) })
    const done = writeBody(body, (chunk) => written.push(typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk)))

    controller.enqueue(encoder.encode('data: {"type":"server.connected"}\n\n'))
    await Bun.sleep(10)
    expect(written).toEqual(['data: {"type":"server.connected"}\n\n'])

    controller.close()
    await done
    expect(written).toEqual(['data: {"type":"server.connected"}\n\n'])
  })

  test("ends output with a newline", async () => {
    const written: string[] = []
    await writeBody(new Response('{"ok":true}').body, (chunk) =>
      written.push(typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk)),
    )
    expect(written.join("")).toBe('{"ok":true}' + EOL)
  })
})

import { describe, expect, test } from "bun:test"
import { serverFunctionErrorStatus, serverFunctionErrors } from "../src/lib/server-function"

const invoke = (url: string, next: () => Promise<Response>) =>
  // SAFETY: serverFunctionErrors only reads event.req.url before delegating to next().
  serverFunctionErrors({ req: new Request(url) } as Parameters<typeof serverFunctionErrors>[0], next)

function expectErrorResponse(value: unknown, status: number) {
  expect(value).toBeInstanceOf(Response)
  if (!(value instanceof Response)) throw new Error("expected Response")
  expect(value.status).toBe(status)
  expect(value.headers.get("cache-control")).toBe("no-store")
  expect(value.headers.get("x-error")).toBe("true")
}

describe("serverFunctionErrorStatus", () => {
  test("maps SolidStart client dispatch and deserialization errors straight to HTTP statuses", () => {
    expect(serverFunctionErrorStatus(new Error("invalid server function: deadbeef-00000000"))).toBe(410)
    expect(
      serverFunctionErrorStatus(
        new Error("Server function stream chunk of 99999999 bytes is larger than the limit of 67108864 bytes."),
      ),
    ).toBe(413)
    expect(serverFunctionErrorStatus(new Error("Seroval Error (step: 3)"))).toBe(400)
    expect(serverFunctionErrorStatus(new Error("Seroval caught an error during the deserialization process."))).toBe(
      400,
    )
    expect(serverFunctionErrorStatus(new Error("database connection reset"))).toBeUndefined()
    expect(
      serverFunctionErrorStatus(new TypeError("Cannot read properties of undefined (reading 'id')")),
    ).toBeUndefined()
    expect(serverFunctionErrorStatus("not an error")).toBeUndefined()
  })
})

describe("serverFunctionErrors", () => {
  test("passes successful /data/_server responses through unchanged", async () => {
    const ok = new Response("ok", { status: 200 })
    const response = await invoke("https://opencode.ai/data/_server?id=deadbeef-00000000", async () => ok)
    expect(response).toBe(ok)
  })

  test("answers retired or unknown server function ids with 410", async () => {
    const urls = [
      "https://opencode.ai/data/_server?id=deadbeef-00000000",
      "https://opencode.ai/data/_server/subscription.get",
    ]
    await Promise.all(
      urls.map(async (url) => {
        const response = await invoke(url, async () => {
          throw new Error("invalid server function: deadbeef-00000000")
        })
        expectErrorResponse(response, 410)
      }),
    )
  })

  test("answers malformed server function streams and Seroval deserialization errors with 400", async () => {
    const errors = [
      new Error("Malformed server function stream."),
      new Error("Seroval Error (step: 3)"),
      new Error("Seroval Error (specific: 8)"),
      new Error("Seroval caught an error during the deserialization process."),
      new Error("missing body"),
      new SyntaxError("Unexpected end of JSON input"),
      new TypeError("result is not iterable"),
      new TypeError("Could not parse content as FormData."),
      new TypeError("No initial boundary string (or you have a truncated message)."),
    ]

    await Promise.all(
      errors.map(async (error) => {
        const response = await invoke("https://opencode.ai/data/_server", async () => {
          throw error
        })
        expectErrorResponse(response, 400)
      }),
    )
  })

  test("answers oversized server function stream chunks with 413", async () => {
    const response = await invoke("https://opencode.ai/data/_server", async () => {
      throw new Error("Server function stream chunk of 99999999 bytes is larger than the limit of 67108864 bytes.")
    })

    expectErrorResponse(response, 413)
  })

  test("rethrows unexpected internal errors on /data/_server and leaves other routes untouched", async () => {
    await expect(
      invoke("https://opencode.ai/data/_server", async () => {
        throw new Error("database connection reset")
      }),
    ).rejects.toThrow("database connection reset")

    await expect(
      invoke("https://opencode.ai/data/_server", async () => {
        throw new TypeError("Cannot read properties of undefined (reading 'id')")
      }),
    ).rejects.toThrow("Cannot read properties of undefined (reading 'id')")

    await expect(
      invoke("https://opencode.ai/data/alibaba/qwen-3", async () => {
        throw new Error("invalid server function: should-not-be-caught-here")
      }),
    ).rejects.toThrow("invalid server function: should-not-be-caught-here")

    await expect(
      invoke("https://opencode.ai/data/_server-other", async () => {
        throw new Error("invalid server function: should-not-be-caught-here")
      }),
    ).rejects.toThrow("invalid server function: should-not-be-caught-here")
  })
})

import { describe, expect, test } from "bun:test"
import { ClientError } from "@opencode/client"
import { isRetryableCatalogError } from "./retry"

const timeout = () => new DOMException("Timed out waiting for the server to respond", "TimeoutError")

describe("catalog retry", () => {
  test("retries a timed-out read, a transport failure and a server fault", () => {
    expect(isRetryableCatalogError(timeout())).toBe(true)
    expect(isRetryableCatalogError(new ClientError("Transport", { cause: timeout() }))).toBe(true)
    expect(isRetryableCatalogError(new ClientError("UnexpectedStatus", { cause: { status: 503 } }))).toBe(true)
  })

  test("stops on a client error or a malformed response", () => {
    expect(isRetryableCatalogError(new ClientError("UnexpectedStatus", { cause: { status: 404 } }))).toBe(false)
    expect(isRetryableCatalogError(new ClientError("MalformedResponse"))).toBe(false)
  })
})

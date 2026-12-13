import { describe, expect, jest, test } from "bun:test"
import { ClientError } from "@opencode/client"
import { isRetryableCatalogError, retryCatalog } from "./retry"

const timeout = () => new DOMException("Timed out waiting for the server to respond", "TimeoutError")

// Yields microtasks until a condition holds, so a load chain with one more await does not need another fixed loop.
async function flush(condition: () => boolean) {
  for (let i = 0; i < 100 && !condition(); i++) await Promise.resolve()

  expect(condition()).toBe(true)
}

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

  test("loads again after a timed-out read", async () => {
    jest.useFakeTimers()

    let reads = 0

    let loaded = false

    const stop = retryCatalog({
      connected: () => true,
      load: async () => {
        reads++

        if (reads === 1) throw timeout()
        loaded = true
      },
    })

    try {
      await flush(() => jest.getTimerCount() === 1)

      expect(reads).toBe(1)
      expect(loaded).toBe(false)

      jest.advanceTimersByTime(500)
      await flush(() => loaded)

      expect(reads).toBe(2)
    } finally {
      stop()
      jest.useRealTimers()
    }
  })

  test("stops retrying after its owner cleans it up", async () => {
    jest.useFakeTimers()

    let reads = 0

    const stop = retryCatalog({
      connected: () => true,
      load: async () => {
        reads++
        throw timeout()
      },
    })

    try {
      await flush(() => jest.getTimerCount() === 1)

      stop()
      jest.advanceTimersByTime(5_000)
      await flush(() => true)

      expect(reads).toBe(1)
    } finally {
      jest.useRealTimers()
    }
  })
})

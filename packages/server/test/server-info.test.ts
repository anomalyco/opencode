import { describe, expect, test } from "bun:test"
import { connectionURLs } from "@opencode/server/server-info"

describe("connectionURLs", () => {
  test("returns the value unchanged for an explicit hostname", () => {
    expect(connectionURLs("http://127.0.0.1:4096")).toEqual(["http://127.0.0.1:4096"])
  })

  test("puts loopback first for a wildcard hostname, without duplicates", () => {
    const urls = connectionURLs("http://0.0.0.0:4096")
    expect(urls[0]).toBe("http://127.0.0.1:4096")
    expect(new Set(urls).size).toBe(urls.length)
  })
})

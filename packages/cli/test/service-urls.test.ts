import { describe, expect, test } from "bun:test"
import { isLoopback } from "../src/services/service-urls"

describe("isLoopback", () => {
  test.each([
    ["localhost", true],
    ["localhost.", true],
    ["foo.localhost", true],
    ["foo.localhost.", true],
    ["127.0.0.1", true],
    ["[::1]", true],
    ["example.com", false],
    ["example.com.", false],
  ] satisfies Array<[string, boolean]>)("classifies %s as loopback: %s", (hostname, loopback) => {
    expect(isLoopback(hostname)).toBe(loopback)
  })
})

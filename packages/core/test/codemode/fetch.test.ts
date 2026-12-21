import { describe, expect, test } from "bun:test"
import { CodeModeFetch } from "@opencode/core/codemode/fetch"
import { Host } from "@opencode/codemode"

const idempotent = (init?: Readonly<Record<string, unknown>>) => {
  const fetch = CodeModeFetch.extension.globals.fetch
  if (!(fetch instanceof Host.Fn) || typeof fetch.idempotent !== "function")
    throw new Error("fetch is not an async host function with a per-call idempotency predicate")
  return fetch.idempotent(init === undefined ? ["https://example.com/"] : ["https://example.com/", init])
}

describe("fetch idempotency", () => {
  test("retries only a GET or HEAD", () => {
    expect(idempotent()).toBe(true)
    expect(idempotent({})).toBe(true)
    expect(idempotent({ method: "get" })).toBe(true)
    expect(idempotent({ method: "HEAD" })).toBe(true)
    expect(idempotent({ method: "post" })).toBe(false)
    expect(idempotent({ method: "DELETE" })).toBe(false)
  })

  test("does not retry a method that is not a string", () => {
    expect(idempotent({ method: 200 })).toBe(false)
    expect(idempotent({ method: null })).toBe(false)
    expect(idempotent({ method: {} })).toBe(false)
  })
})

import { describe, expect, test } from "bun:test"
import { headerProblems, requestHeaders } from "./headers"

describe("headerProblems", () => {
  test("accepts ordinary and proxy headers", () => {
    expect(
      headerProblems([
        { name: "X-Api-Key", value: "key" },
        { name: "CF-Access-Client-Id", value: "id" },
        { name: "authorization", value: "Bearer token" },
      ]),
    ).toEqual([undefined, undefined, undefined])
  })

  test("a blank row is not a problem, but a value without a name is", () => {
    expect(headerProblems([{ name: "", value: "" }])).toEqual([undefined])
    expect(headerProblems([{ name: "   ", value: "orphan" }])).toEqual(["name-missing"])
  })

  test("rejects names that are not HTTP tokens", () => {
    expect(headerProblems([{ name: "X Api Key", value: "key" }])).toEqual(["name-invalid"])
    expect(headerProblems([{ name: "X-Api-Key:", value: "key" }])).toEqual(["name-invalid"])
    expect(headerProblems([{ name: "X-Api-Key\r\nX-Evil", value: "key" }])).toEqual(["name-invalid"])
  })

  test("rejects the headers a browser refuses to send", () => {
    expect(headerProblems([{ name: "Cookie", value: "secret" }])).toEqual(["name-forbidden"])
    expect(headerProblems([{ name: "content-length", value: "1" }])).toEqual(["name-forbidden"])
    expect(headerProblems([{ name: "Proxy-Authorization", value: "secret" }])).toEqual(["name-forbidden"])
    expect(headerProblems([{ name: "Sec-Fetch-Site", value: "none" }])).toEqual(["name-forbidden"])
  })

  test("rejects control characters in values but allows HTAB and obs-text", () => {
    expect(headerProblems([{ name: "X-Api-Key", value: "a\nb" }])).toEqual(["value-invalid"])
    expect(headerProblems([{ name: "X-Api-Key", value: "a\u0000b" }])).toEqual(["value-invalid"])
    expect(headerProblems([{ name: "X-Api-Key", value: "a\tb" }])).toEqual([undefined])
    expect(headerProblems([{ name: "X-Api-Key", value: "café" }])).toEqual([undefined])
  })

  test("flags a later duplicate regardless of case", () => {
    expect(
      headerProblems([
        { name: "X-Api-Key", value: "first" },
        { name: "x-api-key", value: "second" },
      ]),
    ).toEqual([undefined, "duplicate"])
  })
})

describe("requestHeaders", () => {
  test("trims, drops unsendable rows, and keeps the last duplicate", () => {
    expect(
      requestHeaders([
        { name: " X-Api-Key ", value: " key " },
        { name: "Cookie", value: "secret" },
        { name: "", value: "orphan" },
        { name: "", value: "" },
        { name: "x-api-key", value: "last" },
      ]),
    ).toEqual([["x-api-key", "last"]])
  })
})

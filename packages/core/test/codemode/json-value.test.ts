import { describe, expect, test } from "bun:test"
import { CodeModeTool } from "@opencode/core/codemode/tool"

describe("CodeModeTool.jsonValue", () => {
  test("gives the value a JSON round trip gives", () => {
    const value = { a: [1, undefined, NaN], b: undefined, c: new Date(0), d: { e: "x", f: () => 1 } }
    expect(CodeModeTool.jsonValue(value)).toStrictEqual(JSON.parse(JSON.stringify(value)))
    expect(CodeModeTool.jsonValue(undefined)).toBeUndefined()
    expect(CodeModeTool.jsonValue(() => 1)).toBeUndefined()
    expect(CodeModeTool.jsonClone(undefined)).toBeNull()
  })

  test("is undefined for values JSON cannot hold", () => {
    const cyclic: Record<string, unknown> = {}
    cyclic.self = cyclic
    expect(CodeModeTool.jsonValue(cyclic)).toBeUndefined()
    expect(CodeModeTool.jsonValue({ n: 1n })).toBeUndefined()
  })

  test("keeps a large string as the same string", () => {
    const big = "x".repeat(1_000_000)
    const result = CodeModeTool.jsonValue({ parts: [big] }) as { parts: string[] }
    expect(result.parts[0]).toBe(big)
  })
})

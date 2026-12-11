import { describe, expect, test } from "bun:test"
import { Tool } from "../src/index.js"

describe("tool JSON conversion", () => {
  const shared = { nested: [1] }
  const keyed = {
    prefix: "key:",
    toJSON(key: string) {
      return this.prefix + key
    },
  }
  const cases: [string, unknown][] = [
    ["bare undefined", undefined],
    ["bare function", () => 1],
    ["bare symbol", Symbol()],
    ["non-finite numbers and negative zero", [NaN, Infinity, -Infinity, -0, 0, 1.5]],
    ["omitted properties", { a: undefined, b: () => 1, c: Symbol(), [Symbol()]: true, d: null }],
    ["holes and unsupported elements", [undefined, , () => 1, Symbol(), null]],
    ["dates and URLs", [new Date(0), new Date(NaN), new URL("https://example.org")]],
    ["binary data", [new Uint8Array([0, 255]), new Float32Array([NaN]), Buffer.from("hello")]],
    ["boxed primitives", [Object(false), Object("hi"), Object(-0), Object(Infinity), Object(Symbol())]],
    ["root toJSON", keyed],
    ["toJSON with a shadowed call", { toJSON: Object.assign(() => "ok", { call: null }) }],
    ["nested toJSON keys and receivers", { a: keyed, b: [keyed], c: Object.assign(() => 1, keyed) }],
    ["toJSON returning another object with toJSON", { toJSON: () => keyed }],
    ["toJSON returning undefined", [{ toJSON: () => undefined }, { a: { toJSON: () => undefined } }]],
    ["shared references", [shared, shared]],
    ["own data properties", { ["__proto__"]: { ok: true }, constructor: 42, toString: "x" }],
    ["null prototype", Object.assign(Object.create(null), { x: 1 })],
    ["inherited and hidden properties", Object.defineProperty(Object.create({ a: 1 }), "b", { value: 2 })],
  ]

  test.each(cases)("matches a JSON round trip: %s", (_, value) => {
    const text = JSON.stringify(value)
    expect(Tool.jsonValue(value)).toStrictEqual(text === undefined ? undefined : JSON.parse(text))
  })

  test("matches Bun's native JSON nesting limit", () => {
    const deep = JSON.parse("[".repeat(40_000) + "1" + "]".repeat(40_000))
    let result = Tool.jsonValue(deep)
    for (let i = 0; i < 40_000 && Array.isArray(result); i++) result = result[0]
    expect(result).toBe(1)
    expect(() => Tool.jsonValue([deep])).toThrow(RangeError)
  })

  test("uses Node's native nesting limit and errors", async () => {
    const module = new URL("../src/codemode/tool-json.ts", import.meta.url)
    const child = Bun.spawn([
      "node",
      "--experimental-strip-types",
      "--input-type=module",
      "-e",
      `
        import assert from "node:assert/strict"
        import { jsonValue } from ${JSON.stringify(module.href)}
        const deep = JSON.parse("[".repeat(40001) + "1" + "]".repeat(40001))
        function outcome(fn) {
          try {
            return JSON.stringify(fn())
          } catch (error) {
            return [error.name, error.message]
          }
        }
        for (const value of [deep, [deep, new Date(0)], 1n]) {
          assert.deepEqual(outcome(() => jsonValue(value)), outcome(() => JSON.parse(JSON.stringify(value))))
        }
      `,
    ])
    expect(await child.exited).toBe(0)
  })

  test("copies inherited array elements as own data properties, including in nested arrays", () => {
    const length = Array.prototype.length
    let result
    Object.defineProperty(Array.prototype, "1", { get: () => 17, configurable: true })
    try {
      result = Tool.jsonValue([[0, , 2], , 2])
    } finally {
      delete Array.prototype[1]
      Array.prototype.length = length
    }
    expect(result).toStrictEqual([[0, 17, 2], 17, 2])
  })

  test("copies each occurrence independently", () => {
    const result = Tool.jsonValue([shared, shared])
    if (!Array.isArray(result)) throw new Error("expected an array")
    expect(result[0].nested).not.toBe(shared.nested)
    expect(result[0].nested).not.toBe(result[1].nested)
  })

  test("reads each getter once, in traversal order", () => {
    const reads: string[] = []
    const value = {
      get a() {
        reads.push("a")
        return {
          get toJSON() {
            reads.push("toJSON")
            return () => 1
          },
        }
      },
      get b() {
        reads.push("b")
        return 2
      },
    }
    expect(Tool.jsonValue(value)).toEqual({ a: 1, b: 2 })
    expect(reads).toEqual(["a", "toJSON", "b"])
  })

  const cycle: unknown[] = []
  cycle.push({ cycle })
  test.each([1n, Object(1n), { nested: [1n] }, cycle, { toJSON: () => 1n }])(
    "rejects BigInts and cycles like JSON.stringify (case %#)",
    (value) => {
      expect(() => JSON.stringify(value)).toThrow(TypeError)
      expect(() => Tool.jsonValue(value)).toThrow(TypeError)
    },
  )
})

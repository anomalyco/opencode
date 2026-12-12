import { describe, expect, test } from "bun:test"
import { toJsonValue } from "../src/codemode/json-value.js"

const roundTrip = (value: unknown) => {
  const text = JSON.stringify(value)
  return text === undefined ? undefined : JSON.parse(text)
}

describe("toJsonValue", () => {
  test("matches a JSON text round trip", () => {
    const fn = () => 1
    const cases: unknown[] = [
      undefined,
      null,
      fn,
      Symbol("s"),
      -0,
      NaN,
      Infinity,
      1.5,
      "text",
      true,
      new Date(0),
      new Number(2),
      new String("boxed"),
      new Boolean(false),
      [undefined, fn, Symbol("s"), NaN, -0, "a", [1, { b: undefined }]],
      { a: undefined, b: fn, c: Symbol("s"), d: 1, e: { toJSON: (key: string) => `key:${key}` }, f: [new Date(1)] },
      JSON.parse('{"__proto__": {"x": 1}, "y": 2}'),
      new Map([[1, 2]]),
      new Uint8Array([1, 2]),
      Object.create({ inherited: 1 }, { own: { value: 2, enumerable: true }, hidden: { value: 3 } }),
      { [Symbol("k")]: 1, n: null },
    ]
    for (const value of cases) {
      const expected = roundTrip(value)
      const actual = toJsonValue(value)
      expect(actual).toStrictEqual(expected)
      expect(JSON.stringify(actual)).toBe(JSON.stringify(value))
    }
  })

  test("honors callable toJSON and reads its getter only once", () => {
    const fn = Object.assign(() => 1, { toJSON: (key: string) => key })
    let reads = 0
    const item = {
      get toJSON() {
        reads++
        return (key: string) => key
      },
    }
    expect(toJsonValue({ item, fn })).toEqual({ item: "item", fn: "fn" })
    expect(reads).toBe(1)
  })

  test("keeps shared references that are not cycles", () => {
    const shared = { a: 1 }
    expect(toJsonValue({ x: shared, y: [shared] })).toStrictEqual({ x: { a: 1 }, y: [{ a: 1 }] })
  })

  test("rejects cycles and BigInt like JSON.stringify", () => {
    const cyclic: Record<string, unknown> = {}
    cyclic.self = cyclic
    expect(() => toJsonValue(cyclic)).toThrow(TypeError)
    expect(() => toJsonValue({ n: 1n })).toThrow(TypeError)
  })

  test("reuses large strings instead of copying them through JSON text", () => {
    const big = "x".repeat(1_000_000)
    const result = toJsonValue({ parts: [big] }) as { parts: string[] }
    expect(result.parts[0]).toBe(big)
  })

  test("reuses large strings in a long list of entries", () => {
    const content = "x".repeat(100_000)
    const files = Array.from({ length: 1000 }, (_, i) => ({ path: `file${i}.txt`, content }))
    const result = toJsonValue({ files }) as { files: { path: string; content: string }[] }
    expect(result.files).toHaveLength(1000)
    expect(result.files[999]).toEqual({ path: "file999.txt", content })
    expect(result.files.every((file) => file.content === content)).toBe(true)
  })

  test("matches a JSON text round trip for deep nesting", () => {
    const deep = Array.from({ length: 200 }).reduce<unknown>((inner) => ({ inner, n: undefined }), { leaf: 1 })
    expect(toJsonValue(deep)).toStrictEqual(roundTrip(deep))
  })
})

import { describe, expect, test } from "bun:test"
import { encodeJson } from "../src/utils/json.js"

const thrown = (run: () => unknown) => {
  try {
    run()
  } catch (error) {
    return error
  }
  throw new Error("expected a throw")
}

describe("encodeJson", () => {
  test("serializes like JSON.stringify", () => {
    expect(encodeJson({ a: [1, "b", null], c: undefined })).toBe('{"a":[1,"b",null]}')
  })

  test("propagates native JSON.stringify errors unchanged", () => {
    const circular: Record<string, unknown> = {}
    circular.self = circular
    const values = [
      { n: 1n },
      circular,
      {
        toJSON() {
          throw new RangeError("boom")
        },
      },
    ]
    values.forEach((value) => {
      const expected = thrown(() => JSON.stringify(value))
      const actual = thrown(() => encodeJson(value))
      expect(actual).toBeInstanceOf(Error)
      expect(actual?.constructor).toBe(expected?.constructor)
      expect((actual as Error).message).toBe((expected as Error).message)
    })
  })

  test("rejects a top-level undefined with a TypeError", () => {
    expect(() => encodeJson(undefined)).toThrow(new TypeError("Expected a JSON-serializable value, got undefined"))
  })
})

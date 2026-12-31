import { describe, expect, test } from "bun:test"
import { encodeJson } from "../src/utils/json.js"

const errorFrom = (callback: () => unknown): unknown => {
  try {
    callback()
  } catch (error) {
    return error
  }
  throw new Error("Expected callback to throw")
}

describe("encodeJson", () => {
  test("reports undefined as unserializable", () => {
    const error = errorFrom(() => encodeJson(undefined))

    expect(error).toBeInstanceOf(TypeError)
    expect(String(error)).toBe("TypeError: Cannot serialize undefined as JSON")
  })

  test("preserves native JSON.stringify errors", () => {
    const circular: { self?: unknown } = {}
    circular.self = circular

    for (const value of [1n, circular]) {
      const error = errorFrom(() => encodeJson(value))
      expect(error).toBeInstanceOf(TypeError)
      expect(String(error)).toBe(String(errorFrom(() => JSON.stringify(value))))
    }

    const failure = new RangeError("toJSON failed")
    expect(
      errorFrom(() =>
        encodeJson({
          toJSON() {
            throw failure
          },
        }),
      ),
    ).toBe(failure)
  })
})

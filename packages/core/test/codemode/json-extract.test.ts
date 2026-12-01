import { describe, expect, test } from "bun:test"
import { extractJson } from "@opencode/core/codemode/json-extract"
import { Result } from "effect"

describe("extractJson", () => {
  test("parses raw JSON directly", () => {
    expect(extractJson('{"ok":true,"count":3}')).toEqual(Result.succeed({ ok: true, count: 3 }))
    expect(extractJson('  [1, "two", null]  ')).toEqual(Result.succeed([1, "two", null]))
    expect(extractJson("true")).toEqual(Result.succeed(true))
    expect(extractJson("42")).toEqual(Result.succeed(42))
    expect(extractJson('"plain"')).toEqual(Result.succeed("plain"))
  })

  test("extracts fenced json code blocks and prefers the last valid json block", () => {
    const single = 'Here is the result:\n```json\n{"bugs": ["a"]}\n```\nDone.'
    expect(extractJson(single)).toEqual(Result.succeed({ bugs: ["a"] }))

    const multiple = [
      "Draft:",
      "```json",
      '{"status": "draft"}',
      "```",
      "Final:",
      "```json",
      '{"status": "final"}',
      "```",
    ].join("\n")
    expect(extractJson(multiple)).toEqual(Result.succeed({ status: "final" }))
  })

  test("extracts bare fenced code blocks", () => {
    const bare = 'Result:\n```\n["x", "y"]\n```'
    expect(extractJson(bare)).toEqual(Result.succeed(["x", "y"]))

    const jsonPreferredOverBare = ["```json", '{"winner": "json"}', "```", "```", "not json notes", "```"].join("\n")
    expect(extractJson(jsonPreferredOverBare)).toEqual(Result.succeed({ winner: "json" }))
  })

  test("extracts outermost balanced object or array wrapped in prose", () => {
    expect(extractJson('Sure! Here you go: {"a": 1, "b": [2, 3]} Hope that helps.')).toEqual(
      Result.succeed({ a: 1, b: [2, 3] }),
    )
    expect(extractJson('The items are: [{"id": 1}, {"id": 2}] (sorted).')).toEqual(
      Result.succeed([{ id: 1 }, { id: 2 }]),
    )
    expect(extractJson('Use {placeholder} format. Final answer: {"ok": true}')).toEqual(Result.succeed({ ok: true }))
  })

  test("respects braces, brackets, escaped quotes and backslashes inside strings", () => {
    const payload = { msg: 'close } and ] and quote "here}"', path: "C:\\", nested: { x: [1, 2] } }
    const text = `Answer: ${JSON.stringify(payload)} end`
    expect(extractJson(text)).toEqual(Result.succeed(payload))
  })

  test("fails with a clear parse error without mutating broken JSON", () => {
    const empty = extractJson("   ")
    expect(Result.isFailure(empty)).toBe(true)

    const trailingComma = extractJson('{"a": 1,}')
    expect(Result.isFailure(trailingComma)).toBe(true)
    if (Result.isFailure(trailingComma)) expect(trailingComma.failure.length).toBeGreaterThan(0)

    const truncated = extractJson('Here: ```json\n{"a": [1, 2\n```')
    expect(Result.isFailure(truncated)).toBe(true)
    if (Result.isFailure(truncated)) expect(truncated.failure.length).toBeGreaterThan(0)

    const proseOnly = extractJson("No JSON in this reply at all.")
    expect(Result.isFailure(proseOnly)).toBe(true)
  })

  test("with balanced: false, accepts direct or fenced JSON but ignores prose-embedded spans", () => {
    expect(extractJson('{"ok": true}', { balanced: false })).toEqual(Result.succeed({ ok: true }))
    expect(extractJson('Done:\n```json\n["a"]\n```', { balanced: false })).toEqual(Result.succeed(["a"]))
    expect(Result.isFailure(extractJson("Checked [1, 2, 3] and found two issues.", { balanced: false }))).toBe(true)
  })
})

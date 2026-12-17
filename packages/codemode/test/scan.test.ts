import { describe, expect, test } from "bun:test"
import { Effect, Result } from "effect"
import { CodeMode } from "../src/index.js"

describe("CodeMode.scanTools", () => {
  test("extracts dotted, bracketed and nested static tool calls in first-seen order", () => {
    const scanned = CodeMode.scanTools(`
      const chapters = await tools["hex-meetings"].get_chapters({ meeting_id: "m1" })
      const thread = await tools.slack.read_thread({ ts: await tools.slack.latest_ts({}) })
      await tools.slack.read_thread({ ts: "again" })
      const ignored = { tools: 1 }.tools
      return { wake: true, state: chapters }
    `)
    expect(Result.isSuccess(scanned)).toBe(true)
    if (Result.isSuccess(scanned)) {
      expect(scanned.success).toEqual(["hex-meetings.get_chapters", "slack.read_thread", "slack.latest_ts"])
    }
  })

  test("reads programs with type annotations", () => {
    const scanned = CodeMode.scanTools(
      `const read = (path: string) => tools.files.read({ path })\nreturn read("a" as string)`,
    )
    expect(Result.isSuccess(scanned) && scanned.success).toEqual(["files.read"])
  })

  test("ignores shadowed local tools bindings", () => {
    const scanned = CodeMode.scanTools(`
      function helper(tools) {
        return tools[dynamicKey]()
      }
      {
        const tools = { any: () => 1 }
        tools.any()
      }
      return helper({ [dynamicKey]: () => ({ wake: false }) })
    `)
    expect(scanned).toEqual(Result.succeed([]))
  })

  test("ignores tools shadowed by a block-scoped loop variable", () => {
    for (const code of [
      "for (const tools of [[]]) tools[dynamicKey]()\nreturn []",
      "for (const tools in {}) tools[dynamicKey]()\nreturn []",
      "for (let tools = 0; tools < 1; tools += 1) { tools[dynamicKey]() }\nreturn []",
    ]) {
      expect(CodeMode.scanTools(code)).toEqual(Result.succeed([]))
    }
  })

  test("rejects empty code, syntax errors, dynamic bracket access, and aliasing tools", () => {
    expect(Result.isFailure(CodeMode.scanTools("   "))).toBe(true)
    expect(Result.isFailure(CodeMode.scanTools("const x = {"))).toBe(true)
    expect(Result.isFailure(CodeMode.scanTools("return await tools.slack[name]({})"))).toBe(true)
    expect(Result.isFailure(CodeMode.scanTools("const s = tools.slack; return await s.read_thread({})"))).toBe(true)
    expect(Result.isFailure(CodeMode.scanTools("return Object.keys(tools)"))).toBe(true)
  })

  test("rejects loading tools as a module, which would hide the calls from the scan", () => {
    for (const code of [
      'import t from "tools"\nawait t.slack.post({})',
      'const t = require("tools"); await t.slack.post({})',
      'const t = require("node:tools"); await t.slack.post({})',
      'const t = await import("tools"); await t.slack.post({})',
      "const t = require(name); await t.slack.post({})",
    ]) {
      expect(Result.isFailure(CodeMode.scanTools(code))).toBe(true)
    }
    expect(CodeMode.scanTools('const fs = require("fs"); return await tools.slack.read_thread({})')).toEqual(
      Result.succeed(["slack.read_thread"]),
    )
  })

  test("binds outer globals that programs can read or shadow while keeping line numbers", async () => {
    const read = await Effect.runPromise(
      CodeMode.execute({
        code: "return { prev: state.count, runs, same: input.state.count }",
        bindings: { state: { count: 4 }, runs: 2, input: { state: { count: 4 } } },
      }),
    )
    expect(read).toMatchObject({ ok: true, value: { prev: 4, runs: 2, same: 4 } })

    const shadowed = await Effect.runPromise(
      CodeMode.execute({
        code: "const state = 9\nreturn { wake: true, state }",
        bindings: { state: { count: 4 } },
      }),
    )
    expect(shadowed).toMatchObject({ ok: true, value: { wake: true, state: 9 } })
  })
})

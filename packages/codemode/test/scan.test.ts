import { describe, expect, test } from "bun:test"
import { Effect, Result } from "effect"
import { parseProgram } from "psychoscript/effect"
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

  test("ignores tools shadowed inside a switch or a class static block", () => {
    for (const code of [
      "switch (1) { case 1: const tools = { a: { b() {} } }; tools.a.b() }\nreturn []",
      "switch (1) { case 0: let tools = { a: { b() {} } }; break; default: tools.a.b() }\nreturn []",
      "class C { static { const tools = { a: { b() {} } }; tools.a.b() } }\nreturn []",
      "class C { static { if (true) { var tools = { a: { b() {} } } } tools.a.b() } }\nreturn []",
    ]) {
      expect(CodeMode.scanTools(code)).toEqual(Result.succeed([]))
    }
    expect(
      CodeMode.scanTools(
        "switch (1) { case 1: { const tools = 1 } await tools.slack.post({}) }\nclass C { static { var tools = 1 } }\nreturn await tools.files.read({})",
      ),
    ).toEqual(Result.succeed(["slack.post", "files.read"]))
    expect(CodeMode.scanTools("switch (await tools.files.delete({})) { case 1: const tools = 1 }\nreturn 1")).toEqual(
      Result.succeed(["files.delete"]),
    )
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

describe("CodeMode.scanProgram", () => {
  const scanFile = (code: string) => {
    const parsed = parseProgram(code, { typescript: true })
    if (!parsed.ok) throw new Error(parsed.error.message)
    const scanned = CodeMode.scanProgram(parsed.program, ["file"], ["slice"])
    if (Result.isFailure(scanned)) throw new Error(scanned.failure.message)
    return (scanned.success.globals.get("file") ?? []).map((use) => ({
      member: use.member,
      resultMembers: [...use.resultMembers],
    }))
  }

  test("tracks result members on direct calls to a global and ignores shadowed bindings", () => {
    expect(scanFile('await file("a").text()')).toEqual([{ member: undefined, resultMembers: ["text"] }])
    expect(scanFile('await file("a").slice(0, 5).bytes()')).toEqual([{ member: undefined, resultMembers: ["bytes"] }])
    expect(scanFile('const f = file("a"); await f.delete()')).toEqual([
      { member: undefined, resultMembers: ["delete"] },
    ])
    expect(scanFile('const f = file("a"); return f')).toEqual([{ member: undefined, resultMembers: [undefined] }])
    expect(scanFile("const fn = file; return fn")).toEqual([{ member: undefined, resultMembers: [undefined] }])
    expect(scanFile('await file.call(null, "a").text()')).toEqual([{ member: "call", resultMembers: ["text"] }])
    expect(scanFile('const file = { text: () => "hi" }; return file.text()')).toEqual([])
  })
})

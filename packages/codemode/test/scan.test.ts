import { describe, expect, test } from "bun:test"
import { Effect, Result, Schema } from "effect"
import { CodeMode, Extension, Tool } from "../src/index.js"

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

describe("Runtime.preflight", () => {
  const echo = Tool.make({
    description: "Echo",
    input: Schema.Struct({ text: Schema.optional(Schema.String) }),
    output: Schema.String,
    execute: ({ text }) => Effect.succeed(text ?? "ok"),
  })
  const extra = Extension.make({
    name: "extra",
    modules: { extra: "Extra" },
    globals: { Extra: { value: 1 } },
  })
  const runtime = CodeMode.make({
    tools: { shop: { show: echo, list: echo } },
    unlisted: (path) => (path === "hidden" ? { tool: echo } : undefined),
    extensions: [extra],
  })

  test("flags undeclared reads and writes with location and declaration hint", () => {
    expect(runtime.preflight("const x = await tools.shop.show({})\npages = x")).toEqual({
      kind: "ExecutionFailure",
      message: "ReferenceError: Unknown identifier 'pages'.\n    at <program>:2:1",
      location: { line: 2, column: 1 },
      suggestions: ["Declare 'pages' with const or let first (e.g. const pages = ...)."],
    })
    expect(runtime.preflight("return process.cwd()")).toEqual({
      kind: "ExecutionFailure",
      message: "ReferenceError: Unknown identifier 'process'.\n    at <program>:1:8",
      location: { line: 1, column: 8 },
    })
    expect(runtime.preflight("for (x of [1]) {}")?.message).toContain("Unknown identifier 'x'")
    expect(runtime.preflight("x++")?.message).toContain("Unknown identifier 'x'")
    expect(runtime.preflight("x &&= 1")?.message).toContain("Unknown identifier 'x'")
    expect(runtime.preflight("({ a, ...rest } = {})")?.message).toContain("Unknown identifier 'a'")
    expect(runtime.preflight("let a; ({ a, ...rest } = {})")?.suggestions).toEqual([
      "Declare 'rest' with const or let first (e.g. const rest = ...).",
    ])
    expect(runtime.preflight("return { missing }")?.message).toContain("Unknown identifier 'missing'")
    expect(runtime.preflight("const { [key]: local } = {}")?.message).toContain("Unknown identifier 'key'")
    expect(runtime.preflight("return `${nope}`")?.message).toContain("Unknown identifier 'nope'")
    expect(runtime.preflight("const f = () => arguments")?.message).toContain("Unknown identifier 'arguments'")
    expect(runtime.preflight("function f(a = b) { const b = 1; return a }")?.message).toContain(
      "Unknown identifier 'b'",
    )
    expect(runtime.preflight("switch (x) { case 1: const x = 2 }")?.message).toContain("Unknown identifier 'x'")
    expect(runtime.preflight("return globalThis")?.message).toContain("Unknown identifier 'globalThis'")
    expect(runtime.preflight("return Extra", undefined, { extensions: [] })?.message).toContain(
      "Unknown identifier 'Extra'",
    )
  })

  test("allows valid scopes, non-reference positions, bindings, extensions, and TypeScript types", () => {
    const code = `
      type Item = { value: MissingType }
      interface Box extends OtherMissing { item: Item }
      class Base {
        field = 1
        static count = 0
        static { var hidden = 1; Base.count = hidden }
        method() { return this.field }
      }
      Base = class Inner extends Base {
        self() { return Inner }
      }
      const rec = function fn(n: number): number { return n <= 1 ? 1 : fn(n - 1) }
      const shadowParam = function fn(fn: number) { fn = 2; return fn }
      const shadowVar = function fn() { var fn = 2; fn = 3; return fn }
      function withArgs() {
        const read = () => arguments[0]
        return read()
      }
      function reassignable() { reassignable = () => 1 }
      const { missingKey: local, ...rest } = { missingKey: 1, other: 2 }
      outer: for (let i = 0; i < 1; i++) {
        if (i === 0) break outer
      }
      if (true) { var hoisted = 3 }
      switch (1) { case 1: const s = 1; break; default: void s }
      try { throw new Error("x") } catch ({ message }) { void message }
      return { rec, shadowParam, shadowVar, withArgs, local, rest, hoisted, sessionID, Extra }
    `
    expect(runtime.preflight(code, { sessionID: "ses_1" })).toBeUndefined()
    const compiled = CodeMode.compile(code)
    expect(compiled.ok).toBe(true)
    if (compiled.ok) expect(runtime.preflight(compiled.value, { sessionID: "ses_1" })).toBeUndefined()
  })

  test("flags constant reassignment across local, host, per-call, and REPL session bindings", async () => {
    expect(runtime.preflight("const x = 1; x = 2")).toEqual({
      kind: "ExecutionFailure",
      message: "TypeError: Cannot assign to constant 'x'.\n    at <program>:1:14",
      location: { line: 1, column: 14 },
    })
    expect(runtime.preflight("const x = 1; x++")?.message).toContain("Cannot assign to constant 'x'")
    expect(runtime.preflight("for (const x of [1]) { x = 2 }")?.message).toContain("Cannot assign to constant 'x'")
    expect(runtime.preflight("const a = 1; ({ a } = { a: 2 })")?.message).toContain("Cannot assign to constant 'a'")
    expect(runtime.preflight("const rest = {}; ({ ...rest } = {})")?.message).toContain(
      "Cannot assign to constant 'rest'",
    )
    expect(runtime.preflight("class A { m() { A = 1 } }")?.message).toContain("Cannot assign to constant 'A'")
    expect(runtime.preflight("const X = class I { m() { I = 1 } }")?.message).toContain("Cannot assign to constant 'I'")
    expect(runtime.preflight("const f = function g() { g = 1 }")?.message).toContain("Cannot assign to constant 'g'")
    expect(runtime.preflight("Math = 1")?.message).toContain("Cannot assign to constant 'Math'")
    expect(runtime.preflight("sessionID = 'x'", { sessionID: "s" })?.message).toContain(
      "Cannot assign to constant 'sessionID'",
    )
    // Mutating a property or short-circuiting logical assignment does not necessarily write the binding.
    expect(runtime.preflight("const obj = { a: 1 }; obj.a = 2; [obj.a] = [3]")).toBeUndefined()
    expect(runtime.preflight("const x = null; x &&= 1; const y = 1; y ||= 2; y ??= 3")).toBeUndefined()

    const session = runtime.experimental.session()
    await Effect.runPromise(session.eval("const c = 1; let l = 2; let inputs = 3"))
    const sessionBindings = session.bindings()
    expect(runtime.preflight("c = 2", undefined, { sessionBindings })).toEqual({
      kind: "ExecutionFailure",
      message: "TypeError: Cannot assign to constant 'c'.\n    at <program>:1:1",
      location: { line: 1, column: 1 },
      suggestions: ["Redeclare 'c' at the top level (e.g. const c = ...) or declare it with let."],
    })
    expect(runtime.preflight("const c = 2; return c", undefined, { sessionBindings })).toBeUndefined()
    expect(runtime.preflight("let c = 2; c = 3; return c", undefined, { sessionBindings })).toBeUndefined()
    expect(runtime.preflight("{ let c = 2; c = 3 } return c", undefined, { sessionBindings })).toBeUndefined()
    expect(runtime.preflight("l = 3; return l", undefined, { sessionBindings })).toBeUndefined()
    // Per-call bindings shadow a mutable session binding as read-only.
    expect(runtime.preflight("inputs = 4", { inputs: { a: "1" } }, { sessionBindings })?.message).toContain(
      "Cannot assign to constant 'inputs'",
    )
    expect(runtime.preflight("globalThis = {}", undefined, { sessionBindings })).toEqual({
      kind: "ExecutionFailure",
      message: "TypeError: Cannot assign to constant 'globalThis'.\n    at <program>:1:1",
      location: { line: 1, column: 1 },
    })
  })

  test("skips typeof-probed names, caught try blocks, touched globalThis, missing imports, and parse errors", async () => {
    expect(runtime.preflight("return typeof nope")).toBeUndefined()
    expect(runtime.preflight("const has = typeof nope !== 'undefined'; if (has) return nope")).toBeUndefined()
    expect(runtime.preflight("try { return nope } catch { return 1 }")).toBeUndefined()
    expect(runtime.preflight("try { const x = 1; x = 2 } catch {}")).toBeUndefined()
    expect(runtime.preflight("try { return nope } finally {}")?.message).toContain("Unknown identifier 'nope'")
    expect(runtime.preflight("try { return 1 } catch (e) { return nope }")?.message).toContain(
      "Unknown identifier 'nope'",
    )
    // Helper functions may be called inside a try/catch, .catch, or Promise.allSettled; skip their bodies when present.
    expect(runtime.preflight("function f() { return nope }\ntry { return f() } catch { return 1 }")).toBeUndefined()
    expect(runtime.preflight("const f = async () => nope\nreturn await f().catch(() => 1)")).toBeUndefined()
    expect(runtime.preflight("return await Promise.allSettled([1].map(async () => nope))")).toBeUndefined()
    expect(runtime.preflight("function f() { const x = 1; x = 2 }\ntry { f() } catch {}")).toBeUndefined()
    expect(runtime.preflight("function f() { return nope }\nreturn f()")?.message).toContain(
      "Unknown identifier 'nope'",
    )
    expect(
      runtime.preflight("const r = await Promise.allSettled([tools.shop.show({})])\npages = r")?.message,
    ).toContain("Unknown identifier 'pages'")
    expect(runtime.preflight("delete nope")).toBeUndefined()
    expect(runtime.preflight("   ")).toBeUndefined()
    expect(runtime.preflight("const x = {")).toBeUndefined()

    // Missing hoisted imports defer to the runtime's own import error; provided imports still check the body.
    expect(
      runtime.preflight('import { value } from "extra"\nreturn Extra', undefined, { extensions: [] }),
    ).toBeUndefined()
    expect(runtime.preflight('import { value } from "extra"\nreturn nope')?.message).toContain(
      "Unknown identifier 'nope'",
    )
    expect(runtime.preflight('import { URL } from "node:url"\nreturn nope')?.message).toContain(
      "Unknown identifier 'nope'",
    )

    // REPL globalThis: untouched still flags unknown names; touching it in this or a prior cell disables only that check.
    const session = runtime.experimental.session()
    expect(runtime.preflight("return nope", undefined, { sessionBindings: session.bindings() })?.message).toContain(
      "Unknown identifier 'nope'",
    )
    expect(
      runtime.preflight("globalThis.gx = 1; return gx", undefined, { sessionBindings: session.bindings() }),
    ).toBeUndefined()
    expect(
      runtime.preflight("globalThis.gx = 1; const c = 1; c = 2", undefined, { sessionBindings: session.bindings() })
        ?.message,
    ).toContain("Cannot assign to constant 'c'")
    await Effect.runPromise(session.eval("const g = globalThis"))
    expect(runtime.preflight("g.gx = 1; return gx", undefined, { sessionBindings: session.bindings() })).toBeUndefined()
    expect(
      runtime.preflight("return await tools.shop.nope({})", undefined, { sessionBindings: session.bindings() })?.kind,
    ).toBe("UnknownTool")

    expect(runtime.preflight("return nope", undefined, { allowUnknownIdentifiers: true })).toBeUndefined()
    expect(runtime.preflight("const c = 1; c = 2", undefined, { allowUnknownIdentifiers: true })?.message).toContain(
      "Cannot assign to constant 'c'",
    )
  })

  test("flags unhandled calls to unknown static tools and skips handled, dynamic, or unlisted ones", () => {
    expect(runtime.preflight("return await tools.shop.shows({})")).toEqual({
      kind: "UnknownTool",
      message: "Error: Unknown tool 'shop.shows'. Did you mean tools.shop.show?\n    at <program>:1:14",
      location: { line: 1, column: 14 },
      suggestions: ["Use search to find available tools."],
    })
    expect(runtime.preflight("return tools.shop.nope({})")?.kind).toBe("UnknownTool")
    expect(runtime.preflight("tools.shop.nope({})")?.kind).toBe("UnknownTool")
    expect(runtime.preflight("await tools.shop.nope?.({})")?.kind).toBe("UnknownTool")
    expect(runtime.preflight("return await tools.shop({})")?.message).toContain("is not callable, it is a namespace")
    expect(runtime.preflight("return await tools.shop.nope({}).then((x) => x)")?.kind).toBe("UnknownTool")
    expect(runtime.preflight("return await tools.shop.nope({}).finally(() => {})")?.kind).toBe("UnknownTool")
    expect(runtime.preflight("return await Promise.all([tools.shop.show({}), tools.shop.nope({})])")?.kind).toBe(
      "UnknownTool",
    )

    expect(runtime.preflight("return await tools.shop.show({})")).toBeUndefined()
    expect(runtime.preflight('return await tools.search("shop")')).toBeUndefined()
    expect(runtime.preflight("return await tools.hidden({})")).toBeUndefined()
    expect(runtime.preflight("const k = 'show'; return await tools.shop[k]({})")).toBeUndefined()
    expect(runtime.preflight("const s = tools.shop; return [Object.keys(tools), typeof s.nope]")).toBeUndefined()
    expect(runtime.preflight("const tools = { nope: () => 1 }; return tools.nope()")).toBeUndefined()
    expect(runtime.preflight("try { await tools.shop.nope({}) } catch {}")).toBeUndefined()
    expect(runtime.preflight("return await tools.shop.nope({}).catch((e) => e.message)")).toBeUndefined()
    expect(runtime.preflight("return await tools.shop.nope({}).then((x) => x).catch((e) => e.message)")).toBeUndefined()
    expect(runtime.preflight("return await tools.shop.nope({}).then((x) => x, () => null)")).toBeUndefined()
    expect(runtime.preflight("const p = tools.shop.nope({}); return await p.catch((e) => e.message)")).toBeUndefined()
    expect(runtime.preflight("tools.shop.nope({}); return 1")).toBeUndefined()
    expect(runtime.preflight("return await Promise.all([tools.shop.nope({})]).catch(() => [])")).toBeUndefined()
    expect(runtime.preflight("return await Promise.any([tools.shop.nope({}), Promise.resolve(1)])")).toBeUndefined()
    expect(
      runtime.preflight("return await Promise.allSettled([tools.shop.show({}), tools.shop.nope({})])"),
    ).toBeUndefined()
    expect(runtime.preflight("return await Promise.allSettled([1].map(() => tools.shop.nope({})))")).toBeUndefined()
    expect(
      runtime.preflight("const load = () => tools.shop.nope({}); return await load().catch((e) => e.message)"),
    ).toBeUndefined()
    expect(
      runtime.preflight(
        "async function load() { return await tools.shop.nope({}) }\ntry { return await load() } catch {}",
      ),
    ).toBeUndefined()
    // An undeclared identifier inside a Promise.allSettled argument still throws synchronously.
    expect(runtime.preflight("return await Promise.allSettled([tools.shop.show({ text: nope })])")?.message).toContain(
      "Unknown identifier 'nope'",
    )
  })
})

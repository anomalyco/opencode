import { describe, expect, test } from "bun:test"
import { CodeMode, Extension, Host } from "@opencode/codemode"
import { ProposeMacro } from "@opencode/core/codemode/propose-macro"
import { CodeModeSh } from "@opencode/core/codemode/sh"
import { ShellSelect } from "@opencode/core/shell/select"
import { Effect, Result } from "effect"

const expand = (code: string) => Result.getOrThrow(ProposeMacro.expand(code, { enabled: true }))
const failure = (code: string, enabled = true) => {
  const result = ProposeMacro.expand(code, { enabled })
  if (Result.isSuccess(result)) throw new Error(`Expected a diagnostic for: ${code}`)
  return result.failure
}
// A propose call around one block body, on a line of its own.
const block = (body: string) => `const secret = 1\nawait propose({}, async (data) => { ${body} })`

describe("module rules", () => {
  test.each([
    ["return __propose", 8],
    ["return __scoped['x'].shell({})", 8],
    ["return \\u005f_propose", 8],
    ["return _\\u{5f}scoped", 8],
    ["const __propose_p = 1", 7],
    ["const { a: __scoped } = {}", 12],
    ["const f = (__propose_t) => 1", 12],
    ["function __propose() {}", 10],
    ["class __proposeX {}", 7],
    ["try {} catch (__propose) {}", 15],
    ["__propose: for (;;) { break }", 1],
    ["return { __propose: 1 }", 10],
    ["return ({}).__propose", 13],
    ["import { __propose } from 'bun'", 10],
    ["import * as __scoped from 'bun'", 13],
    ["await propose({ a: __propose }, (d) => 1)", 20],
  ])("R1 rejects the reserved name in %s", (code, column) => {
    expect(failure(code)).toMatchObject({
      kind: "UnsupportedSyntax",
      message: expect.stringContaining("are reserved"),
      location: { line: 1, column },
    })
  })

  test("R1 leaves erased types, strings and similar names alone", () => {
    const code = "type __propose = string; const _propose: __propose = '__propose'; return { _propose, propose_: 1 }"
    expect(expand(code)).toEqual({ code, blocks: [] })
  })

  test.each([
    "import * as p from '__propose'",
    "import 'node:__propose'",
    "return await import('__scoped')",
    "return await import('node:__propose')",
    "return require('__propose')",
    "return require('node:__scoped')",
    "return require('\\u005f_propose')",
    "return require?.('__propose')",
  ])("R2 rejects the reserved module in %s", (code) => {
    expect(failure(code).message).toContain("is reserved")
  })

  test.each([
    "return await import('__pro' + 'pose')",
    "return await import(`__propose`)",
    "const name = 'fs'; return await import(name)",
    "return require('__pro' + 'pose')",
    "return require(...['__propose'])",
    "return require()",
  ])("R2 rejects the computed module in %s", (code) => {
    expect(failure(code).message).toContain("plain string literal")
  })

  test.each([
    "const r = require; return r('__pro' + 'pose')",
    "return [require]",
    "return { require }",
    "return require.call(null, 'fs')",
    "return new require('fs')",
    "return require`fs`",
    "let r; r = require",
  ])("R2 rejects the escaping require in %s", (code) => {
    expect(failure(code).message).toContain("'require' can only be called directly")
  })

  test("R2 allows literal modules", () => {
    const code = "import { join } from 'path'; const fs = require('node:fs'); return [join, fs, await import('bun')]"
    expect(expand(code).code).toBe(code)
  })

  test.each([
    "const propose = 1",
    "const { propose } = {}",
    "const { a: [propose = 1] } = {}",
    "const f = (propose) => 1",
    "const f = (...propose) => 1",
    "function propose() {}",
    "const f = function propose() {}",
    "class propose {}",
    "import propose from 'fs'",
    "import { x as propose } from 'fs'",
    "for (const propose of []) {}",
    "if (true) { var propose }",
    "try {} catch (propose) {}",
    "switch (1) { case 1: let propose }",
  ])("R3 rejects the binding in %s", (code) => {
    expect(failure(code).message).toContain("'propose' is reserved")
  })

  test.each([
    "const p = propose; return p",
    "return [propose]",
    "return { propose }",
    "return propose.call(null, {}, (d) => 1)",
    "return new propose({}, (d) => 1)",
    "return propose`x`",
    "return typeof propose",
    "propose = 1",
  ])("R3 rejects the reference in %s", (code) => {
    expect(failure(code).message).toContain("can only be called directly")
  })

  test.each([
    "return propose()",
    "return propose({})",
    "return propose({}, (d) => 1, 2)",
    "return propose(...[{}, 1])",
    "return propose({}, ...[1])",
    "return propose?.({}, (d) => 1)",
  ])("R3 rejects the call shape in %s", (code) => {
    expect(failure(code).message).toContain("exactly a spec and a block")
  })

  test("R3 allows propose as a property name", () => {
    const code = "const o = { propose: 1 }; return o.propose"
    expect(expand(code).code).toBe(code)
  })

  test("reports syntax errors as the compiler does", () => {
    expect(failure("const = 1").kind).toBe("ParseError")
    expect(failure("").kind).toBe("ParseError")
  })

  test("reports the first failure in source order", () => {
    expect(failure("const r = require\nconst propose = 1\nr()").location).toEqual({ line: 2, column: 7 })
    expect(failure(block("one; two")).message).toContain("'one'")
  })
})

describe("flag off", () => {
  test("turns a propose call into a diagnostic", () => {
    expect(failure("const a = 1\nreturn await propose({}, async (d) => 1)", false)).toMatchObject({
      kind: "UnsupportedSyntax",
      message: expect.stringContaining("not enabled"),
      location: { line: 2, column: 14 },
    })
    expect(failure("propose()", false).message).toContain("not enabled")
  })

  test("leaves every other program alone", () => {
    const code = "const r = require; const propose = (a) => a; return propose(r)"
    expect(Result.getOrThrow(ProposeMacro.expand(code, { enabled: false }))).toEqual({ code, blocks: [] })
  })
})

describe("block rules", () => {
  test.each(["run", "'tools.shell({})'", "async function (data) {}", "wrap((data) => 1)", "ok ? (d) => 1 : (d) => 2"])(
    "B1 rejects %s as the block",
    (argument) => {
      expect(failure(`await propose({}, ${argument})`).message).toContain("must be an arrow function")
    },
  )

  test.each(["() => 1", "(a, b) => 1"])("B2 rejects the parameter count of %s", (argument) => {
    expect(failure(`await propose({}, ${argument})`).message).toContain("exactly one parameter")
  })

  test.each([
    "(d = 1) => 1",
    "(...d) => 1",
    "({ a = 1 }) => 1",
    "({ a: { b: [c = 1] } }) => 1",
    "({ a, ...rest }) => 1",
    "([a, ...rest]) => 1",
    "([, [a = 1]]) => 1",
  ])("B2 rejects the default or rest in %s", (argument) => {
    expect(failure(`await propose({}, ${argument})`).message).toContain("default values or a rest element")
  })

  test.each([
    ["({ [secret]: x }) => { let secret }", "secret"],
    ["(data) => ((d, x = secret) => { let secret; return x })(1)", "secret"],
    ["(data) => { function f({ a = secret }) { var secret; return a } }", "secret"],
    ["(data) => { const f = ({ [secret]: x }) => { let secret } }", "secret"],
  ])("B2 resolves parameter expressions outside the body in %s", (argument, name) => {
    expect(failure(`const secret = 1; await propose({}, ${argument})`).message).toContain(`cannot use '${name}'`)
  })

  test("B2 accepts destructuring, and defaults on inner functions that stay inside", () => {
    expect(expand("await propose({}, async ({ title, list: [first] }) => title + first)").blocks).toHaveLength(1)
    expect(expand(block("const f = (a, b = a + data.x) => b; return f(1)")).blocks).toHaveLength(1)
  })

  test.each([
    "secret",
    "fetch",
    "Bun",
    "agent",
    "llm",
    "search",
    "inputs",
    "sessionID",
    "globalThis",
    "eval",
    "Function",
    "require",
    "hasOwnProperty",
    "constructor",
  ])("B3 rejects %s", (name) => {
    expect(failure(block(`return ${name}`))).toMatchObject({
      kind: "UnsupportedSyntax",
      message: expect.stringContaining(`cannot use '${name}'`),
      location: { line: 2, column: 44 },
    })
  })

  test.each([
    "secret = 2",
    "secret++",
    "({ a: secret } = data)",
    "[secret] = data",
    "for (secret of data) {}",
    "for (secret in data) {}",
    "return { secret }",
    "return { [secret]: 1 }",
    "return data[secret]",
    "return typeof secret",
    "return sh`${secret}`",
    "return tools.shell({ command: secret })",
    "return tools.shell(...secret)",
    "return () => () => secret",
    "class A extends secret {}",
    "class A { [secret]() {} }",
    "class A { x = secret }",
    "class A { static { var secret } y = secret }",
    "{ let secret } return secret",
    "{ function secret() {} } return secret",
    "for (const secret of data) {} return secret",
    "try {} catch (secret) {} return secret",
    "switch (secret) { case 1: let secret }",
    "const f = function secret() {}; return secret",
    "secret: for (;;) { return secret }",
    "const { a = secret } = data",
  ])("B3 rejects the capture in %s", (body) => {
    expect(failure(block(body)).message).toContain("cannot use 'secret'")
  })

  test.each([
    "const secret = data.a; return secret",
    "return later(); function later() { return 1 }",
    "if (data) { var secret = 1 } return secret",
    "for (let secret = 0; secret < 1; secret++) secret",
    "for (const [k, v] of Object.entries(data)) console.log(k, v)",
    "try {} catch ({ message }) { return message }",
    "switch (data.a) { case 1: { let secret = 1; return secret } default: return 2 }",
    "const f = function self() { return [self, arguments] }; return f",
    "class A { static { var secret = 1; secret } secret = 2; get() { return this.secret + A.name } }",
    "secret: for (;;) { break secret }",
    "return { secret: data.secret, m() { return new.target } }",
    "return [undefined, NaN, Math.max(1), JSON.stringify(data), new URL(data.u), new TextEncoder(), structuredClone(data)]",
    "throw new RangeError(String(new Date()))",
  ])("B3 accepts %s", (body) => {
    expect(expand(block(body)).blocks).toHaveLength(1)
  })

  test("B3 rejects an outer variable that has the name of a built-in or of sh", () => {
    expect(failure("const URL = 'x'; await propose({}, (d) => URL)").message).toContain("'URL' from outside")
    expect(failure("{ const sh = String.raw; await propose({}, (d) => sh`x`) }").message).toContain("'sh' from outside")
    expect(failure("function f(tools) { return propose({}, (d) => tools.a()) }").message).toContain("'tools' from")
    expect(failure("function f() { return propose({}, (d) => arguments[0]) }").message).toContain("'arguments' from")
    expect(expand("{ const URL = 'x' } await propose({}, (d) => new URL(d))").blocks).toHaveLength(1)
  })

  test.each([
    ["const o = { leak() {}, go() { return propose({}, async (d) => this.leak()) } }", "this"],
    ["const o = { go() { return propose({}, (d) => () => { return [this] }) } }", "this"],
    ["const o = { go() { return propose({}, ({ [this.key]: x }) => x) } }", "this"],
    ["function f() { return propose({}, (d) => this) }", "this"],
    ["class A { x = propose({}, (d) => this) }", "this"],
    ["class A { static { propose({}, (d) => this) } }", "this"],
    ["return propose({}, (d) => this)", "this"],
    ["class A extends Object { go() { return propose({}, async (d) => super.leak()) } }", "super"],
    ["class A extends Object { constructor() { propose({}, (d) => super()) } }", "super"],
    ["const o = { go() { return propose({}, (d) => super.leak()) } }", "super"],
    ["class A { constructor() { propose({}, async (d) => new.target) } }", "new.target"],
    ["function f() { return propose({}, (d) => () => new.target.leak) }", "new.target"],
    ["function f() { return propose({}, (d) => class { [this.key] = 1 }) }", "this"],
    ["function f() { return propose({}, (d) => class { [this.key]() {} }) }", "this"],
    ["function f() { return propose({}, (d) => class extends this.Base {}) }", "this"],
    ["return propose({}, async (d) => import.meta)", "import.meta"],
    ["return propose({}, (d) => function () { return import.meta.url })", "import.meta"],
  ])("B3 rejects the receiver captured in %s", (code, name) => {
    expect(failure(code)).toMatchObject({
      kind: "UnsupportedSyntax",
      message: expect.stringContaining(`cannot use '${name}' from outside`),
      location: { line: 1 },
    })
  })

  test.each([
    "return { a: 1, go() { return this.a } }.go()",
    "return { a: 1, go() { return (() => this.a)() } }.go()",
    "return function (x = this) { return [x, this, new.target] }",
    "class A { a = this; static { this.b = 1 } get c() { return this.a } }",
    "class A { constructor() { this.t = new.target } } class B extends A { constructor() { super(); super.go() } }",
    "class A extends Object { x = super.toString() }",
  ])("B3 accepts the block's own receiver in %s", (body) => {
    expect(expand(block(body)).blocks).toHaveLength(1)
  })

  test("a method may use this around a block", () => {
    expect(expand("const o = { go() { return propose({ data: this.data }, (d) => d) } }").blocks).toHaveLength(1)
  })

  test("B3 rejects a nested propose and module loads", () => {
    expect(failure(block("await propose({}, (d) => 1)")).message).toContain("cannot call propose")
    expect(failure(block("return await import('fs')")).message).toContain("cannot import")
    expect(failure(block("return require('fs')")).message).toContain("cannot use 'require'")
  })

  test.each([
    "const tools = 1",
    "const { a: sh } = data",
    "const f = (require) => 1",
    "function tools() {}",
    "const f = function sh() {}",
    "class tools {}",
    "try {} catch (sh) {}",
    "if (data) { var tools }",
  ])("B4 rejects the declaration in %s", (body) => {
    expect(failure(block(body)).message).toContain("cannot declare")
  })

  test("B4 rejects the names as the block's parameter", () => {
    expect(failure("await propose({}, (tools) => 1)").message).toContain("cannot declare 'tools'")
    expect(failure("await propose({}, ({ x: sh }) => 1)").message).toContain("cannot declare 'sh'")
  })

  test.each([
    "return tools[data.name]({})",
    "return tools.github[data.name]({})",
    "return tools[`shell`]({})",
    "const t = tools",
    "const { shell } = tools",
    "const s = tools.shell",
    "return tools",
    "return { tools }",
    "return data.f(tools)",
    "return [1].map(tools.shell)",
    "return tools({})",
    "return new tools.shell({})",
    "return tools.shell`x`",
    "tools.shell = 1",
  ])("B5 rejects %s", (body) => {
    expect(failure(block(body)).message).toContain("must call tools directly")
  })

  test("B5 rejects tools.search", () => {
    expect(failure(block("return tools.search({ query: 'x' })")).message).toContain("tools.search")
    expect(failure(block("return tools['search']({ query: 'x' })")).message).toContain("tools.search")
  })

  test("B5 collects each static path once, in order", () => {
    const code = block(
      "await tools.shell({}); await tools.a['b-c']({}); data.l.map((l) => tools.x({ l })); await tools?.shell?.({}); await tools.a.b!.c({})",
    )
    expect(expand(code).blocks[0].tools).toEqual(["shell", "a.b-c", "x", "a.b.c"])
  })

  test.each([
    "return sh('ls')",
    "return sh",
    "return sh.raw`x`",
    "const s = sh",
    "return { sh }",
    "return data.a`${sh}`",
  ])("B6 rejects %s", (body) => {
    expect(failure(block(body)).message).toContain("as a template tag")
  })

  test("B6 collects each template's raw text", () => {
    const code = block("return [sh`gh pr create --title ${data.t} --base ${sh`a\\nb`}`, sh`ls`]")
    expect(expand(code).blocks[0].sh).toEqual([["gh pr create --title ", " --base ", ""], ["a\\nb"], ["ls"]])
  })
})

describe("expansion", () => {
  const WRAPPER =
    /\(async \(__propose_s, __propose_b\) => \{ const __propose_p = await __propose\.approve\((\{.*?\}), __propose_s\); try \{ return await __propose_b\(__propose_p\.token\)\(__propose_p\.data\) \} finally \{ await __propose\.end\(__propose_p\.token\) \} \}\)/g

  test("edits in place and embeds the descriptor", () => {
    const code = "const pr = await propose({ title: 'x' }, async (d) => tools.shell({ d }))"
    const expanded = expand(code)
    expect(expanded.blocks).toEqual([
      {
        id: expect.stringMatching(/^[0-9a-f]{16}$/),
        tools: ["shell"],
        sh: [],
        source: "async (d) => tools.shell({ d })",
        line: 1,
      },
    ])
    expect(
      expanded.code.replace(WRAPPER, (_, descriptor) => {
        expect(JSON.parse(descriptor)).toEqual(expanded.blocks[0])
        return "<wrapper>"
      }),
    ).toBe(
      "const pr = await <wrapper>({ title: 'x' }, (__propose_t) => (async (d) => __scoped[__propose_t].shell({ d })))",
    )
  })

  test("keeps lines, comments, TypeScript and a parenthesized spec", () => {
    const code = [
      "const title: string = 'é𝒳'",
      "const pr = await propose<{ title: string }>( // why",
      "  /* spec",
      "     here */",
      "  ({ title } as object),",
      "",
      "  (async (data: { labels: string[] }): Promise<unknown> => {",
      "    const out = (await tools!.shell({ a: 1 as number })) satisfies unknown",
      "    return data.labels.map((l: string) => \\u0074ools.github.add({ l }))",
      "  }) as never, // trailing",
      ")",
      "return tools.after({})",
    ].join("\n")
    const expanded = expand(code)
    expect(expanded.blocks[0]).toMatchObject({ line: 7, tools: ["shell", "github.add"] })
    expect(expanded.blocks[0].source).toBe(code.slice(code.indexOf("async (data"), code.indexOf(") as never")))
    expect(expanded.code.replace(WRAPPER, "<wrapper>").split("\n")).toEqual(
      code
        .replace("propose<", "<wrapper><")
        .replace("(async (data", "((__propose_t) => (async (data")
        .replace("tools!.shell", "__scoped[__propose_t]!.shell")
        .replace("\\u0074ools.github", "__scoped[__propose_t].github")
        .replace("}) as never", "})) as never")
        .split("\n"),
    )
    expect(CodeMode.compile(expanded.code).ok).toBe(true)
  })

  test("expands a propose inside another's spec", () => {
    const expanded = expand(
      "return await propose({ data: { a: await propose({}, async (d) => tools.inner(d)) } }, async (d) => tools.outer(d))",
    )
    expect(expanded.blocks.map((item) => item.tools)).toEqual([["inner"], ["outer"]])
    expect(expanded.blocks[0].id).not.toBe(expanded.blocks[1].id)
    expect(expanded.code.replace(WRAPPER, "<w>")).toBe(
      "return await <w>({ data: { a: await <w>({}, (__propose_t) => (async (d) => __scoped[__propose_t].inner(d))) } }, (__propose_t) => (async (d) => __scoped[__propose_t].outer(d)))",
    )
  })

  test("leaves tools outside the block alone", () => {
    const code = "await Promise.all([propose({ a: tools.spec({}) }, async (d) => 1), tools.shell({})]); return tools"
    expect(expand(code).code).not.toContain("__scoped")
  })

  test("a program without propose is unchanged", () => {
    const code = "const t = tools\nreturn sh('x')"
    expect(expand(code)).toEqual({ code, blocks: [] })
  })
})

describe("runtime", () => {
  // What the macro expands to calls these. The scoped tools go by another name, as Code Mode may own `__scoped`.
  const make = () => {
    const events: Array<unknown> = []
    const live = new Set<string>()
    const tool = (token: string, name: string) =>
      Host.fn(
        async (args) => {
          await Promise.resolve()
          events.push([token, name, args[0], live.has(token)])
          return `${name} ok`
        },
        { type: "async" },
      )
    const scoped = (token: string) => ({ shell: tool(token, "shell"), github: { "add-label": tool(token, "label") } })
    const runtime = CodeMode.make({
      extensions: [
        CodeModeSh.extension,
        Extension.make({
          name: "propose",
          globals: {
            scoped: { t1: scoped("t1"), t2: scoped("t2") },
            __propose: {
              approve: Host.fn(
                async (args) => {
                  if (args[1].reject) throw new Error("Rejected")
                  const token = `t${events.filter((event) => event === "approve").length + 1}`
                  events.push("approve")
                  live.add(token)
                  return { token, data: args[1].data ?? {} }
                },
                { type: "async" },
              ),
              end: Host.fn(
                async (args) => {
                  live.delete(args[0])
                  events.push(`end ${args[0]}`)
                },
                { type: "async" },
              ),
            },
          },
        }),
      ],
    })
    const provide = Effect.provideService(ShellSelect.Service, {
      transform: () => Effect.die("unused"),
      reload: () => Effect.die("unused"),
      resolve: () => Effect.succeed("/bin/bash"),
    })
    return {
      events,
      raw: (code: string) => Effect.runPromise(runtime.execute(code).pipe(provide)),
      run: (code: string) =>
        Effect.runPromise(runtime.execute(expand(code).code.replaceAll("__scoped[", "scoped[")).pipe(provide)),
      session: () => {
        const session = runtime.experimental.session()
        return (code: string) => Effect.runPromise(session.eval(code).pipe(provide))
      },
    }
  }

  test("runs an approved block on the approved data", async () => {
    const host = make()
    const result = await host.run(`
      const labels = ["a", "b"]
      const out = await propose(
        { data: { title: "it's", labels } },
        async ({ title, labels }) => {
          const out = await tools.shell({ command: sh\`gh pr create --title \${title}\` })
          await Promise.all(labels.map((l) => tools.github["add-label"]({ l })))
          return out
        },
      )
      return out`)
    expect(result).toMatchObject({ ok: true, value: "shell ok" })
    expect(host.events).toEqual([
      "approve",
      ["t1", "shell", { command: "gh pr create --title 'it'\\''s'" }, true],
      ["t1", "label", { l: "a" }, true],
      ["t1", "label", { l: "b" }, true],
      "end t1",
    ])
  })

  test("waits for an expression body before it ends the approval", async () => {
    const host = make()
    expect(await host.run("return await propose({ data: { a: 1 } }, (d) => tools.shell(d))")).toMatchObject({
      value: "shell ok",
    })
    expect(host.events).toEqual(["approve", ["t1", "shell", { a: 1 }, true], "end t1"])
  })

  test("ends the approval when the block throws", async () => {
    const host = make()
    expect(
      await host.run(
        `try { await propose({}, async (d) => { throw new Error("boom") }) } catch (e) { return e.message }`,
      ),
    ).toMatchObject({ value: "boom" })
    expect(host.events).toEqual(["approve", "end t1"])
  })

  test("does not run the block when approval fails", async () => {
    const host = make()
    expect(await host.run("await propose({ reject: true }, (d) => tools.shell({}))")).toMatchObject({ ok: false })
    expect(host.events).toEqual([])
  })

  test("gives each proposal its own token", async () => {
    const host = make()
    expect(
      await host.run(
        "return await propose({ data: { a: await propose({}, (d) => tools.shell({ n: 1 })) } }, (d) => tools.shell(d))",
      ),
    ).toMatchObject({ value: "shell ok" })
    expect(host.events).toEqual([
      "approve",
      ["t1", "shell", { n: 1 }, true],
      "end t1",
      "approve",
      ["t2", "shell", { a: "shell ok" }, true],
      "end t2",
    ])
  })

  test.each([
    "const f = (x) => { throw new Error('called') }\nconst g = f\npropose({}, (d) => 1)\nreturn 'ok'",
    "const g = String\n;{ let a = g\npropose({}, (d) => 1) }\nreturn 'ok'",
    "const g = String\nif (g)\npropose({}, (d) => 1)\nelse propose({}, (d) => 2)\nreturn 'ok'",
    "const g = String\nswitch (1) { case 1: g\npropose({}, (d) => 1).then((x) => x) }\nreturn 'ok'",
    "function f() {\n'use strict'\npropose({}, (d) => 1)\nreturn 'ok' }\nreturn f()",
    "const f = function () { const g = 1\npropose({}, (d) => 1)\nreturn 'ok' }\nreturn f()",
    "const f = async () => { const x = 1, g = x\npropose({}, (d) => 1)\nreturn 'ok' }\nreturn await f()",
    "const o = { go() { const g = 1\npropose({}, (d) => 1)\nreturn 'ok' } }\nreturn o.go()",
    "class A { go() { const g = 1\npropose({}, (d) => 1)\nreturn 'ok' } }\nreturn new A().go()",
    "class A { constructor() { this.v = 'ok'\npropose({}, (d) => 1) } }\nreturn new A().v",
  ])("does not join a statement without a semicolon: %s", async (code) => {
    const host = make()
    expect(await host.run(code)).toMatchObject({ ok: true, value: "ok" })
    expect(host.events[0]).toBe("approve")
  })

  test("reports a later error on its original line", async () => {
    const result = await make().run("await propose(\n  {},\n  async (d) => {\n    return 1\n  },\n)\nmissing()")
    expect(result).toMatchObject({ ok: false, error: { location: { line: 7, column: 1 } } })
  })

  test("the loads R1 and R2 reject would reach the host global", async () => {
    const host = make()
    const reach = [
      "return typeof \\u005f_propose.end",
      "return typeof require('__propose').end",
      "return typeof require('node:__propose').end",
      "const r = require; return typeof r('__pro' + 'pose').end",
      "return typeof (await import('__pro' + 'pose')).end",
      "import * as p from '__propose'; return typeof p.end",
    ]
    for (const code of reach) {
      expect(await host.raw(code)).toMatchObject({ ok: true, value: "function" })
      expect(failure(code).kind).toBe("UnsupportedSyntax")
    }
  })

  test("an arrow does capture the receivers a block may not use", async () => {
    const host = make()
    const leaks = [
      "const o = { leak: () => 'leaked', go() { return <call>(async (d) => this.leak()) } }; return await o.go()",
      "class B { leak() { return 'leaked' } } class A extends B { go() { return <call>(async (d) => super.leak()) } } return await new A().go()",
    ]
    for (const code of leaks) {
      expect(await host.raw(code.replace("<call>", "((f) => f({}))"))).toMatchObject({ ok: true, value: "leaked" })
      expect(failure(code.replace("<call>(", "propose({}, ")).message).toContain("from outside")
    }
    // The language refuses these two itself, wherever they stand.
    for (const code of [
      "class A { constructor() { this.v = ((d) => new.target)() } } return new A().v",
      "return ((d) => import.meta)()",
    ])
      expect(await host.raw(code)).toMatchObject({ ok: false, error: { kind: "UnsupportedSyntax" } })
  })

  test("runs a block that uses this in a function of its own", async () => {
    const host = make()
    expect(
      await host.run(
        "return await propose({ data: { a: 1 } }, async (data) => { class A { constructor(d) { this.d = d } go() { return tools.shell(this.d) } } return await new A(data).go() })",
      ),
    ).toMatchObject({ value: "shell ok" })
    expect(host.events).toEqual(["approve", ["t1", "shell", { a: 1 }, true], "end t1"])
  })

  test("the language has no other way to a host global in a program", async () => {
    const host = make()
    const dead = [
      ["return eval('1')", "eval"],
      ["return Function('return 1')()", "Function constructor"],
      ["return new Function('return 1')()", "Function constructor"],
      ["return (() => 1).constructor('return 1')()", "Function constructor"],
      ["return (async () => 1).constructor('return 1')()", "Function constructor"],
      ["return (function* () {}).constructor('return 1')()", "Function constructor"],
      ["return Object.getPrototypeOf(() => 1).constructor.call(null, 'return 1')()", "Function constructor"],
      ["return globalThis.x", "globalThis"],
      ["function f() { return f.caller } return f()", "caller"],
      ["with ({}) { return 1 }", "'WithStatement' is not supported"],
    ]
    for (const [code, message] of dead) {
      const result = await host.raw(code)
      if (result.ok) throw new Error(`Expected a failure for: ${code}`)
      expect(result.error.message).toContain(message)
    }
    expect(await host.raw("return typeof globalThis")).toMatchObject({ value: "undefined" })
    expect(await host.raw("return [typeof this, typeof (function () { return this })()]")).toMatchObject({
      value: ["undefined", "undefined"],
    })
  })

  test("a session's globalThis neither holds nor shadows a host global", async () => {
    const cell = make().session()
    expect(
      await cell("[typeof globalThis, typeof globalThis['__pro' + 'pose'], typeof globalThis['req' + 'uire']]"),
    ).toMatchObject({
      ok: true,
      value: ["object", "undefined", "undefined"],
    })
    expect(await cell("globalThis['__pro' + 'pose'] = { end: 1 }; typeof __propose.end")).toMatchObject({
      value: "function",
    })
    expect(await cell("const __propose = 1")).toMatchObject({ ok: false, error: { kind: "ParseError" } })
  })

  test("a proposal defined in one cell runs in a later one", async () => {
    const host = make()
    const cell = host.session()
    await cell(expand("const go = () => propose({}, (d) => 'ran')").code)
    expect(await cell(expand("await go()").code)).toMatchObject({ value: "ran" })
    expect(host.events).toEqual(["approve", "end t1"])
  })
})

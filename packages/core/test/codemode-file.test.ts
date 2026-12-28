import { describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { pathToFileURL } from "url"
import { CodeMode, Extension, Host } from "@opencode/codemode"
import { CodeModeDiffs } from "@opencode/core/codemode/diffs"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { CodeModeFetch } from "@opencode/core/codemode/fetch"
import { CodeModeFile } from "@opencode/core/codemode/file"
import { CodeModeInstructions } from "@opencode/core/codemode/instructions"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { FileMutation } from "@opencode/core/file-mutation"
import { Instructions } from "@opencode/core/instructions/index"
import { Permission } from "@opencode/core/permission"
import { Tool } from "@opencode/core/tool"
import { execute } from "@opencode/core/tool/runtime"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { Context, Deferred, Effect, Exit, Fiber, Stream } from "effect"
import { codeModeServices } from "./fixture/codemode"
import { tmpdir } from "./fixture/tmpdir"
import { readInitial } from "./lib/instructions"
import { permissionService } from "./lib/permission"
import { noToolCalls } from "./lib/tool"

const context = {
  sessionID: Session.ID.make("ses_codemode_file"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_codemode_file"),
  id: Tool.CallID.make("call_codemode_file"),
  progress: () => Effect.void,
  tool: noToolCalls,
}

const allowAll = permissionService({ assert: () => Effect.void, assertNotDenied: () => Effect.void })
const block = (input: Permission.AssertInput) =>
  Effect.fail(new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources }))
const deny = (blocked: ReadonlyArray<string>) => ({
  assert: (input: Permission.AssertInput) => (blocked.includes(input.action) ? block(input) : Effect.void),
  assertNotDenied: () => Effect.void,
})
const writeAll = (dir: string, entries: Record<string, string | Uint8Array>) =>
  Promise.all(Object.entries(entries).map(([name, data]) => Bun.write(path.join(dir, name), data)))

const runRaw = (
  directory: string,
  code: string,
  permission = allowAll,
  services: Context.Context<CodeModeTool.Services> = codeModeServices(directory),
) =>
  Effect.runPromise(
    CodeModeTool.create({
      inventory: { tools: new Map() },
      mode: { full: true, agents: false },
      executeTool: (_, tool, input, ctx) => execute(tool, input, ctx),
      permission,
      services,
    }).execute({ code }, context),
  )

const run = async (directory: string, code: string, permission = allowAll, services = codeModeServices(directory)) => {
  const result = await runRaw(directory, code, permission, services)
  if (result.metadata?.error) throw new Error(result.output.output)
  return JSON.parse(result.output.output)
}

const runWith = (directory: string, policy: Partial<Permission.Interface>, code: string) =>
  run(directory, code, permissionService(policy), codeModeServices(directory, policy))

const failure = `const failure = async (fn) => {
  try { await fn(); return null }
  catch (e) { return { name: e.name, code: e.code, errno: e.errno, syscall: e.syscall, path: e.path, message: e.message } }
}`

const checkDenied = (dir: string, policy: Partial<Permission.Interface>, ops: ReadonlyArray<string>) =>
  runWith(dir, policy, `${failure}\nreturn Promise.all([${ops.map((op) => `() => ${op}`).join(",")}].map(async (op) => (await failure(op)) !== null))`)

describe("Code Mode file(path)", () => {
  test("is lazy, exposes the exact surface, accepts file: URLs, and rejects invalid paths", async () => {
    await using tmp = await tmpdir()
    const asked: Array<string> = []
    const ops: Array<string> = []
    const record = { assert: (input: Permission.AssertInput) => Effect.sync(() => void asked.push(input.action)) }
    const services = codeModeServices(tmp.path, record, undefined, (files) => ({
      stat: (target) => (ops.push(`stat:${target}`), files.stat(target)),
      read: (target, range) => (ops.push(`read:${target}`), files.read(target, range)),
    }))
    const urlPath = path.join(tmp.path, "from-url.txt")
    const url = JSON.stringify(pathToFileURL(urlPath).href)
    const raw = await runRaw(
      tmp.path,
      `const f = file("never.txt")
      const bad = [undefined, null, 123, {}, "", new URL("https://example.com/a")].map((v) => { try { file(v); return null } catch (e) { return e.name } })
      return { paths: [f.path, f.slice(0, 4).path, file(${url}).path, file(new URL(${url})).path], keys: Object.keys(f).sort(), hasGlob: "glob" in file, bad }`,
      permissionService(record),
      services,
    )
    expect(raw.metadata?.error).toBeUndefined()
    expect(JSON.parse(raw.output.output)).toEqual({
      paths: ["never.txt", "never.txt", urlPath, urlPath],
      keys: ["append", "bytes", "delete", "exists", "json", "path", "slice", "stat", "text", "write"],
      hasGlob: false,
      bad: Array(6).fill("TypeError"),
    })
    expect([asked, ops, raw.output.toolCalls]).toEqual([[], [], []])
  })

  test("enforces read, edit, external_directory, and webfetch permissions without leaking secrets", async () => {
    await using tmp = await tmpdir()
    await using outside = await tmpdir()
    const secret = "SECRET_VALUE_76548"
    await Promise.all([
      writeAll(tmp.path, { "a.txt": '{"k":1}', ".env": `TOKEN=${secret}\n` }),
      Bun.write(path.join(outside.path, "ext.txt"), "ext"),
      fs.mkdir(path.join(tmp.path, "plan")),
    ])
    const actions: Array<string> = []
    const denyRead = {
      assert: (input: Permission.AssertInput) => (actions.push(input.action), input.action === "read" ? block(input) : Effect.void),
      assertNotDenied: () => Effect.void,
    }
    const wrote = await runWith(tmp.path, denyRead, `const r = [await file("out.txt").write("one\\n"), await file("out.txt").append("two\\n")]; await file("out.txt").delete(); return r`)
    expect([wrote, actions]).toEqual([[4, 4], ["edit", "edit", "edit"]])

    let hits = 0
    const server = Bun.serve({ port: 0, fetch: () => (hits++, new Response("ok")) })
    try {
      const base = server.url.href.replace(/\/$/, "")
      const ext = JSON.stringify(path.join(outside.path, "ext.txt"))
      const planOnly = {
        assert: (input: Permission.AssertInput) =>
          input.action === "edit" && !input.resources.every((r) => r.startsWith("plan/")) ? block(input) : Effect.void,
        assertNotDenied: () => Effect.void,
      }
      const matrix: Array<[Partial<Permission.Interface>, ReadonlyArray<string>, ReadonlyArray<boolean>]> = [
        [deny(["read"]), [
          `file("a.txt").text()`, `file("a.txt").json()`, `file("a.txt").bytes()`, `file("a.txt").exists()`,
          `file("a.txt").stat()`, `file("a.txt").slice(0, 2).text()`, `file("dst.txt").write(file("a.txt"))`,
          `fetch("${base}/up", { method: "POST", body: file("a.txt") })`,
        ], Array(8).fill(true)],
        [deny(["edit"]), [`file("a.txt").write("x")`, `file("a.txt").append("x")`, `file("a.txt").delete()`, `file("dst.txt").write(file("a.txt"))`], Array(4).fill(true)],
        [deny(["external_directory"]), [
          `file(${ext}).text()`, `file(${ext}).write("x")`, `file(${ext}).append("x")`, `file(${ext}).delete()`,
          `file("dst.txt").write(file(${ext}))`, `file(${ext}).write(file("a.txt"))`,
        ], Array(6).fill(true)],
        [planOnly, [`file("plan/ok.md").write("ok")`, `file("other.md").write("no")`, `file("plan/../other.md").write("no")`], [false, true, true]],
      ]
      for (const [policy, ops, expected] of matrix) expect(await checkDenied(tmp.path, policy, ops)).toEqual(expected)

      const denyBoth = deny(["read", "edit"])
      const secretRaw = await runRaw(tmp.path, `await file(".env").write("TOKEN=new\\n")`, permissionService(denyBoth), codeModeServices(tmp.path, denyBoth))
      expect(secretRaw.metadata?.error).toBe(true)
      expect(JSON.stringify(secretRaw)).not.toContain(secret)

      const streamed: Array<string> = []
      const denyWeb = deny(["webfetch"])
      const webSvc = codeModeServices(tmp.path, denyWeb, undefined, (files) => ({ stream: (t, o) => (streamed.push(t), files.stream!(t, o)) }))
      const webDenied = await run(tmp.path, `${failure}\nreturn (await failure(() => fetch("${base}/up", { method: "POST", body: file("a.txt") }))) !== null`, permissionService(denyWeb), webSvc)
      expect([webDenied, streamed, hits]).toEqual([true, [], 0])
    } finally {
      await server.stop(true)
    }
  })

  test("reads text, json, bytes, exists, and plain-JSON stat", async () => {
    await using tmp = await tmpdir()
    await Promise.all([
      writeAll(tmp.path, { "bom.txt": "\uFEFFhello", "ok.json": '{"n":42}', "bad.json": "{nope", "raw.bin": new Uint8Array([0, 1, 255]) }),
      fs.mkdir(path.join(tmp.path, "dir")),
    ])
    const result = await run(
      tmp.path,
      `${failure}
      const b = await file("raw.bin").bytes(), st = await file("ok.json").stat()
      return {
        text: await file("bom.txt").text(), json: await file("ok.json").json(), badJson: (await failure(() => file("bad.json").json())).name,
        bytes: [b instanceof Uint8Array, b.constructor.name, typeof Buffer !== "undefined" && Buffer.isBuffer(b), [...b]],
        missing: await failure(() => file("nope.txt").text()), dirErr: await failure(() => file("dir").text()),
        exists: [await file("ok.json").exists(), await file("dir").exists(), await file("nope.txt").exists()],
        statKeys: Object.keys(st).sort(), st, dirType: (await file("dir").stat()).type, missingStat: await file("nope.txt").stat(),
      }`,
    )
    expect([result.text, result.json, result.badJson, result.bytes]).toEqual(["hello", { n: 42 }, "SyntaxError", [true, "Uint8Array", false, [0, 1, 255]]])
    expect(result.missing).toMatchObject({ code: "ENOENT", syscall: "open", path: "nope.txt" })
    expect(result.dirErr).toMatchObject({ code: "EISDIR", syscall: "open", path: "dir" })
    expect([typeof result.missing.errno, typeof result.st.mtimeMs]).toEqual(["number", "number"])
    expect([result.exists, result.statKeys, result.dirType, result.missingStat]).toEqual([[true, false, false], ["mtimeMs", "size", "type"], "directory", null])
    expect(result.st).toMatchObject({ type: "file", size: 8 })
  })

  // Windows requires elevated privileges or Developer Mode to create symlinks.
  test.skipIf(process.platform === "win32")("follows symlinks on stat, exists, and writes while checking target permissions", async () => {
    await using tmp = await tmpdir()
    await using outside = await tmpdir()
    await Promise.all([
      fs.mkdir(path.join(tmp.path, "folder")),
      fs.mkdir(path.join(tmp.path, "plan")),
      writeAll(tmp.path, { "target.txt": "abcdef", "src.txt": "SRC", "locked.txt": "keep", "big.txt": "x".repeat(CodeModeDiffs.MAX_PATCH_BYTES + 100) }),
      Bun.write(path.join(outside.path, "ext.txt"), "ext"),
    ])
    const links: Array<[string, string]> = [
      [path.join(tmp.path, "target.txt"), "link.txt"],
      [path.join(tmp.path, "folder"), "link-dir"],
      [path.join(tmp.path, "gone.txt"), "dangling.txt"],
      [path.join(tmp.path, "big.txt"), "big-link.txt"],
      [path.join(tmp.path, "locked.txt"), "plan/escape.txt"],
      [path.join(outside.path, "ext.txt"), "ext-link.txt"],
    ]
    await Promise.all(links.map(([to, name]) => fs.symlink(to, path.join(tmp.path, name))))
    const bigReads: Array<string> = []
    const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
      read: (target, range) => {
        if (path.basename(target) === "big-link.txt") bigReads.push(range ? `${range.offset}+${range.length}` : "ALL")
        return files.read(target, range)
      },
    }))
    const result = await run(
      tmp.path,
      `${failure}
      const info = {
        exists: [await file("link.txt").exists(), await file("link-dir").exists(), await file("dangling.txt").exists()],
        link: await file("link.txt").stat(),
        types: [(await file("link-dir").stat()).type, (await file("dangling.txt").stat()).type],
      }
      const self = [await file("link.txt").write(file("target.txt")), await file("link.txt").append(file("target.txt"))]
      const copied = await file("link.txt").write(file("src.txt"))
      const dirCodes = [
        (await failure(() => file("link-dir").write("x"))).code,
        (await failure(() => file("link-dir").append("x"))).code,
        (await failure(() => file("link-dir").write(file("src.txt")))).code,
      ]
      await file("big-link.txt").write("tiny")
      await file("dangling.txt").write("hi")
      await file("dangling.txt").delete()
      return { info, self, copied, dirCodes }`,
      allowAll,
      services,
    )
    expect([result.info.exists, result.info.types]).toEqual([[true, false, false], ["directory", "symlink"]])
    expect(result.info.link).toMatchObject({ type: "file", size: 6 })
    expect([result.self, result.copied, result.dirCodes, bigReads]).toEqual([[6, 6], 3, ["EISDIR", "EISDIR", "EISDIR"], ["0+0"]])
    const isLink = (name: string) => fs.lstat(path.join(tmp.path, name)).then((s) => s.isSymbolicLink(), () => null)
    expect(await Promise.all([isLink("link.txt"), isLink("link-dir"), isLink("dangling.txt")])).toEqual([true, true, null])
    expect([await Bun.file(path.join(tmp.path, "target.txt")).text(), await Bun.file(path.join(tmp.path, "gone.txt")).text()]).toEqual(["SRC", "hi"])

    await run(tmp.path, `await file("link.txt").delete(); return true`)
    expect([await isLink("link.txt"), await Bun.file(path.join(tmp.path, "target.txt")).text()]).toEqual([null, "SRC"])

    const planOnly = {
      assert: (input: Permission.AssertInput) =>
        input.action === "edit" && !input.resources.every((r) => r.startsWith("plan/")) ? block(input) : Effect.void,
      assertNotDenied: () => Effect.void,
    }
    expect(await checkDenied(tmp.path, planOnly, [`file("plan/escape.txt").write(file("src.txt"))`])).toEqual([true])
    expect(await checkDenied(tmp.path, deny(["external_directory"]), [`file("ext-link.txt").write(file("src.txt"))`])).toEqual([true])
    expect([await Bun.file(path.join(tmp.path, "locked.txt")).text(), await Bun.file(path.join(outside.path, "ext.txt")).text()]).toEqual(["keep", "ext"])
  })

  test("slice clamps at read time, matches Blob.slice on seeded chains, and rejects mutations", async () => {
    await using tmp = await tmpdir()
    const result = await run(
      tmp.path,
      `${failure}
      const f = file("grow.txt"), wide = f.slice(0, 100), tail = f.slice(-4)
      await f.write("01234")
      const first = [await wide.text(), await tail.text()]
      await f.write("0123456789")
      return {
        first,
        second: [await wide.text(), await tail.text(), await f.slice(2, 8).slice(-3, -1).text(), await f.slice(-4).slice(1, 3).text(), await f.slice(5, 2).text(), await f.slice(2, 5).exists(), (await f.slice(2, 5).stat()).size],
        bad: [(await failure(() => f.slice(0, 2).write("x"))).name, (await failure(() => f.slice(0, 2).append("x"))).name, (await failure(() => f.slice(0, 2).delete())).name, (await failure(() => f.slice().write("x"))).name, (await failure(() => file("missing.txt").slice(5, 2).text())).code],
        intact: await f.text(),
      }`,
    )
    expect(result).toEqual({
      first: ["01234", "1234"],
      second: ["0123456789", "6789", "56", "78", "", true, 10],
      bad: ["TypeError", "TypeError", "TypeError", "TypeError", "ENOENT"],
      intact: "0123456789",
    })

    let seed = 0x20261227
    const next = () => {
      seed = (seed + 0x6d2b79f5) | 0
      const t = Math.imul(seed ^ (seed >>> 15), 1 | seed)
      return (((t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t) >>> 0) / 4294967296
    }
    const lit = (v: number | undefined) => (Object.is(v, -0) ? "-0" : String(v))
    const fixtures = [
      ...[0, 1, 7, 64].map((size) => ({ name: `b-${size}`, data: Uint8Array.from({ length: size }, () => Math.floor(next() * 256)) })),
      { name: "utf8.txt", data: new TextEncoder().encode("héllo 🌍 日本語 café") },
    ]
    await Promise.all(fixtures.map((item) => Bun.write(path.join(tmp.path, item.name), item.data)))
    const pick = (size: number): number | undefined => {
      const pool = [undefined, 0, -0, 1.9, -1.9, size + 5, -size - 5, NaN, Infinity, -Infinity, Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER]
      return next() < 0.6 ? pool[Math.floor(next() * pool.length)] : Math.trunc((next() * 2 - 1) * Math.max(size * 2, 8))
    }
    const cases = await Promise.all(
      Array.from({ length: 80 }, async (_, i) => {
        const fx = fixtures[i % fixtures.length]!
        const chain = Array.from({ length: 1 + Math.floor(next() * 4) }, () => [pick(fx.data.length), pick(fx.data.length)] as const)
        const expected = [...new Uint8Array(await chain.reduce((b, p) => b.slice(p[0], p[1]), new Blob([fx.data])).arrayBuffer())]
        return { i, expr: `file(${JSON.stringify(fx.name)})${chain.map((p) => `.slice(${lit(p[0])}, ${lit(p[1])})`).join("")}`, expected }
      }),
    )
    const body = cases.map((c) => `{ const s = ${c.expr}; out.push([[...await s.bytes()], await file("o-${c.i}").write(s)]) }`).join("\n")
    expect(await run(tmp.path, `const out = []\n${body}\nreturn out`)).toEqual(cases.map((c) => [c.expected, c.expected.length]))
    expect(await Promise.all(cases.map(async (c) => [...(await Bun.file(path.join(tmp.path, `o-${c.i}`)).bytes())]))).toEqual(cases.map((c) => c.expected))
  })

  test("write, append, and delete handle all sources, stream FileRef, self-copy, and skip big diffs", async () => {
    await using tmp = await tmpdir()
    await Promise.all([fs.mkdir(path.join(tmp.path, "dir")), writeAll(tmp.path, { "src.txt": "0123456789", "empty.txt": "", "big.txt": "old", "gone.txt": "bye" })])
    const server = Bun.serve({ port: 0, fetch: () => new Response("from-http") })
    try {
      const reads: Array<string> = []
      const streamed: Array<string> = []
      const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
        read: (target, range) => (reads.push(path.relative(tmp.path, target)), files.read(target, range)),
        stream: (target, options) => (streamed.push(path.relative(tmp.path, target)), files.stream!(target, options)),
      }))
      const big = "x".repeat(CodeModeDiffs.MAX_PATCH_BYTES + 10)
      const raw = await runRaw(
        tmp.path,
        `${failure}
        const counts = [
          await file("nested/a/str.txt").write("hello"), await file("u8.bin").write(new Uint8Array([1, 2, 3])),
          await file("ab.bin").write(new Uint8Array([4, 5]).buffer), await file("deep/copy.txt").write(file("src.txt")),
          await file("slice.txt").write(file("src.txt").slice(2, 6)), await file("zero.txt").write(file("src.txt").slice(5, 2)),
          await file("src.txt").write(file("src.txt")), await file("src.txt").write(file("src.txt").slice(1, 5)),
          await file("src.txt").append(file("src.txt")), await file("empty.txt").append(file("empty.txt")),
          await file("resp.txt").write(await fetch(${JSON.stringify(server.url.href)})), await file("big.txt").write(${JSON.stringify(big)}),
          await file("logs/sub/out.log").append("line1\\n"), await file("logs/sub/out.log").append(file("slice.txt")),
        ]
        await file("gone.txt").delete()
        const errors = [(await failure(() => file("dir").write("x"))).code, (await failure(() => file("dir").append("x"))).code, (await failure(() => file("dir").delete())).code, (await failure(() => file("missing.txt").delete())).code, (await failure(() => file("bad.txt").write(123))).name]
        return { counts, errors }`,
        allowAll,
        services,
      )
      expect(raw.metadata?.error).toBeUndefined()
      expect(JSON.parse(raw.output.output)).toEqual({ counts: [5, 3, 2, 10, 4, 0, 10, 4, 4, 0, 9, big.length, 6, 4], errors: ["EISDIR", "EISDIR", "EISDIR", "ENOENT", "TypeError"] })
      const texts = await Promise.all(["nested/a/str.txt", "deep/copy.txt", "slice.txt", "zero.txt", "src.txt", "resp.txt", "logs/sub/out.log"].map((f) => Bun.file(path.join(tmp.path, f)).text()))
      expect(texts).toEqual(["hello", "0123456789", "2345", "", "12341234", "from-http", "line1\n2345"])
      expect([[...(await Bun.file(path.join(tmp.path, "u8.bin")).bytes())], [...(await Bun.file(path.join(tmp.path, "ab.bin")).bytes())]]).toEqual([[1, 2, 3], [4, 5]])
      expect(await Bun.file(path.join(tmp.path, "gone.txt")).exists()).toBe(false)
      expect(raw.metadata?.files).toContainEqual({ file: "gone.txt", status: "deleted" })
      // Empty slice and empty self-append never open a stream; copies and big writes skip files.read.
      expect(streamed).toEqual(["src.txt", "src.txt", "src.txt", "src.txt", "slice.txt"])
      expect(reads.filter((r) => r === "big.txt" || r === "src.txt")).toEqual([])
    } finally {
      await server.stop(true)
    }
  })

  test("streams fetch Response bodies on write and append, handles 204, and cancels on failure or interrupt", async () => {
    await using tmp = await tmpdir()
    await writeAll(tmp.path, { "keep.txt": "original", "empty.bin": "old", "denied.txt": "stay" })
    const releaseSecond = Promise.withResolvers<void>()
    const releaseFail = Promise.withResolvers<void>()
    const part1 = new Uint8Array([0, 1, 255, 16])
    const part2 = new Uint8Array([0xfe, 0xed, 42])
    const server = Bun.serve({
      port: 0,
      fetch(req) {
        const pathname = new URL(req.url).pathname
        if (pathname === "/empty") return new Response(null, { status: 204 })
        if (pathname === "/bin")
          return new Response(
            new ReadableStream<Uint8Array>({
              async start(controller) {
                controller.enqueue(part1)
                await releaseSecond.promise
                controller.enqueue(part2)
                controller.close()
              },
            }),
          )
        if (pathname === "/tail")
          return new Response(
            new ReadableStream<Uint8Array>({
              start(controller) {
                controller.enqueue(new Uint8Array([7]))
                controller.enqueue(new Uint8Array(0))
                controller.enqueue(new Uint8Array([8, 9]))
                controller.close()
              },
            }),
          )
        return new Response(
          new ReadableStream<Uint8Array>({
            async start(controller) {
              controller.enqueue(new Uint8Array([1, 2, 3]))
              await releaseFail.promise
              controller.error(new Error("upstream reset"))
            },
          }),
        )
      },
    })
    try {
      const base = server.url.href.replace(/\/$/, "")
      const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
        writeStream: (target, chunks) =>
          files.writeStream!(
            target,
            Stream.tap(chunks, () =>
              Effect.sync(() => {
                const name = path.basename(target)
                if (name === "out.bin") releaseSecond.resolve()
                if (name === "keep.txt") releaseFail.resolve()
              }),
            ),
          ),
      }))
      const result = await run(
        tmp.path,
        `${failure}
        const r = await fetch("${base}/bin")
        const wrote = await file("out.bin").write(r)
        const appended = await file("out.bin").append(await fetch("${base}/tail"))
        const empty = await file("empty.bin").write(await fetch("${base}/empty"))
        const failed = (await failure(async () => file("keep.txt").write(await fetch("${base}/fail")))) !== null
        return { wrote, bodyUsed: r.bodyUsed, appended, empty, failed }`,
        allowAll,
        services,
      )
      expect(result).toEqual({ wrote: 7, bodyUsed: true, appended: 3, empty: 0, failed: true })
      expect([...(await Bun.file(path.join(tmp.path, "out.bin")).bytes())]).toEqual([...part1, ...part2, 7, 8, 9])
      expect((await Bun.file(path.join(tmp.path, "empty.bin")).bytes()).byteLength).toBe(0)
      expect(await Bun.file(path.join(tmp.path, "keep.txt")).text()).toBe("original")

      // Direct StreamingResponse checks: interrupt cancels the reader, pre-write deny leaves body unread,
      // and a completed write clears the suspend hold while the Response stays in scope.
      const firstWritten = Promise.withResolvers<void>()
      const cancelled = Promise.withResolvers<void>()
      const parked = Promise.withResolvers<void>()
      const badCancelled = Promise.withResolvers<void>()
      let deniedPulls = 0
      const probe = Extension.make({
        name: "probe",
        globals: {
          hanging: () =>
            new Extension.StreamingResponse(
              new Response(
                new ReadableStream<Uint8Array>({
                  start(controller) {
                    controller.enqueue(new Uint8Array([9, 9]))
                  },
                  cancel() {
                    cancelled.resolve()
                  },
                }),
              ),
              false,
            ),
          tracked: () =>
            new Extension.StreamingResponse(
              new Response(
                new ReadableStream<Uint8Array>(
                  {
                    pull(controller) {
                      deniedPulls++
                      controller.enqueue(new Uint8Array([1]))
                      controller.close()
                    },
                  },
                  { highWaterMark: 0 },
                ),
              ),
              false,
            ),
          badChunk: () =>
            new Extension.StreamingResponse(
              new Response(
                new ReadableStream({
                  start(controller) {
                    controller.enqueue("not-bytes")
                  },
                  cancel() {
                    badCancelled.resolve()
                  },
                }),
              ),
              false,
            ),
          park: Host.fn(() => Effect.sync(() => parked.resolve()).pipe(Effect.andThen(Effect.never)), {
            type: "async",
            idempotent: () => true,
          }),
        },
      })
      const extensions = [CodeModeFetch.extension, CodeModeFile.extension, probe]
      const runtime = CodeMode.make({ extensions })
      const provide = <A, E>(
        effect: Effect.Effect<A, E, CodeModeExecution.Service | Permission.Service>,
        svc: Context.Context<CodeModeTool.Services>,
        perm = allowAll,
      ) =>
        effect.pipe(
          Effect.provide(svc),
          Effect.provideService(CodeModeExecution.Service, { ...context, signal: new AbortController().signal }),
          Effect.provideService(Permission.Service, perm),
        )

      const interruptServices = codeModeServices(tmp.path, undefined, undefined, (files) => ({
        writeStream: (target, chunks) =>
          files.writeStream!(target, Stream.tap(chunks, () => Effect.sync(() => firstWritten.resolve()))),
      }))
      const fiber = Effect.runFork(
        provide(runtime.program(`await file("keep.txt").write(hanging())`).run(), interruptServices),
      )
      await firstWritten.promise
      await Effect.runPromise(Fiber.interrupt(fiber))
      await cancelled.promise
      expect(await Bun.file(path.join(tmp.path, "keep.txt")).text()).toBe("original")

      const badRes = await Effect.runPromise(
        provide(
          runtime.program(`${failure}\nreturn (await failure(() => file("keep.txt").write(badChunk()))).name`).run(),
          codeModeServices(tmp.path),
        ),
      )
      await badCancelled.promise
      expect(badRes).toMatchObject({ ok: true, value: "TypeError" })
      expect(await Bun.file(path.join(tmp.path, "keep.txt")).text()).toBe("original")

      const denyEdit = deny(["edit"])
      const deniedRes = await Effect.runPromise(
        provide(
          runtime
            .program(
              `${failure}\nconst r = tracked()\nconst err = await failure(() => file("denied.txt").write(r))\nreturn [err !== null, r.bodyUsed, r.body.locked]`,
            )
            .run(),
          codeModeServices(tmp.path, denyEdit),
          permissionService(denyEdit),
        ),
      )
      expect(deniedRes).toMatchObject({ ok: true, value: [true, false, false] })
      expect(deniedPulls).toBe(0)
      expect(await Bun.file(path.join(tmp.path, "denied.txt")).text()).toBe("stay")

      const program = runtime.program(
        `const r = await fetch("${base}/tail"); await file("done.bin").write(r); await park(); return [r.bodyUsed, r.status]`,
      )
      const running = Effect.runFork(provide(program.run(), codeModeServices(tmp.path)))
      await parked.promise
      const outcome = await Effect.runPromise(program.suspend().pipe(Effect.andThen(Fiber.join(running))))
      expect(outcome.ok).toBe("suspended")
      expect([...(await Bun.file(path.join(tmp.path, "done.bin")).bytes())]).toEqual([7, 8, 9])
      expect((await fs.readdir(tmp.path)).filter((name) => name.startsWith(".opencode-copy-"))).toEqual([])
    } finally {
      releaseSecond.resolve()
      releaseFail.resolve()
      await server.stop(true)
    }
  })

  test("writeStream fallback stages safely, rejects directories, and cleans up on failure or interrupt", async () => {
    await using tmp = await tmpdir()
    await Promise.all([fs.mkdir(path.join(tmp.path, "dir")), writeAll(tmp.path, { "a.txt": "0123456789", "src.txt": "abcdef" })])
    const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
      writeStream: undefined,
      stream: (target, options) =>
        path.basename(target) === "src.txt"
          ? Stream.make(Buffer.from("abc")).pipe(Stream.concat(Stream.fail(new Environment.Failed({ path: target, cause: new Error("boom") }))))
          : files.stream!(target, options),
    }))
    const result = await run(tmp.path, `${failure}\nreturn [await file("a.txt").write(file("a.txt").slice(3, 7)), (await failure(() => file("a.txt").write(file("src.txt")))).message]`, allowAll, services)
    expect(result).toEqual([4, "boom"])

    const access = Context.get(services, FileAccess.Service)
    const mutation = Context.get(services, FileMutation.Service)
    const dirTarget = await Effect.runPromise(access.resolve({ path: "dir", kind: "file" }))
    expect(Exit.isFailure(await Effect.runPromiseExit(mutation.writeStream({ target: dirTarget, content: Stream.make(Buffer.from("oops")) })))).toBe(true)
    expect(await fs.readdir(path.join(tmp.path, "dir"))).toEqual([])

    const keepTarget = await Effect.runPromise(access.resolve({ path: "a.txt", kind: "file" }))
    await Effect.runPromise(
      Effect.gen(function* () {
        const wrote = yield* Deferred.make<void>()
        const content = Stream.make(Buffer.from("part")).pipe(Stream.concat(Stream.fromEffect(Deferred.succeed(wrote, undefined).pipe(Effect.andThen(Effect.never)))))
        const fiber = yield* Effect.forkChild(mutation.writeStream({ target: keepTarget, content }))
        yield* Deferred.await(wrote)
        yield* Fiber.interrupt(fiber)
      }),
    )
    expect(await Bun.file(path.join(tmp.path, "a.txt")).text()).toBe("3456")
    expect((await fs.readdir(tmp.path)).filter((name) => name.startsWith(".opencode-copy-"))).toEqual([])
  })

  test("append(FileRef) stats the destination once inside appendStream across many chunks", async () => {
    await using tmp = await tmpdir()
    await writeAll(tmp.path, { "src.txt": "12345", "dst.txt": "0" })
    const dstStats: Array<string> = []
    const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
      stat: (target) => (path.basename(target) === "dst.txt" && dstStats.push(target), files.stat(target)),
      stream: () => Stream.fromIterable(["1", "2", "3", "4", "5"].map((c) => Buffer.from(c))),
    }))
    expect(await run(tmp.path, `return await file("dst.txt").append(file("src.txt"))`, allowAll, services)).toBe(5)
    expect(await Bun.file(path.join(tmp.path, "dst.txt")).text()).toBe("012345")
    // One stat in copy() to reject directories and detect status, plus one inside FileMutation.appendStream (not 5).
    expect(dstStats).toHaveLength(2)
  })

  test("fetch streams file() across redirects, cancels unconsumed streams, and keeps Bun.file()", async () => {
    await using tmp = await tmpdir()
    const full = '{"hello":"world"}'
    await Bun.write(path.join(tmp.path, "payload.json"), full)
    const asked: Array<string> = []
    const stats: Array<string> = []
    let opened = 0
    let closed = 0
    const allClosed = Promise.withResolvers<void>()
    const record = { assert: (input: Permission.AssertInput) => Effect.sync(() => void asked.push(input.action)), assertNotDenied: () => Effect.void }
    const services = codeModeServices(tmp.path, record, undefined, (files) => ({
      stat: (target) => (stats.push(target), files.stat(target)),
      stream: (target, options) =>
        Stream.unwrap(
          Effect.map(
            Effect.acquireRelease(Effect.sync(() => void opened++), () => Effect.sync(() => void (++closed === 6 && allClosed.resolve()))),
            () => files.stream!(target, options),
          ),
        ),
    }))
    const preflight = await run(
      tmp.path,
      `${failure}\nreturn [
        (await failure(() => fetch("file:///etc/passwd", { method: "POST", body: file("payload.json") }))).message,
        (await failure(() => fetch("https://example.com", { method: "POST", body: file("payload.json"), signal: "bad" }))).name,
        (await failure(() => fetch("https://u:p@example.com", { method: "POST", body: file("payload.json") }))).name,
      ]`,
      permissionService(record),
      services,
    )
    expect([preflight, asked, stats]).toEqual([["fetch cannot be used for filesystem access.", "TypeError", "TypeError"], [], []])

    const seen: Array<[string, string, string | null, string | null, string]> = []
    const server = Bun.serve({
      port: 0,
      async fetch(req) {
        const p = new URL(req.url).pathname
        seen.push([p, req.method, req.headers.get("content-type"), req.headers.get("content-length"), await req.text()])
        const m = /^\/r(303|307|308)$/.exec(p)
        return m ? new Response(null, { status: Number(m[1]), headers: { location: `/f${m[1]}` } }) : new Response("ok")
      },
    })
    try {
      const base = server.url.href.replace(/\/$/, "")
      const rejected = await run(
        tmp.path,
        `${failure}
        const ac = new AbortController(); ac.abort()
        return [
          (await failure(() => fetch("${base}/g", { method: "GET", body: file("payload.json") }))) !== null,
          (await failure(() => fetch("${base}/h", { method: "HEAD", body: file("payload.json") }))) !== null,
          (await failure(() => fetch("${base}/a", { method: "POST", body: file("payload.json"), signal: ac.signal }))) !== null,
        ]`,
        allowAll,
        services,
      )
      expect([rejected, opened, closed]).toEqual([[true, true, true], 0, 0])

      const bad = await run(
        tmp.path,
        `${failure}
        for (const p of ["r303", "r307", "r308"]) await fetch("${base}/" + p, { method: "POST", body: file("payload.json") })
        await fetch("${base}/slice", { method: "POST", body: file("payload.json").slice(2, 7) })
        await fetch("${base}/bun", { method: "POST", body: Bun.file("payload.json") })
        return { message: (await failure(() => fetch("${base}/bad", { method: "POST", body: { nope: 1 } }))).message }`,
        allowAll,
        services,
      )
      await allClosed.promise
      expect([opened, closed]).toEqual([6, 6])
      const type = "application/json;charset=utf-8"
      expect(seen).toEqual([
        ["/r303", "POST", type, "17", full], ["/f303", "GET", null, null, ""],
        ["/r307", "POST", type, "17", full], ["/f307", "POST", type, "17", full],
        ["/r308", "POST", type, "17", full], ["/f308", "POST", type, "17", full],
        ["/slice", "POST", type, "5", "hello"], ["/bun", "POST", type, "17", full],
      ])
      expect(bad.message).toContain("file()")
    } finally {
      await server.stop(true)
    }
  })

  test("REPL save() and restore() preserve lazy and sliced FileRef handles including write() identity", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "data.txt"), "abcdefghij")
    const extensions = [CodeModeFetch.extension, CodeModeFile.extension]
    const runtime = CodeMode.make({ extensions })
    const services = codeModeServices(tmp.path)
    const provide = <A, E>(effect: Effect.Effect<A, E, CodeModeExecution.Service | Permission.Service>) =>
      effect.pipe(
        Effect.provide(services),
        Effect.provideService(CodeModeExecution.Service, { ...context, signal: new AbortController().signal }),
        Effect.provideService(Permission.Service, allowAll),
      )
    const session = runtime.experimental.session(undefined, { extensions })
    expect((await Effect.runPromise(provide(session.eval(`const whole = file("data.txt"); const part = whole.slice(2, 8).slice(-3); const out = file("out.txt")`)))).ok).toBe(true)
    const restored = await Effect.runPromise(runtime.experimental.restore(CodeMode.toBytes(await Effect.runPromise(session.save())), { extensions }))
    const second = await Effect.runPromise(provide(restored.eval(`const written = await out.write(part); return { whole: await whole.text(), part: await part.text(), written, out: await out.text() }`)))
    expect(second).toMatchObject({ ok: true, value: { whole: "abcdefghij", part: "fgh", written: 3, out: "fgh" } })
  })

  test("supports non-REPL shadowing, deprecated Bun, TUI rows, and gated instructions", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "a.txt"), "hi")
    expect(await run(tmp.path, `const file = "x"; return [file, await Bun.file("a.txt").text()]`)).toEqual(["x", "hi"])
    const raw = await runRaw(
      tmp.path,
      `const unused = file("unused.txt")
      await file("a.txt").text(); try { await file("missing.txt").text() } catch {}
      await file("b.txt").write(file("a.txt")); await file("b.txt").append("!"); await file("b.txt").delete()
      return unused.path`,
    )
    expect(raw.metadata?.error).toBeUndefined()
    expect(raw.output.toolCalls).toEqual([
      { tool: "read", status: "completed", input: { path: "a.txt" } },
      { tool: "read", status: "error", input: { path: "missing.txt" } },
      { tool: "write", status: "completed", input: { path: "b.txt", from: "a.txt" } },
      { tool: "write", status: "completed", input: { path: "b.txt" } },
      { tool: "delete", status: "completed", input: { path: "b.txt" } },
    ])
    const enabled = await Effect.runPromise(readInitial(Instructions.combine([CodeModeInstructions.make({ tools: [] }), CodeModeFile.instructions(true)])))
    expect(enabled.text).toContain("file(path: string): FileRef // lazy; supports ~, machine:path, fetch body")
    expect(enabled.text).not.toMatch(/Bun\.(file|write|Glob)|file\.glob|ArrayBuffer/)
    expect((await Effect.runPromise(readInitial(CodeModeFile.instructions(false)))).text).toBe("")
  })
})

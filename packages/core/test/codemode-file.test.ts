import { describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { pathToFileURL } from "url"
import { CodeMode } from "@opencode/codemode"
import { CodeModeDiffs } from "@opencode/core/codemode/diffs"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { CodeModeFetch } from "@opencode/core/codemode/fetch"
import { CodeModeFile } from "@opencode/core/codemode/file"
import { CodeModeInstructions } from "@opencode/core/codemode/instructions"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Environment } from "@opencode/core/environment/index"
import { Instructions } from "@opencode/core/instructions/index"
import { Permission } from "@opencode/core/permission"
import { Tool } from "@opencode/core/tool"
import { execute } from "@opencode/core/tool/runtime"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { Context, Effect, Stream } from "effect"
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

const failure = `const failure = async (fn) => {
  try { await fn(); return null }
  catch (e) { return { name: e.name, code: e.code, errno: e.errno, syscall: e.syscall, path: e.path, message: e.message } }
}`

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
    const url = pathToFileURL(urlPath).href
    const raw = await runRaw(
      tmp.path,
      `const f = file("never.txt")
      const bad = [undefined, null, 123, {}, "", new URL("https://example.com/a")].map((v) => {
        try { file(v); return null } catch (e) { return e.name }
      })
      return {
        paths: [f.path, f.slice(0, 4).path, file(${JSON.stringify(url)}).path, file(new URL(${JSON.stringify(url)})).path],
        keys: Object.keys(f).sort(),
        hasGlob: "glob" in file,
        bad,
      }`,
      permissionService(record),
      services,
    )
    expect(raw.metadata?.error).toBeUndefined()
    expect(JSON.parse(raw.output.output)).toEqual({
      paths: ["never.txt", "never.txt", urlPath, urlPath],
      keys: ["append", "bytes", "delete", "exists", "json", "path", "slice", "stat", "text", "write"],
      hasGlob: false,
      bad: ["TypeError", "TypeError", "TypeError", "TypeError", "TypeError", "TypeError"],
    })
    expect([asked, ops, raw.output.toolCalls]).toEqual([[], [], []])
  })

  test("write, append, and delete do not require read permission", async () => {
    await using tmp = await tmpdir()
    const actions: Array<string> = []
    const denyRead = {
      assert: (input: Permission.AssertInput) => {
        actions.push(input.action)
        if (input.action === "read")
          return Effect.fail(new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources }))
        return Effect.void
      },
    }
    const result = await run(
      tmp.path,
      `const w = await file("out.txt").write("one\\n")
      const a = await file("out.txt").append("two\\n")
      await file("out.txt").delete()
      return [w, a]`,
      permissionService(denyRead),
      codeModeServices(tmp.path, denyRead),
    )
    expect(result).toEqual([4, 4])
    expect(actions).toEqual(["edit", "edit", "edit"])
  })

  test("reads text, json, bytes, exists, and plain-JSON stat", async () => {
    await using tmp = await tmpdir()
    await Promise.all([
      Bun.write(path.join(tmp.path, "bom.txt"), "\uFEFFhello"),
      Bun.write(path.join(tmp.path, "ok.json"), '{"n":42}'),
      Bun.write(path.join(tmp.path, "bad.json"), "{nope"),
      Bun.write(path.join(tmp.path, "raw.bin"), new Uint8Array([0, 1, 255])),
      fs.mkdir(path.join(tmp.path, "dir")),
    ])
    const result = await run(
      tmp.path,
      `${failure}
      const b = await file("raw.bin").bytes()
      const st = await file("ok.json").stat()
      return {
        text: await file("bom.txt").text(),
        json: await file("ok.json").json(),
        badJson: (await failure(() => file("bad.json").json())).name,
        bytes: [b instanceof Uint8Array, b.constructor.name, typeof Buffer !== "undefined" && Buffer.isBuffer(b), [...b]],
        missing: await failure(() => file("nope.txt").text()),
        dirErr: await failure(() => file("dir").text()),
        exists: [await file("ok.json").exists(), await file("dir").exists(), await file("nope.txt").exists()],
        statKeys: Object.keys(st).sort(),
        st,
        dirType: (await file("dir").stat()).type,
        missingStat: await file("nope.txt").stat(),
      }`,
    )
    expect(result.text).toBe("hello")
    expect(result.json).toEqual({ n: 42 })
    expect(result.badJson).toBe("SyntaxError")
    expect(result.bytes).toEqual([true, "Uint8Array", false, [0, 1, 255]])
    expect(result.missing).toMatchObject({ code: "ENOENT", syscall: "open", path: "nope.txt" })
    expect(typeof result.missing.errno).toBe("number")
    expect(result.dirErr).toMatchObject({ code: "EISDIR", syscall: "open", path: "dir" })
    expect(result.exists).toEqual([true, false, false])
    expect(result.statKeys).toEqual(["mtimeMs", "size", "type"])
    expect(result.st).toMatchObject({ type: "file", size: 8 })
    expect(typeof result.st.mtimeMs).toBe("number")
    expect(result.dirType).toBe("directory")
    expect(result.missingStat).toBeNull()
  })

  // Windows requires elevated privileges or Developer Mode to create symlinks.
  test.skipIf(process.platform === "win32")("exists and stat follow valid symlinks and report dangling ones", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "target.txt"), "abcdef")
    await fs.mkdir(path.join(tmp.path, "folder"))
    await Promise.all([
      fs.symlink(path.join(tmp.path, "target.txt"), path.join(tmp.path, "link.txt")),
      fs.symlink(path.join(tmp.path, "folder"), path.join(tmp.path, "link-dir")),
      fs.symlink(path.join(tmp.path, "gone.txt"), path.join(tmp.path, "dangling.txt")),
    ])
    const result = await run(
      tmp.path,
      `return {
        exists: [await file("link.txt").exists(), await file("link-dir").exists(), await file("dangling.txt").exists()],
        link: await file("link.txt").stat(),
        linkDir: (await file("link-dir").stat()).type,
        dangling: (await file("dangling.txt").stat()).type,
      }`,
    )
    expect(result.exists).toEqual([true, false, false])
    expect(result.link).toMatchObject({ type: "file", size: 6 })
    expect([result.linkDir, result.dangling]).toEqual(["directory", "symlink"])
  })

  test("slice clamps at read time, composes when nested, and rejects mutations", async () => {
    await using tmp = await tmpdir()
    const result = await run(
      tmp.path,
      `${failure}
      const f = file("grow.txt")
      const wide = f.slice(0, 100)
      const tail = f.slice(-4)
      await f.write("01234")
      const first = [await wide.text(), await tail.text()]
      await f.write("0123456789")
      return {
        first,
        second: [
          await wide.text(),
          await tail.text(),
          await f.slice(2, 8).slice(-3, -1).text(),
          await f.slice(-4).slice(1, 3).text(),
          await f.slice(5, 2).text(),
          await f.slice(2, 5).exists(),
          (await f.slice(2, 5).stat()).size,
        ],
        bad: [
          (await failure(() => f.slice(0, 2).write("x"))).name,
          (await failure(() => f.slice(0, 2).append("x"))).name,
          (await failure(() => f.slice(0, 2).delete())).name,
          (await failure(() => f.slice().write("x"))).name,
          (await failure(() => file("missing.txt").slice(5, 2).text())).code,
        ],
        intact: await f.text(),
      }`,
    )
    expect(result.first).toEqual(["01234", "1234"])
    expect(result.second).toEqual(["0123456789", "6789", "56", "78", "", true, 10])
    expect(result.bad).toEqual(["TypeError", "TypeError", "TypeError", "TypeError", "ENOENT"])
    expect(result.intact).toBe("0123456789")
  })

  test("write, append, and delete handle all sources, stream FileRef, self-copy, and skip big diffs", async () => {
    await using tmp = await tmpdir()
    await fs.mkdir(path.join(tmp.path, "dir"))
    await Promise.all([
      Bun.write(path.join(tmp.path, "src.txt"), "0123456789"),
      Bun.write(path.join(tmp.path, "empty.txt"), ""),
      Bun.write(path.join(tmp.path, "big.txt"), "old"),
      Bun.write(path.join(tmp.path, "gone.txt"), "bye"),
    ])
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
          await file("nested/a/str.txt").write("hello"),
          await file("u8.bin").write(new Uint8Array([1, 2, 3])),
          await file("ab.bin").write(new Uint8Array([4, 5]).buffer),
          await file("deep/copy.txt").write(file("src.txt")),
          await file("slice.txt").write(file("src.txt").slice(2, 6)),
          await file("zero.txt").write(file("src.txt").slice(5, 2)),
          await file("src.txt").write(file("src.txt")),
          await file("src.txt").write(file("src.txt").slice(1, 5)),
          await file("src.txt").append(file("src.txt")),
          await file("empty.txt").append(file("empty.txt")),
          await file("resp.txt").write(await fetch(${JSON.stringify(server.url.href)})),
          await file("big.txt").write(${JSON.stringify(big)}),
          await file("logs/sub/out.log").append("line1\\n"),
          await file("logs/sub/out.log").append(file("slice.txt")),
        ]
        await file("gone.txt").delete()
        return {
          counts,
          errors: [
            (await failure(() => file("dir").write("x"))).code,
            (await failure(() => file("dir").append("x"))).code,
            (await failure(() => file("dir").delete())).code,
            (await failure(() => file("missing.txt").delete())).code,
            (await failure(() => file("bad.txt").write(123))).name,
          ],
        }`,
        allowAll,
        services,
      )
      expect(raw.metadata?.error).toBeUndefined()
      expect(JSON.parse(raw.output.output)).toEqual({
        counts: [5, 3, 2, 10, 4, 0, 10, 4, 4, 0, 9, big.length, 6, 4],
        errors: ["EISDIR", "EISDIR", "EISDIR", "ENOENT", "TypeError"],
      })
      expect(await Bun.file(path.join(tmp.path, "nested/a/str.txt")).text()).toBe("hello")
      expect([...(await Bun.file(path.join(tmp.path, "u8.bin")).bytes())]).toEqual([1, 2, 3])
      expect([...(await Bun.file(path.join(tmp.path, "ab.bin")).bytes())]).toEqual([4, 5])
      expect(await Bun.file(path.join(tmp.path, "deep/copy.txt")).text()).toBe("0123456789")
      expect(await Bun.file(path.join(tmp.path, "slice.txt")).text()).toBe("2345")
      expect(await Bun.file(path.join(tmp.path, "zero.txt")).text()).toBe("")
      expect(await Bun.file(path.join(tmp.path, "src.txt")).text()).toBe("12341234")
      expect(await Bun.file(path.join(tmp.path, "resp.txt")).text()).toBe("from-http")
      expect(await Bun.file(path.join(tmp.path, "logs/sub/out.log")).text()).toBe("line1\n2345")
      expect(await Bun.file(path.join(tmp.path, "gone.txt")).exists()).toBe(false)
      expect(raw.metadata?.files).toContainEqual({ file: "gone.txt", status: "deleted" })
      // Empty slice and empty self-append never open a stream; copies and big writes skip files.read.
      expect(streamed).toEqual(["src.txt", "src.txt", "src.txt", "src.txt", "slice.txt"])
      expect(reads).not.toContain("big.txt")
      expect(reads).not.toContain("src.txt")
    } finally {
      await server.stop(true)
    }
  })

  test("writeStream fallback stages through a temp file and cleans up on mid-stream failure", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "a.txt"), "0123456789")
    await Bun.write(path.join(tmp.path, "src.txt"), "abcdef")
    const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
      writeStream: undefined,
      stream: (target, options) =>
        path.basename(target) === "src.txt"
          ? Stream.make(Buffer.from("abc")).pipe(
              Stream.concat(Stream.fail(new Environment.Failed({ path: target, cause: new Error("boom") }))),
            )
          : files.stream!(target, options),
    }))
    const result = await run(
      tmp.path,
      `${failure}
      const sliced = await file("a.txt").write(file("a.txt").slice(3, 7))
      const failed = await failure(() => file("a.txt").write(file("src.txt")))
      return { sliced, message: failed.message }`,
      allowAll,
      services,
    )
    expect(result).toEqual({ sliced: 4, message: "boom" })
    expect(await Bun.file(path.join(tmp.path, "a.txt")).text()).toBe("3456")
    expect((await fs.readdir(tmp.path)).filter((name) => name.startsWith(".opencode-copy-"))).toEqual([])
  })

  test("append(FileRef) stats the destination once inside appendStream across many chunks", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "src.txt"), "12345")
    await Bun.write(path.join(tmp.path, "dst.txt"), "0")
    const dstStats: Array<string> = []
    const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
      stat: (target) => {
        if (path.basename(target) === "dst.txt") dstStats.push(target)
        return files.stat(target)
      },
      stream: () => Stream.fromIterable(["1", "2", "3", "4", "5"].map((c) => Buffer.from(c))),
    }))
    const written = await run(tmp.path, `return await file("dst.txt").append(file("src.txt"))`, allowAll, services)
    expect(written).toBe(5)
    expect(await Bun.file(path.join(tmp.path, "dst.txt")).text()).toBe("012345")
    // One stat in copy() to reject directories and detect status, plus one inside FileMutation.appendStream (not 5).
    expect(dstStats).toHaveLength(2)
  })

  test("fetch streams file() across 307 redirects, keeps Bun.file(), and validates before reading", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "payload.json"), '{"hello":"world"}')
    const asked: Array<string> = []
    const stats: Array<string> = []
    const record = {
      assert: (input: Permission.AssertInput) => Effect.sync(() => void asked.push(input.action)),
      assertNotDenied: () => Effect.void,
    }
    const services = codeModeServices(tmp.path, record, undefined, (files) => ({
      stat: (target) => (stats.push(target), files.stat(target)),
    }))
    const preflight = await run(
      tmp.path,
      `${failure}
      return [
        (await failure(() => fetch("file:///etc/passwd", { method: "POST", body: file("payload.json") }))).message,
        (await failure(() => fetch("https://example.com", { method: "POST", body: file("payload.json"), signal: "bad" }))).name,
        (await failure(() => fetch("https://u:p@example.com", { method: "POST", body: file("payload.json") }))).name,
      ]`,
      permissionService(record),
      services,
    )
    expect(preflight).toEqual(["fetch cannot be used for filesystem access.", "TypeError", "TypeError"])
    expect([asked, stats]).toEqual([[], []])

    const seen: Array<{ path: string; type: string | null; length: string | null; body: string }> = []
    const server = Bun.serve({
      port: 0,
      async fetch(req) {
        const url = new URL(req.url)
        seen.push({
          path: url.pathname,
          type: req.headers.get("content-type"),
          length: req.headers.get("content-length"),
          body: await req.text(),
        })
        if (url.pathname === "/redir") return new Response(null, { status: 307, headers: { location: "/final" } })
        return new Response("ok")
      },
    })
    try {
      const base = server.url.href.replace(/\/$/, "")
      const bad = await run(
        tmp.path,
        `${failure}
        await fetch("${base}/redir", { method: "POST", body: file("payload.json") })
        await fetch("${base}/slice", { method: "POST", body: file("payload.json").slice(2, 7) })
        await fetch("${base}/bun", { method: "POST", body: Bun.file("payload.json") })
        return { message: (await failure(() => fetch("${base}/bad", { method: "POST", body: { nope: 1 } }))).message }`,
      )
      const type = "application/json;charset=utf-8"
      expect(seen).toEqual([
        { path: "/redir", type, length: "17", body: '{"hello":"world"}' },
        { path: "/final", type, length: "17", body: '{"hello":"world"}' },
        { path: "/slice", type, length: "5", body: "hello" },
        { path: "/bun", type, length: "17", body: '{"hello":"world"}' },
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
    expect(
      (
        await Effect.runPromise(
          provide(session.eval(`const whole = file("data.txt"); const part = whole.slice(2, 8).slice(-3); const out = file("out.txt")`)),
        )
      ).ok,
    ).toBe(true)

    const saved = CodeMode.toBytes(await Effect.runPromise(session.save()))
    const restored = await Effect.runPromise(runtime.experimental.restore(saved, { extensions }))
    const second = await Effect.runPromise(
      provide(
        restored.eval(
          `const written = await out.write(part)
          return { whole: await whole.text(), part: await part.text(), written, out: await out.text() }`,
        ),
      ),
    )
    expect(second).toMatchObject({ ok: true, value: { whole: "abcdefghij", part: "fgh", written: 3, out: "fgh" } })
  })

  test("supports non-REPL shadowing, deprecated Bun, TUI rows, and gated instructions", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "a.txt"), "hi")
    expect(await run(tmp.path, `const file = "x"; return [file, await Bun.file("a.txt").text()]`)).toEqual(["x", "hi"])

    const raw = await runRaw(
      tmp.path,
      `const unused = file("unused.txt")
      await file("a.txt").text()
      try { await file("missing.txt").text() } catch {}
      await file("b.txt").write(file("a.txt"))
      await file("b.txt").append("!")
      await file("b.txt").delete()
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

    const enabled = await Effect.runPromise(
      readInitial(Instructions.combine([CodeModeInstructions.make({ tools: [] }), CodeModeFile.instructions(true)])),
    )
    expect(enabled.text).toContain("file(path: string): FileRef // lazy; supports ~, machine:path, fetch body")
    expect(enabled.text).not.toMatch(/Bun\.(file|write|Glob)|file\.glob|ArrayBuffer/)
    expect((await Effect.runPromise(readInitial(CodeModeFile.instructions(false)))).text).toBe("")
  })
})

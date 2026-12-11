import fs from "node:fs/promises"
import path from "node:path"
import { describe, expect } from "bun:test"
import { Effect, Fiber, Layer, Sink, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { AppNodeBuilder } from "../src/effect/app-node-builder"
import { EnvironmentHost } from "../src/environment/host"
import { Location } from "../src/location"
import { AbsolutePath } from "../src/schema"
import { location } from "./fixture/location"
import { Ripgrep } from "../src/ripgrep"
import { RipgrepBinary } from "../src/ripgrep/binary"
import { ProviderError } from "@opencode/schema/workspace"
import { Link } from "../src/machine/link"
import { Workspace } from "../src/workspace"
import {
  Environment,
  EnvironmentDriver,
  execDefaults,
  execSpawnToFile,
  Failed,
  makeFiles,
  makeLocalDriver,
  makeMemoryDriver,
  NotFound,
  typeFollowing,
} from "../src/environment/index"
import { closeStagedFile } from "../src/environment/local"
import { tmpdir, tmpdirScoped } from "./fixture/tmpdir"
import { environmentConformance } from "./lib/environment-conformance"
import { it } from "./lib/effect"

describe("typeFollowing", () => {
  it.effect("follows symlinks without changing stat semantics", () =>
    Effect.gen(function* () {
      const driver = makeMemoryDriver()
      const files = makeFiles(driver)
      yield* files.mkdir("/directory")
      yield* files.write("/file", new Uint8Array())
      yield* driver.symlink("/directory", "/directory-link")
      yield* driver.symlink("/file", "/file-link")
      yield* driver.symlink("/missing", "/dangling-link")

      expect(yield* typeFollowing(files, "/directory-link")).toBe("directory")
      expect(yield* typeFollowing(files, "/file-link")).toBe("file")
      expect(yield* typeFollowing(files, "/dangling-link").pipe(Effect.flip)).toBeInstanceOf(NotFound)
    }),
  )
})

describe("makeMemoryDriver", () => {
  it.effect("rejects negative and non-integer read ranges with Failed", () =>
    Effect.gen(function* () {
      const files = makeFiles(makeMemoryDriver())
      yield* files.write("/sample.txt", new TextEncoder().encode("hello"))

      for (const range of [
        { offset: -1, length: 4 },
        { offset: 0, length: -1 },
        { offset: Number.NaN, length: 4 },
        { offset: 0, length: Number.POSITIVE_INFINITY },
      ]) {
        const err = yield* files.read("/sample.txt", range).pipe(Effect.flip)
        expect(err).toBeInstanceOf(Failed)
      }
    }),
  )

  it.effect("preserves root on remove('/') while deleting children and refuses move('/')", () =>
    Effect.gen(function* () {
      const files = makeFiles(makeMemoryDriver())
      yield* files.write("/dir/nested.txt", new TextEncoder().encode("hi"))
      yield* files.write("/top.txt", new TextEncoder().encode("yo"))

      yield* files.remove("/")
      expect((yield* files.stat("/")).type).toBe("directory")
      expect(yield* files.list("/")).toEqual([])
      expect(yield* files.stat("/top.txt").pipe(Effect.flip)).toBeInstanceOf(NotFound)
      expect(yield* files.stat("/dir/nested.txt").pipe(Effect.flip)).toBeInstanceOf(NotFound)

      expect(yield* files.move("/", "/elsewhere").pipe(Effect.flip)).toBeInstanceOf(Failed)
    }),
  )
})

describe("Environment.make path defaults", () => {
  it.effect("defaults non-local drivers to path.posix", () =>
    Effect.sync(() => {
      const remote = Environment.make(Environment.ID.make("remote"), makeMemoryDriver())
      expect(remote.local).toBe(false)
      expect(remote.path).toBe(path.posix)

      const winRemote = Environment.make(Environment.ID.make("win-remote"), {
        spawner: makeMemoryDriver().spawner,
        options: { path: path.win32 },
      })
      expect(winRemote.path).toBe(path.win32)

      const local = Environment.make(Environment.ID.make("local-test"), makeMemoryDriver(), { local: true })
      expect(local.local).toBe(true)
      expect(local.path).toBe(path)
    }),
  )
})

describe("readAhead", () => {
  // A file of `size` bytes whose byte at offset i is i % 251, read with a delay so reads overlap.
  const file = (size: number) => {
    const reads: Array<{ offset: number; length: number }> = []
    const state = { inFlight: 0, most: 0, bytes: 0, mostBytes: 0 }
    const read = (offset: number, length: number) =>
      Effect.gen(function* () {
        reads.push({ offset, length })
        state.most = Math.max(state.most, ++state.inFlight)
        state.mostBytes = Math.max(state.mostBytes, (state.bytes += length))
        yield* Effect.sleep("5 millis")
        state.inFlight--
        state.bytes -= length
        const end = Math.min(size, offset + length)
        return Uint8Array.from({ length: Math.max(0, end - offset) }, (_, i) => (offset + i) % 251)
      })
    return { reads, state, read }
  }
  const KiB = 1024
  const MiB = 1024 * KiB

  it.live("reads a small chunk first, doubles up to 4 MiB, keeps three in flight and emits in order", () =>
    Effect.gen(function* () {
      const { reads, state, read } = file(20 * MiB)
      const chunks = yield* Stream.runCollect(Environment.readAhead({ offset: 100, bytesToRead: 10 * MiB }, read))
      const bytes = Buffer.concat(chunks)
      expect(bytes.length).toBe(10 * MiB)
      expect(bytes.every((byte, i) => byte === (100 + i) % 251)).toBe(true)
      expect(reads.map((range) => range.length)).toEqual([
        256 * KiB,
        512 * KiB,
        MiB,
        2 * MiB,
        4 * MiB,
        10 * MiB - (256 * KiB + 512 * KiB + 7 * MiB),
      ])
      expect(state.most).toBe(3)
    }),
  )

  it.live("keeps the bytes in flight within a cap by reading less at once", () =>
    Effect.gen(function* () {
      const { reads, state, read } = file(20 * MiB)
      const chunks = yield* Stream.runCollect(Environment.readAhead({ offset: 0, bytesToRead: 6 * MiB }, read, 4 * MiB))
      expect(Buffer.concat(chunks).length).toBe(6 * MiB)
      expect(reads.map((range) => range.length)).toEqual([256 * KiB, 512 * KiB, MiB, MiB, MiB, MiB, MiB, 256 * KiB])
      expect(state.most).toBe(3)
      expect(state.mostBytes).toBe(3 * MiB)
    }),
  )

  it.live("ends at the first short read", () =>
    Effect.gen(function* () {
      const { reads, read } = file(300 * KiB)
      const chunks = yield* Stream.runCollect(Environment.readAhead(undefined, read))
      expect(Buffer.concat(chunks).length).toBe(300 * KiB)
      expect(reads.length).toBeLessThanOrEqual(4)
    }),
  )

  it.live("reads no further ahead of the consumer than the reads in flight", () =>
    Effect.gen(function* () {
      const { reads, read } = file(100 * MiB)
      yield* Environment.readAhead({ offset: 0, bytesToRead: 100 * MiB }, read).pipe(Stream.take(1), Stream.runDrain)
      expect(reads.length).toBeLessThanOrEqual(4)
    }),
  )
})

describe("no execution plane", () => {
  it.effect("fails spawn with a typed location error", () =>
    Effect.gen(function* () {
      const error = yield* EnvironmentHost.unavailableSpawner
        .spawn(ChildProcess.make("echo", ["hello"]))
        .pipe(Effect.flip)

      expect(error._tag).toBe("PlatformError")
      expect(error.message).toContain("location has no execution plane")
    }),
  )

  it.effect("omits local and search capabilities on a bare host environment", () =>
    Effect.sync(() => {
      const bare = Environment.bare()
      expect(bare.local).toBe(false)
      expect(bare.available).toBe(false)
      expect(bare.path).toBe(path.posix)
      expect(bare.rg).toBeUndefined()
      expect(bare.home).toBeUndefined()
    }),
  )

  it.effect("keeps bare host capability false even when ChildProcessSpawner is wrapped", () =>
    Effect.gen(function* () {
      const wrapped = ChildProcessSpawner.make((command) => EnvironmentHost.unavailableSpawner.spawn(command))
      const layer = AppNodeBuilder.build(Environment.node, [
        EnvironmentHost.node.replace(EnvironmentHost.unavailableLayer),
        CrossSpawnSpawner.node.replace(Layer.succeed(ChildProcessSpawner.ChildProcessSpawner, wrapped)),
        Location.node.replace(
          Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/") }))),
        ),
      ])
      const env = yield* Environment.Service.pipe(Effect.provide(layer))
      expect(env.id).toBe(Environment.localID)
      expect(env.local).toBe(false)
      expect(env.available).toBe(false)
      expect(env.spawner).toBe(wrapped)
      expect(env.path).toBe(path.posix)
      expect(env.rg).toBeUndefined()
      expect(env.home).toBeUndefined()
    }),
  )

  it.effect("always resolves path in Environment.make and omits rg and home on Environment.unavailable", () =>
    Effect.sync(() => {
      expect(Environment.make(Environment.ID.make("default"), makeMemoryDriver()).path).toBe(path.posix)
      expect(Environment.make(Environment.ID.make("local"), makeMemoryDriver(), { local: true }).path).toBe(path)
      expect(Environment.make(Environment.ID.make("posix"), makeMemoryDriver(), { path: path.posix }).path).toBe(
        path.posix,
      )
      const wrkDefault = Environment.workspace(Workspace.ID.make("wrk_path"), makeMemoryDriver())
      expect(wrkDefault.path).toBe(path.posix)
      expect(wrkDefault.shell).toBe("sh")
      expect(wrkDefault.rg).toBeDefined()

      const wrkCustom = Environment.workspace(Workspace.ID.make("wrk_custom"), {
        ...makeMemoryDriver(),
        options: { shell: "/bin/dash", rg: undefined },
      })
      expect(wrkCustom.shell).toBe("/bin/dash")
      expect(wrkCustom.rg).toBeUndefined()

      // `{ shell: undefined }` must never fall back to the host user's shell inside a sandbox.
      const wrkDefaultShell = Environment.workspace(Workspace.ID.make("wrk_default_shell"), {
        ...makeMemoryDriver(),
        options: { shell: undefined },
      })
      expect(wrkDefaultShell.shell).toBe("sh")

      const gone = Environment.unavailable(Environment.ID.make("gone"), new Error("gone"))
      expect(gone.available).toBe(false)
      expect(gone.path).toBe(path.posix)
      expect(gone.rg).toBeUndefined()
      expect(gone.home).toBeUndefined()
    }),
  )
})

describe("ripgrep environment", () => {
  it.effect("uses environment.rg instead of the host binary path on remote workspaces", () =>
    Effect.gen(function* () {
      const spawned: ChildProcess.Command[] = []
      const remote = Environment.workspace(Workspace.ID.make("wrk_rg_test"), {
        spawner: ChildProcessSpawner.make((command) =>
          Effect.sync(() => {
            spawned.push(command)
            return makeHandle({
              pid: ProcessId(1),
              exitCode: Effect.succeed(ExitCode(1)),
              isRunning: Effect.succeed(false),
              kill: () => Effect.void,
              stdin: Sink.drain,
              stdout: Stream.empty,
              stderr: Stream.empty,
              all: Stream.empty,
              getInputFd: () => Sink.drain,
              getOutputFd: () => Stream.empty,
              unref: Effect.succeed(Effect.void),
            })
          }),
        ),
      })
      const layer = AppNodeBuilder.build(Ripgrep.node, [
        RipgrepBinary.node.replace(
          Layer.succeed(
            RipgrepBinary.Service,
            RipgrepBinary.Service.of({
              filepath: Effect.succeed("/host/bin/rg"),
              installed: Effect.succeed("/host/bin/rg"),
            }),
          ),
        ),
      ])
      const matches = yield* Effect.flatMap(Ripgrep.Service, (rg) =>
        rg.grep({ environment: remote, cwd: "/workspace", pattern: "needle", limit: 10 }),
      ).pipe(Effect.provide(layer))
      expect(matches).toEqual([])
      expect(spawned).toHaveLength(1)
      expect(ChildProcess.isStandardCommand(spawned[0]) && spawned[0].command).toBe("rg")
    }),
  )

  it.effect("refuses search on local environments when rg is unset", () =>
    Effect.gen(function* () {
      const env = Environment.make(Environment.localID, makeMemoryDriver(), { local: true })
      const layer = AppNodeBuilder.build(Ripgrep.node, [
        RipgrepBinary.node.replace(
          Layer.succeed(
            RipgrepBinary.Service,
            RipgrepBinary.Service.of({
              filepath: Effect.succeed("/host/bin/rg"),
              installed: Effect.succeed("/host/bin/rg"),
            }),
          ),
        ),
      ])
      const error = yield* Effect.flatMap(Ripgrep.Service, (rg) =>
        rg.grep({ environment: env, cwd: "/workspace", pattern: "needle", limit: 10 }),
      ).pipe(Effect.provide(layer), Effect.flip)
      expect(error.message).toBe("Search is not available on local yet.")
    }),
  )

  it.effect("refuses search on workspaces that explicitly set rg to undefined", () =>
    Effect.gen(function* () {
      const remote = Environment.workspace(Workspace.ID.make("wrk_no_rg"), {
        ...makeMemoryDriver(),
        options: { rg: undefined },
      })
      const layer = AppNodeBuilder.build(Ripgrep.node, [
        RipgrepBinary.node.replace(
          Layer.succeed(
            RipgrepBinary.Service,
            RipgrepBinary.Service.of({
              filepath: Effect.succeed("/host/bin/rg"),
              installed: Effect.succeed("/host/bin/rg"),
            }),
          ),
        ),
      ])
      const error = yield* Effect.flatMap(Ripgrep.Service, (rg) =>
        rg.grep({ environment: remote, cwd: "/workspace", pattern: "needle", limit: 10 }),
      ).pipe(Effect.provide(layer), Effect.flip)
      expect(error.message).toBe("Search is not available on wrk_no_rg yet.")
    }),
  )

})

describe("EnvironmentDriver.isTransientLinkFailure", () => {
  it.effect("classifies direct and wrapped transient link failures recursively", () =>
    Effect.sync(() => {
      const closed = new Link.Closed()
      const wrapped = new ProviderError({ message: "dropped", cause: closed })
      const nested = new ProviderError({ message: "outer", cause: wrapped })
      const transientFailed = new Failed({ path: "/a", cause: closed, transient: true })
      const wrappedTransientFailed = new ProviderError({ message: "outer", cause: transientFailed })
      const nonTransientFailed = new Failed({ path: "/a", cause: new Error("EACCES") })
      const nonTransientProvider = new ProviderError({
        message: "auth",
        cause: new Error("invalid token"),
      })

      expect(EnvironmentDriver.isTransientLinkFailure(closed)).toBe(true)
      expect(EnvironmentDriver.isTransientLinkFailure(wrapped)).toBe(true)
      expect(EnvironmentDriver.isTransientLinkFailure(nested)).toBe(true)
      expect(EnvironmentDriver.isTransientLinkFailure(transientFailed)).toBe(true)
      expect(EnvironmentDriver.isTransientLinkFailure(wrappedTransientFailed)).toBe(true)
      expect(EnvironmentDriver.isTransientLinkFailure(nonTransientFailed)).toBe(false)
      expect(EnvironmentDriver.isTransientLinkFailure(nonTransientProvider)).toBe(false)
      expect(EnvironmentDriver.isTransientLinkFailure(new Error("boom"))).toBe(false)
      expect(EnvironmentDriver.isTransientLinkFailure(null)).toBe(false)
    }),
  )
})

describe("localFiles", () => {
  it.live("clamps oversized range lengths and past-EOF offsets on non-empty and empty files", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const target = path.join(tmp.path, "sample.txt")
      const empty = path.join(tmp.path, "empty.txt")
      yield* Environment.localFiles.write(target, new TextEncoder().encode("0123456789"))
      yield* Environment.localFiles.write(empty, new Uint8Array(0))

      const clamped = yield* Environment.localFiles.read(target, { offset: 4, length: Number.MAX_SAFE_INTEGER })
      expect(new TextDecoder().decode(clamped.bytes)).toBe("456789")
      expect(clamped.info.size).toBe(10)

      const pastEnd = yield* Environment.localFiles.read(target, {
        offset: Number.MAX_SAFE_INTEGER,
        length: Number.MAX_SAFE_INTEGER,
      })
      expect(pastEnd.bytes.byteLength).toBe(0)
      expect(pastEnd.info.size).toBe(10)

      const emptyFromZero = yield* Environment.localFiles.read(empty, { offset: 0, length: Number.MAX_SAFE_INTEGER })
      expect(emptyFromZero.bytes.byteLength).toBe(0)
      expect(emptyFromZero.info.size).toBe(0)

      const emptyPastEnd = yield* Environment.localFiles.read(empty, {
        offset: Number.MAX_SAFE_INTEGER,
        length: Number.MAX_SAFE_INTEGER,
      })
      expect(emptyPastEnd.bytes.byteLength).toBe(0)
      expect(emptyPastEnd.info.size).toBe(0)
    }),
  )

  it.live("rejects negative and non-integer read ranges with Failed", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const target = path.join(tmp.path, "sample.txt")
      yield* Environment.localFiles.write(target, new TextEncoder().encode("hello"))

      for (const range of [
        { offset: -1, length: 4 },
        { offset: 0, length: -1 },
        { offset: Number.NaN, length: 4 },
        { offset: 0, length: Number.POSITIVE_INFINITY },
      ]) {
        const err = yield* Environment.localFiles.read(target, range).pipe(Effect.flip)
        expect(err).toBeInstanceOf(Failed)
      }
    }),
  )

  const posixTest = process.platform === "win32" ? it.live.skip : it.live

  posixTest("strips setuid, setgid and sticky bits from a replaced file while keeping its permissions", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const target = path.join(tmp.path, "script.sh")
      yield* Effect.promise(async () => {
        await fs.writeFile(target, "old")
        await fs.chmod(target, 0o7755)
      })
      expect((yield* Effect.promise(() => fs.stat(target))).mode & 0o7000).toBe(0o7000)
      yield* Environment.localFiles.writeStream!(target, Stream.make(new TextEncoder().encode("new")))
      const mode = (yield* Effect.promise(() => fs.stat(target))).mode
      expect(mode & 0o777).toBe(0o755)
      expect(mode & 0o7000).toBe(0)
    }),
  )

  it.live("removes the staged copy when the write cannot replace its target", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const target = path.join(tmp.path, "taken")
      yield* Effect.promise(() => fs.mkdir(target))
      const error = yield* Environment.localFiles.writeStream!(
        target,
        Stream.make(new TextEncoder().encode("data")),
      ).pipe(Effect.flip)
      expect(error).toBeInstanceOf(Failed)
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual(["taken"])
    }),
  )

  it.live("removes a staged copy whose handle cannot be closed", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const staged = path.join(tmp.path, ".opencode-copy-test.tmp")
      yield* Effect.promise(() => fs.writeFile(staged, "staged"))
      const closing = { close: () => Promise.reject(new Error("I/O error")) }
      yield* closeStagedFile(closing, staged, false)
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual([])

      // A staged copy already moved into place is never removed.
      yield* Effect.promise(() => fs.writeFile(staged, "moved"))
      yield* closeStagedFile(closing, staged, true)
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual([".opencode-copy-test.tmp"])
    }),
  )

  const linuxTest = process.platform === "linux" ? it.live : it.live.skip
  // Linux procfs files report st_size === 0 while yielding dynamic text on read.
  linuxTest("reads zero-size procfs pseudo-files with a byte range", () =>
    Effect.gen(function* () {
      const full = yield* Environment.localFiles.read("/proc/version", { offset: 0, length: 256 * 1024 })
      expect(full.info.size).toBe(0)
      expect(full.bytes.byteLength).toBeGreaterThan(0)
      expect(new TextDecoder().decode(full.bytes).startsWith("Linux ")).toBe(true)

      const prefix = yield* Environment.localFiles.read("/proc/version", { offset: 0, length: 5 })
      expect(new TextDecoder().decode(prefix.bytes)).toBe("Linux")
    }),
  )
})

describe("execSpawnToFile", () => {
  // execSpawnToFile targets POSIX sh on remote targets; Windows has no POSIX sh or signal exits.
  const posixTest = process.platform === "win32" ? it.live.skip : it.live

  const spawnToFile = Effect.gen(function* () {
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
    return execSpawnToFile(spawner, path.posix)
  }).pipe(Effect.provide(LayerNode.compile(CrossSpawnSpawner.node)))

  // The copier relies on GNU coreutils, as the rest of the exec fallback does.
  const gnuTest = process.platform === "linux" ? it.live : it.live.skip
  const capped = (limit: number) =>
    Effect.gen(function* () {
      const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
      return execSpawnToFile(spawner, path.posix, { limit, files: Environment.localFiles })
    }).pipe(Effect.provide(LayerNode.compile(CrossSpawnSpawner.node)))
  // The wrapper creates the file once it starts, after the spawn returns.
  const readFile = (file: string) => Effect.promise(() => fs.readFile(file, "utf8").catch(() => ""))

  gnuTest("stops the output file at its limit and keeps the output's end beside it while the command runs on", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const outputFile = path.join(tmp.path, "capped.out")
      const proc = yield* (yield* capped(8))({
        command: "sh",
        // Far more than one segment past the limit, then proof the command was not stopped by it.
        args: ["-c", 'printf "a\\nb\\nc\\nd\\ne\\n"; yes | head -c 4000000; echo done > finished; echo last'],
        cwd: tmp.path,
        env: {},
        outputFile,
      })
      expect(yield* proc.exit).toEqual({ code: 0 })
      expect(yield* readFile(outputFile)).toBe("a\nb\nc\nd\n")
      expect(yield* readFile(path.join(tmp.path, "finished"))).toBe("done\n")
      const tail = yield* proc.tail!.read(8)
      expect(tail?.size).toBe(10 + 4_000_000 + 5)
      expect(tail?.bytes).toHaveLength(50 * 1024)
      expect(tail?.bytes.toString("utf8")).toEndWith("y\ny\nlast\n")
      // The first segment and the last two remain, and the pipe is gone.
      expect((yield* Effect.promise(() => fs.readdir(tmp.path))).toSorted()).toEqual([
        "capped.out",
        "capped.out.tail-2097160.out",
        "capped.out.tail-3145736.out",
        "capped.out.tail-8.out",
        "finished",
      ])
      yield* proc.tail!.remove
      expect((yield* Effect.promise(() => fs.readdir(tmp.path))).toSorted()).toEqual(["capped.out", "finished"])
    }),
  )

  gnuTest("writes output to the file as it comes, before the command exits", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const outputFile = path.join(tmp.path, "live.out")
      const release = path.join(tmp.path, "release")
      const proc = yield* (yield* spawnToFile)({
        command: "sh",
        args: ["-c", 'printf ready; while [ ! -e "$1" ]; do sleep 0.05; done; echo " done"', "sh", release],
        cwd: tmp.path,
        env: {},
        outputFile,
      })
      const deadline = Date.now() + 10_000
      while ((yield* readFile(outputFile)) !== "ready") {
        expect(Date.now()).toBeLessThan(deadline)
        yield* Effect.sleep("20 millis")
      }
      yield* Effect.promise(() => fs.writeFile(release, ""))
      expect(yield* proc.exit).toEqual({ code: 0 })
      expect(yield* readFile(outputFile)).toBe("ready done\n")
    }),
  )

  gnuTest(
    "keeps the end of output past the limit when the command is killed or leaves a child holding its output",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const run = Effect.fnUntraced(function* (name: string, script: string) {
          const outputFile = path.join(tmp.path, name)
          const proc = yield* (yield* capped(8))({
            command: "sh",
            args: ["-c", script],
            cwd: tmp.path,
            env: {},
            outputFile,
          })
          const exit = yield* proc.exit
          const tail = yield* proc.tail!.read(8)
          return {
            exit,
            file: yield* readFile(outputFile),
            tail: tail && { ...tail, bytes: tail.bytes.toString("utf8") },
          }
        })
        expect(yield* run("killed.out", "printf 123456789FINAL; kill -TERM $$")).toEqual({
          exit: { code: null, signal: "SIGTERM" },
          file: "12345678",
          tail: { size: 14, bytes: "9FINAL" },
        })
        expect(yield* run("child.out", "printf 123456789FINAL; sleep 2 &")).toEqual({
          exit: { code: 0 },
          file: "12345678",
          tail: { size: 14, bytes: "9FINAL" },
        })
      }),
  )

  posixTest("writes output that fits its limit whole and keeps no segments", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const exact = path.join(tmp.path, "exact.out")
      const fits = yield* (yield* capped(8))({
        command: "printf",
        args: ["1234567\n"],
        cwd: tmp.path,
        env: {},
        outputFile: exact,
      })
      expect(yield* fits.exit).toEqual({ code: 0 })
      expect(yield* readFile(exact)).toBe("1234567\n")
      expect(yield* fits.tail!.read(8)).toBeUndefined()
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual(["exact.out"])
    }),
  )
  posixTest("writes merged output to a 0600 file, creating parent directories and passing the env", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const outputFile = path.join(tmp.path, "new dir", "sh big.out")
      const proc = yield* (yield* spawnToFile)({
        command: "sh",
        args: ["-c", "printf 'out:%s\\n' \"$GREETING\"; printf 'err\\n' >&2; exit 3"],
        cwd: tmp.path,
        env: { GREETING: "hi" },
        outputFile,
      })
      expect(proc.pid).toBeGreaterThan(0)
      expect(yield* proc.exit).toEqual({ code: 3 })
      expect(yield* Effect.promise(() => fs.readFile(outputFile, "utf8"))).toBe("out:hi\nerr\n")
      const info = yield* Effect.promise(() => fs.stat(outputFile))
      expect(info.mode & 0o777).toBe(0o600)
      expect((yield* Effect.promise(() => fs.stat(path.join(tmp.path, "new dir")))).mode & 0o777).toBe(0o700)
    }),
  )

  posixTest("refuses an output path that already exists, whether a file, a directory or a symlink", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const spawn = (outputFile: string) =>
        spawnToFile.pipe(
          Effect.flatMap((run) =>
            run({ command: "sh", args: ["-c", "echo never"], cwd: tmp.path, env: {}, outputFile }),
          ),
        )
      const existing = path.join(tmp.path, "existing")
      yield* Effect.promise(() => fs.writeFile(existing, "old"))
      expect((yield* (yield* spawn(existing)).exit).code).not.toBe(0)
      expect(yield* Effect.promise(() => fs.readFile(existing, "utf8"))).toBe("old")

      const directory = path.join(tmp.path, "taken")
      yield* Effect.promise(() => fs.mkdir(directory))
      const refused = yield* (yield* spawn(directory)).exit
      expect(refused.code).not.toBe(0)
      expect(refused.outputError).toMatch(/overwrite|existing|directory/i)
      expect((yield* Effect.promise(() => fs.stat(directory))).isDirectory()).toBe(true)

      const victim = path.join(tmp.path, "victim")
      const link = path.join(tmp.path, "link")
      yield* Effect.promise(() => fs.writeFile(victim, "keep"))
      yield* Effect.promise(() => fs.symlink(victim, link))
      expect((yield* (yield* spawn(link)).exit).code).not.toBe(0)
      expect(yield* Effect.promise(() => fs.readFile(victim, "utf8"))).toBe("keep")
    }),
  )

  posixTest("refuses a command whose name starts with a dash, which exec would read as an option", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const error = yield* (yield* spawnToFile)({
        command: "-echo",
        args: [],
        cwd: tmp.path,
        env: {},
        outputFile: path.join(tmp.path, "dash.out"),
      }).pipe(Effect.flip)
      expect(error.message).toContain('starts with "-"')
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual([])
    }),
  )

  posixTest("runs its wrapper under /bin/sh and, when present, /bin/dash", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const hasDash = yield* Effect.promise(() =>
        fs.stat("/bin/dash").then(
          () => true,
          () => false,
        ),
      )
      for (const shell of hasDash ? ["/bin/sh", "/bin/dash"] : ["/bin/sh"]) {
        const bin = path.join(tmp.path, path.basename(shell))
        yield* Effect.promise(() => fs.mkdir(bin, { recursive: true }))
        yield* Effect.promise(() => fs.symlink(shell, path.join(bin, "sh")))
        const outputFile = path.join(tmp.path, `${path.basename(shell)}.out`)
        const proc = yield* (yield* spawnToFile)({
          command: "echo",
          args: ["wrapped"],
          cwd: tmp.path,
          env: { PATH: `${bin}:${process.env.PATH}` },
          outputFile,
        })
        expect(yield* proc.exit).toEqual({ code: 0 })
        expect(yield* Effect.promise(() => fs.readFile(outputFile, "utf8"))).toBe("wrapped\n")
      }
    }),
  )

  posixTest("writes under a relative parent directory whose name starts with a dash", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const proc = yield* (yield* spawnToFile)({
        command: "echo",
        args: ["dash"],
        cwd: tmp.path,
        env: {},
        outputFile: "-deep/out.txt",
      })
      expect(yield* proc.exit).toEqual({ code: 0 })
      expect(yield* Effect.promise(() => fs.readFile(path.join(tmp.path, "-deep", "out.txt"), "utf8"))).toBe("dash\n")
      expect((yield* Effect.promise(() => fs.stat(path.join(tmp.path, "-deep")))).mode & 0o777).toBe(0o700)
    }),
  )

  posixTest("reports a signal kill instead of an exit code", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const outputFile = path.join(tmp.path, "sig.out")
      const proc = yield* (yield* spawnToFile)({
        command: "sh",
        args: ["-c", "sleep 30"],
        cwd: tmp.path,
        env: {},
        outputFile,
      })
      const exiting = yield* Effect.forkChild(proc.exit, { startImmediately: true })
      yield* proc.kill({ killSignal: "SIGKILL" })
      expect(yield* Fiber.join(exiting)).toEqual({ code: null, signal: "SIGKILL" })
    }),
  )
})

environmentConformance("memory environment", () =>
  Effect.sync(() => {
    const driver = makeMemoryDriver()
    return {
      files: makeFiles(driver),
      root: `/workspace-${crypto.randomUUID()}`,
      symlink: driver.symlink,
    }
  }),
)

environmentConformance("local environment", () =>
  Effect.gen(function* () {
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
    const tmp = yield* Effect.promise(() => tmpdir("opencode-local-environment-"))
    return {
      files: makeFiles(makeLocalDriver(spawner)),
      root: tmp.path,
      ...(process.platform === "win32"
        ? {}
        : {
            symlink: (target: string, link: string) =>
              Effect.tryPromise({
                try: () => fs.symlink(target, link),
                catch: (cause) => new Failed({ path: link, cause }),
              }),
          }),
      dispose: Effect.promise(() => tmp[Symbol.asyncDispose]()),
    }
  }).pipe(Effect.provide(LayerNode.compile(CrossSpawnSpawner.node))),
)

environmentConformance(
  "GNU exec environment",
  () =>
    Effect.gen(function* () {
      const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
      const tmp = yield* Effect.promise(() => tmpdir("opencode-environment-"))
      return {
        files: execDefaults(spawner),
        root: tmp.path,
        symlink: (target: string, link: string) =>
          Effect.tryPromise({
            try: () => fs.symlink(target, link),
            catch: (cause) => new Failed({ path: link, cause }),
          }),
        dispose: Effect.promise(() => tmp[Symbol.asyncDispose]()),
      }
    }).pipe(Effect.provide(LayerNode.compile(CrossSpawnSpawner.node))),
  process.platform !== "linux",
)

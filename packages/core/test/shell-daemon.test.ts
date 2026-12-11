import { describe, expect } from "bun:test"
import { existsSync, readdirSync, realpathSync } from "node:fs"
import { appendFile, mkdir, rm, utimes, writeFile } from "node:fs/promises"
import path from "node:path"
import { Context, Effect, Fiber, Layer } from "effect"
import { TestClock } from "effect/testing"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Shell } from "@opencode/core/shell"
import { Bus } from "@opencode/core/bus"
import { Global } from "@opencode/util/global"
import { FSUtil } from "@opencode/util/fs-util"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { AppProcess } from "@opencode/util/process"
import { hostEnvironmentLayer } from "./fixture/environment"
import { tempGlobalLayer } from "./fixture/global"
import { location, tempLocationLayer } from "./fixture/location"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { daemonShells, until } from "./fixture/shell-daemon"
import { tmpdirScoped } from "./fixture/tmpdir"
import { binaryPath } from "@opencode/pty"
import { it } from "./lib/effect"

const stepClockUntil = (done: () => boolean) =>
  Effect.gen(function* () {
    while (!done()) {
      yield* Effect.promise(() => Bun.sleep(5))
      if (done()) return
      yield* TestClock.adjust("250 millis")
    }
  })

const windows = process.platform === "win32"

const lines = (count: number) => Array.from({ length: count }, (_, index) => `line ${index + 1}\n`).join("")

describe("Shell on the process daemon", () => {
  it.live("runs a command with the server's environment, an absolute cwd and its metadata", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* Effect.promise(() => mkdir(path.join(env.directory, "sub")))
      process.env.OPENCODE_TEST_REMOVED = "1"
      yield* Effect.addFinalizer(() => Effect.sync(() => delete process.env.OPENCODE_TEST_REMOVED))
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const info = yield* shell.create(
            {
              shell: "/bin/sh",
              command: "echo hi",
              cwd: "sub",
              timeout: 60_000,
              metadata: { sessionID: "ses_test" },
            },
            (invocation) =>
              Effect.sync(() => {
                delete invocation.env.OPENCODE_TEST_REMOVED
                invocation.env.OPENCODE_TEST_UNSET = undefined
              }),
          )
          const [request] = env.created()
          expect(request).toMatchObject({
            program: "/bin/sh",
            args: ["-c", "echo hi"],
            cwd: path.join(env.directory, "sub"),
            output_path: info.file,
            metadata: {
              id: info.id,
              command: "echo hi",
              shell: "/bin/sh",
              location: { directory: env.directory },
              metadata: { sessionID: "ses_test" },
              timeoutDeadline: expect.any(Number),
            },
          })
          expect(request?.env).toMatchObject({ TERM: "xterm-256color", OPENCODE_TERMINAL: "1" })
          expect(request?.env).not.toHaveProperty("OPENCODE_TEST_REMOVED")
          expect(request?.env).not.toHaveProperty("OPENCODE_TEST_UNSET")
          expect(info).toMatchObject({ status: "running", pid: 1001, cwd: path.join(env.directory, "sub") })
          expect(env.spawned()).toBe(0)

          env.daemon.output(1, "first\nsecond")
          expect(yield* shell.output(info.id)).toEqual({
            output: "first\nsecond",
            cursor: 12,
            size: 12,
            truncated: false,
          })
          expect(yield* shell.output(info.id, { cursor: 6, limit: 3 })).toEqual({
            output: "sec",
            cursor: 9,
            size: 12,
            truncated: false,
          })
          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER })).toEqual({
            output: "",
            cursor: 12,
            size: 12,
            truncated: false,
          })
          expect((yield* shell.list()).map((item) => item.id)).toEqual([info.id])

          env.daemon.exit(1, 0)
          expect(yield* shell.result(info)).toMatchObject({
            info: { status: "exited", exit: 0, time: { completed: expect.any(Number) } },
            capture: { output: "first\nsecond", truncated: false },
          })
          expect(yield* shell.list()).toEqual([])
        }),
      )
    }),
  )

  it.live("pages shell output at UTF-8 boundaries with byte cursors", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const info = yield* shell.create({ shell: "/bin/sh", command: "pages" })
          const prefix = "a".repeat(65535)
          for (const char of ["é", "€", "😀"]) {
            const text = `${prefix}${char}\uFEFFz`
            yield* Effect.promise(() => writeFile(info.file, text))
            const page = yield* shell.output(info.id)
            expect(page.cursor).toBe(prefix.length)
            expect(page.size).toBe(Buffer.byteLength(text))
            const rest = yield* shell.output(info.id, { cursor: page.cursor })
            expect(page.output + rest.output).toBe(text)
            expect(rest.cursor).toBe(page.size)
            const tiny = yield* shell.output(info.id, { cursor: page.cursor, limit: 1 })
            expect(tiny).toEqual({
              output: char,
              cursor: page.cursor + Buffer.byteLength(char),
              size: page.size,
              truncated: false,
            })
            const tail = yield* shell.output(info.id, { cursor: page.cursor + 1 })
            expect(tail.output).toBe("\uFEFFz")
            expect(tail.cursor).toBe(page.size)
          }
          expect(yield* shell.output(info.id, { cursor: 65536, limit: 0 })).toMatchObject({ output: "", cursor: 65536 })
        }),
      )
    }),
  )

  it.live("retries an incomplete live character and consumes malformed bytes at exit", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const info = yield* shell.create({ shell: "/bin/sh", command: "partial" })
          yield* Effect.promise(() => writeFile(info.file, Buffer.from([0xff, 0xf0, 0x9f])))
          const page = yield* shell.output(info.id)
          expect(page).toEqual({ output: "�", cursor: 1, size: 3, truncated: false })
          expect(yield* shell.output(info.id, { cursor: page.cursor, limit: 1 })).toMatchObject({
            output: "",
            cursor: 1,
          })
          yield* Effect.promise(() => appendFile(info.file, Buffer.from([0x98, 0x80, 0xe0, 0x80, 0xe2])))
          const rest = yield* shell.output(info.id, { cursor: page.cursor })
          expect(rest).toEqual({ output: "😀��", cursor: 7, size: 8, truncated: false })
          env.daemon.exit(1, 0)
          yield* shell.wait(info.id)
          expect(yield* shell.output(info.id, { cursor: rest.cursor })).toEqual({
            output: "�",
            cursor: 8,
            size: 8,
            truncated: false,
          })
        }),
      )
    }),
  )

  it.live("counts lines like the spawner and reads only what reached the file after a write error", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const long = yield* shell.create({ shell: "/bin/sh", command: "long" })
          env.daemon.output(1, lines(3000))
          env.daemon.exit(1, 0)
          const result = yield* shell.result(long)
          expect(result.capture?.output).toContain(
            `line 1000\n\n[lines 1001-2000 of 3000 cut (10 KB); full output saved to ${long.file}]\n\nline 2001\n`,
          )

          const failed = yield* shell.create({ shell: "/bin/sh", command: "failed" })
          env.daemon.output(2, "kept\n")
          env.daemon.fail(2, "No space left on device")
          env.daemon.output(2, "lost\n")
          env.daemon.exit(2, 1)
          expect(yield* shell.result(failed)).toMatchObject({
            info: { status: "exited", exit: 1 },
            capture: {
              output: `kept\n\n[output file ${failed.file} stopped early: No space left on device]`,
            },
          })

          // The start ends just before a line break, so its line is whole.
          const exact = yield* shell.create({ shell: "/bin/sh", command: "exact" })
          env.daemon.output(3, `${"a".repeat(25 * 1024)}\n${"b".repeat(100)}\n${"c".repeat(25 * 1024 - 1)}\n`)
          env.daemon.exit(3, 0)
          expect((yield* shell.result(exact)).capture?.output).toContain(
            `a\n\n[line 2 of 3 cut (101 bytes); full output saved to ${exact.file}]\n\nc`,
          )

          // A blank first and last line stay, and CRLF line ends are trimmed whole next to the note.
          const crlf = yield* shell.create({ shell: "/bin/sh", command: "crlf" })
          env.daemon.output(4, `\n${"line\r\n".repeat(3000)}\n`)
          env.daemon.exit(4, 0)
          const ends = (yield* shell.result(crlf)).capture?.output
          expect(ends).toStartWith("\nline\r\n")
          expect(ends).toContain(
            `line\n\n[lines 1001-2002 of 3002 cut (6 KB); full output saved to ${crlf.file}]\n\nline\r\n`,
          )
          expect(ends).toEndWith("line\r\n")

          // A line longer than both ends together keeps its start and its end.
          const wide = yield* shell.create({ shell: "/bin/sh", command: "wide" })
          env.daemon.output(5, `short\n${"x".repeat(60 * 1024)}\n`)
          env.daemon.exit(5, 0)
          expect((yield* shell.result(wide)).capture?.output).toEndWith(
            `x\n\n[part of line 2 of 2 cut (10 KB); full output saved to ${wide.file}]\n\n${"x".repeat(25 * 1024 - 1)}`,
          )
        }),
      )
    }),
  )

  it.live("bounds what it reads to number lines the daemon has not counted yet", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          // Still running, so the daemon has not reported a line count, and the file is too big to count quickly.
          const big = yield* shell.create({ shell: "/bin/sh", command: "big" })
          env.daemon.output(1, `${"y".repeat(17 * 1024 * 1024)}\n${lines(10)}`)
          const output = (yield* shell.result(big, { wait: 0 })).capture?.output
          expect(output).toContain(`y\n\n[17.0 MB cut; full output saved to ${big.file}]\n\ny`)
          expect(output).toEndWith("line 10")
        }),
      )
    }),
  )

  it.live("reports a command lost with the daemon as killed, with what it wrote", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const info = yield* shell.create({ shell: "/bin/sh", command: "work" })
          env.daemon.output(1, "partial\n")
          yield* until(() => env.daemon.waiters(1) > 0)
          env.daemon.drop(1)
          expect(yield* shell.result(info)).toMatchObject({
            info: { status: "killed" },
            capture: { output: "partial\n", killed: "Command was killed: the process daemon stopped" },
          })
        }),
      )
    }),
  )

  it.live("records successful and failed exits without signalling a finished command", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const succeeded = yield* shell.create({ shell: "/bin/sh", command: "serve & exit 0" })
          const failed = yield* shell.create({ shell: "/bin/sh", command: "serve & exit 3" })
          yield* until(() => env.daemon.waiters(1) > 0 && env.daemon.waiters(2) > 0)
          env.daemon.exit(1, 0)
          env.daemon.exit(2, 3)
          expect(yield* shell.wait(failed.id)).toMatchObject({ status: "exited", exit: 3 })
          expect(yield* shell.wait(succeeded.id)).toMatchObject({ status: "exited", exit: 0 })
          expect(env.signals(2)).toEqual([])
          expect(env.signals(1)).toEqual([])
        }),
      )
    }),
  )

  it.live("recreates the output directory removed while the Location is open", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          yield* shell.create({ shell: "/bin/sh", command: "echo first" })
          yield* Effect.promise(() => rm(path.join(env.data, Shell.DIRECTORY), { recursive: true }))
          const info = yield* shell.create({ shell: "/bin/sh", command: "echo second" })
          expect(env.created().map((request) => request.output_path)).toContain(info.file)
          env.daemon.output(2, "second")
          env.daemon.exit(2, 0)
          expect(yield* shell.result(info)).toMatchObject({
            info: { status: "exited", exit: 0 },
            capture: { output: "second" },
          })
        }),
      )
    }),
  )

  it.live("fails a command the daemon rejected instead of spawning it", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      env.daemon.failCreate.message = "output path is a symlink"
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const error = yield* shell.create({ shell: "/bin/sh", command: "echo hi" }).pipe(Effect.flip)
          expect(error).toBeInstanceOf(AppProcess.AppProcessError)
          expect(env.spawned()).toBe(0)
          expect(yield* shell.list()).toEqual([])
        }),
      )
    }),
  )

  // On the test clock: the timeout and the grace period pass without waiting for them.
  it.effect("stops a timed-out command with SIGTERM, then SIGKILL after the grace period, and keeps it", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      env.daemon.trap.add(1)
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const info = yield* shell.create({ shell: "/bin/sh", command: "trap '' TERM; sleep 60", timeout: 10 })
          yield* TestClock.adjust("10 millis")
          yield* until(() => env.signals(1).length > 0)
          expect(env.signals(1)).toEqual(["SIGTERM"])
          expect((yield* shell.get(info.id)).status).toBe("running")
          // The grace period starts once the daemon acknowledged SIGTERM, so keep the clock moving until it ends.
          yield* until(TestClock.adjust("1 second").pipe(Effect.map(() => env.signals(1).length > 1)))
          expect((yield* shell.wait(info.id)).status).toBe("timeout")
          expect(env.signals(1)).toEqual(["SIGTERM", "SIGKILL"])
          expect(env.daemon.processes[0]?.pipe?.metadata).toMatchObject({ stopReason: "timeout" })
          expect(env.daemon.processes[0]?.pipe?.metadata).not.toHaveProperty("timeoutDeadline")
          expect(yield* shell.result(info)).toMatchObject({
            info: { status: "timeout" },
            capture: { output: "" },
          })
          // Like a spawned command, it records how the stopped process ended.
          expect((yield* shell.result(info)).info).toMatchObject({ signal: "SIGKILL" })
          expect(env.daemon.ops).not.toContain("terminate")
          expect(existsSync(info.file)).toBe(true)
        }),
      )
    }),
  )

  it.live("forgets a command in the daemon before deleting its file on remove, and keeps the file on eviction", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const running = yield* shell.create({ shell: "/bin/sh", command: "sleep 60" })
          yield* shell.remove(running.id)
          expect(env.daemon.requests.filter((request) => request.op === "terminate")).toEqual([
            expect.objectContaining({ id: 1 }),
          ])
          expect(existsSync(running.file)).toBe(false)
          expect(env.daemon.processes).toEqual([])
          expect(yield* shell.result(running)).toMatchObject({ info: { status: "killed" }, capture: undefined })

          const finished = yield* Effect.forEach(Array.from({ length: 26 }), (_, index) =>
            Effect.gen(function* () {
              const info = yield* shell.create({ shell: "/bin/sh", command: `echo ${index}` })
              env.daemon.exit(index + 2, 0)
              yield* shell.wait(info.id)
              return info
            }),
          )
          // Waiters resolve before retention runs, which forgets the process but keeps its file.
          yield* until(() => !env.daemon.processes.some((process) => process.id === 2))
          expect(yield* shell.get(finished[0]!.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
          expect(existsSync(finished[0]!.file)).toBe(true)
          expect(existsSync(finished[1]!.file)).toBe(true)
        }),
      )
    }),
  )

  it.live("takes its commands back after a restart and leaves other Locations' alone", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      env.daemon.trap.add(4)
      const before = yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const running = yield* shell.create({ shell: "/bin/sh", command: "running", metadata: { tag: "a" } })
          const finished = yield* shell.create({ shell: "/bin/sh", command: "finished" })
          env.daemon.output(2, "done\n")
          env.daemon.exit(2, 3)
          const exited = yield* shell.wait(finished.id)
          const expiring = yield* shell.create({ shell: "/bin/sh", command: "expiring", timeout: 60_000 })
          const stopping = yield* shell.create({ shell: "/bin/sh", command: "stopping" })
          yield* shell.stop(stopping.id, "killed")
          yield* until(() => env.signals(4).length > 0)
          // A call waits on this one: a restart moves it to the background, so its timeout is not kept.
          const waited = yield* shell.create({ shell: "/bin/sh", command: "waited", timeout: 60_000, waited: true })
          return { running, exited, expiring, stopping, waited }
        }),
      )
      // Closing the Location only detached from its commands.
      expect(env.daemon.ops).not.toContain("terminate")
      expect(env.signals(1)).toEqual([])
      expect(env.signals(4)).toEqual(["SIGTERM"])
      // The expiring command's deadline passes while no server runs.
      const expiring = env.daemon.processes.find((process) => process.id === 3)?.pipe
      if (expiring) expiring.metadata = { ...expiring.metadata, timeoutDeadline: Date.now() - 1 }

      const other = (yield* tmpdirScoped()).path
      yield* env.withShell(other, (shell) =>
        Effect.gen(function* () {
          expect(yield* shell.get(before.running.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
          expect(yield* shell.list()).toEqual([])
        }),
      )

      yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          expect(yield* shell.get(before.running.id)).toMatchObject({
            status: "running",
            command: "running",
            shell: "/bin/sh",
            file: before.running.file,
            metadata: { tag: "a" },
            pid: before.running.pid,
          })
          expect(yield* shell.get(before.exited.id)).toEqual({ ...before.exited, cwd: env.directory })
          expect((yield* shell.result(before.exited)).capture).toMatchObject({ output: "done\n" })
          // The deadline passed during the restart, and the interrupted stop goes straight to SIGKILL.
          expect((yield* shell.wait(before.expiring.id)).status).toBe("timeout")
          expect(env.signals(3)).toEqual(["SIGTERM"])
          expect((yield* shell.wait(before.stopping.id)).status).toBe("killed")
          expect(env.signals(4)).toEqual(["SIGTERM", "SIGKILL"])

          expect(env.daemon.processes.find((process) => process.id === 5)?.pipe?.metadata).not.toHaveProperty(
            "timeoutDeadline",
          )
          expect((yield* shell.get(before.waited.id)).status).toBe("running")
          expect(env.signals(5)).toEqual([])

          env.daemon.exit(1, 0)
          expect(yield* shell.wait(before.running.id)).toMatchObject({ status: "exited", exit: 0 })
        }),
      )
    }),
  )

  // A reload or an eviction closes a Location while the server keeps running.
  it.effect("a Location closed while the server runs keeps enforcing its commands' timeouts", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const closing = yield* env.openLocation(env.directory)
      const info = yield* closing.shell.create({ shell: "/bin/sh", command: "sleep 60", timeout: 50 })
      yield* closing.close
      expect(env.signals(1)).toEqual([])
      yield* TestClock.adjust("50 millis")
      yield* until(() => env.signals(1).length > 0)
      expect(env.signals(1)).toEqual(["SIGTERM"])
      expect(yield* closing.shell.wait(info.id)).toMatchObject({ status: "timeout" })
    }),
  )

  it.effect("a closed Location and its replacement see the same commands, with one timer and one report each", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const closing = yield* env.openLocation(env.directory)
      const backgrounded = yield* closing.shell.create({ shell: "/bin/sh", command: "sleep 60", timeout: 100 })
      const stopped = yield* closing.shell.create({ shell: "/bin/sh", command: "sleep 60" })
      const removed = yield* closing.shell.create({ shell: "/bin/sh", command: "sleep 60" })
      yield* closing.close
      let exits = 0
      yield* env.serverBus.listen((event) =>
        Effect.sync(() => {
          if (event.type === "shell.exited") exits++
        }),
      )
      const replacement = yield* env.openLocation(env.directory)
      expect((yield* replacement.shell.list()).map((item) => item.id)).toEqual([
        backgrounded.id,
        stopped.id,
        removed.id,
      ])

      // The call that started it, still in the closed Location, moves it to the background and clears its timeout.
      yield* closing.shell.timeout(backgrounded.id, 0)
      yield* TestClock.adjust("100 millis")
      expect(env.signals(1)).toEqual([])

      // Cancelling its job in the closed Location stops it; both see why it ended, and it is reported once.
      yield* closing.shell.stop(stopped.id, "killed")
      expect(yield* replacement.shell.wait(stopped.id)).toMatchObject({ status: "killed" })
      expect(yield* closing.shell.wait(stopped.id)).toMatchObject({ status: "killed" })
      yield* until(() => exits === 1)

      // Removed through one, it is gone from both.
      yield* replacement.shell.remove(removed.id)
      expect(yield* closing.shell.get(removed.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
      // The server watched them all along: the replacement took nothing back and waited on nothing more.
      expect(env.daemon.ops.filter((op) => op === "wait")).toHaveLength(3)
      yield* replacement.close
    }),
  )

  it.effect("finishes taking a Location's commands back even if the call that started it is interrupted", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const created = yield* env.withShell(env.directory, (shell) =>
        shell.create({ shell: "/bin/sh", command: "running" }),
      )
      // A new server, whose first request for the Location is interrupted while the daemon is slow to list.
      const server = Context.get(
        yield* Layer.build(
          AppNodeBuilder.build(LayerNode.group([Shell.daemonNode, Bus.node]), [
            Global.node.replace(env.global),
            PersistentPty.node.replace(Layer.succeed(PersistentPty.Service, env.pty)),
          ]),
        ),
        Shell.Daemon,
      )
      const place = location(Location.Ref.make({ directory: AbsolutePath.make(env.directory) }))
      let release = () => {}
      env.daemon.holdList.until = new Promise<void>((resolve) => (release = resolve))
      const lists = () => env.daemon.ops.filter((op) => op === "list").length
      const before = lists()
      const first = yield* server
        .at(place)
        .pipe(
          Effect.tap((runs) => runs.recovered),
          Effect.forkChild({ startImmediately: true }),
        )
      yield* until(() => lists() > before)
      const interrupting = yield* Fiber.interrupt(first).pipe(Effect.forkChild({ startImmediately: true }))
      env.daemon.holdList.until = undefined
      release()
      yield* Fiber.join(interrupting)
      // Recovery ran to the end, and is not run again.
      const runs = yield* server.at(place)
      yield* runs.recovered
      expect(runs.list().map((run) => run.info.id)).toEqual([created.id])
      expect(lists()).toBe(before + 1)
    }),
  )

  it.effect("boots multiple Locations and runs new commands without blocking on single-flight recovery", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const otherDir = (yield* tmpdirScoped()).path
      const callB = { sessionID: "ses_b", assistantMessageID: "msg_b", callID: "call_b" }
      const { cmdA, oldExited } = yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const oldExited = yield* Effect.forEach(Array.from({ length: 25 }), (_, index) =>
            Effect.gen(function* () {
              const info = yield* shell.create({ shell: "/bin/sh", command: `old-${index}` })
              const proc = env.daemon.processes.find((item) => item.pipe?.metadata.id === info.id)
              env.daemon.exit(proc!.id, 0)
              return yield* shell.wait(info.id)
            }),
          )
          const cmdA = yield* shell.create({ shell: "/bin/sh", command: "running-a" })
          return { cmdA, oldExited }
        }),
      )
      const cmdB = yield* env.withShell(otherDir, (shell) =>
        shell.create({ shell: "/bin/sh", command: "running-b", toolCall: callB }),
      )

      let release = () => {}
      env.daemon.holdList.until = new Promise<void>((resolve) => (release = resolve))
      const lists = () => env.daemon.ops.filter((op) => op === "list").length
      const before = lists()

      // Both Locations construct Shell.Service on the shared server immediately while `list` is still held.
      const locA = yield* env.openLocation(env.directory)
      const locB = yield* env.openLocation(otherDir)
      yield* Effect.addFinalizer(() => locA.close.pipe(Effect.andThen(locB.close)))

      // Creating, completing, and removing commands proceeds while recovery is still in flight, and removed commands
      // are never resurrected when the pipe snapshot arrives.
      const freshA = yield* locA.shell.create({ shell: "/bin/sh", command: "fresh-a" })
      const removedA = yield* locA.shell.create({ shell: "/bin/sh", command: "removed-a" })
      yield* locA.shell.remove(removedA.id)
      const freshProc = env.daemon.processes.find((item) => item.pipe?.metadata.id === freshA.id)
      expect(freshProc).toBeDefined()
      env.daemon.output(freshProc!.id, "fresh output\n")
      env.daemon.exit(freshProc!.id, 0)
      expect(yield* locA.shell.result(freshA)).toMatchObject({
        info: { status: "exited", exit: 0 },
        capture: { output: "fresh output\n" },
      })

      // Readers await the single shared recovery call across both Locations.
      const listingA = yield* locA.shell.list().pipe(Effect.forkChild({ startImmediately: true }))
      const findingB = yield* locB.shell.byToolCall(callB).pipe(Effect.forkChild({ startImmediately: true }))
      const gettingB = yield* locB.shell.get(cmdB.id).pipe(Effect.forkChild({ startImmediately: true }))
      yield* until(() => lists() > before)
      expect(lists()).toBe(before + 1)

      env.daemon.holdList.until = undefined
      release()

      expect((yield* Fiber.join(listingA)).map((item) => item.id)).toEqual([cmdA.id])
      expect((yield* Fiber.join(findingB))?.id).toBe(cmdB.id)
      expect((yield* Fiber.join(gettingB)).id).toBe(cmdB.id)
      // Adopting 25 pre-restart exited runs alongside `freshA` evicts the oldest pre-restart run, keeping `freshA`.
      expect((yield* locA.shell.get(freshA.id)).status).toBe("exited")
      expect(yield* locA.shell.get(oldExited[0]!.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
      expect(yield* locA.shell.get(removedA.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
      expect(lists()).toBe(before + 1)
    }),
  )

  it.effect("recovers on an initial retry when the first pipe listing times out", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const cmd = yield* env.withShell(env.directory, (shell) =>
        shell.create({ shell: "/bin/sh", command: "fast-retry" }),
      )
      const lists = () => env.daemon.ops.filter((op) => op === "list").length
      const before = lists()
      env.daemon.holdList.count = 1

      const shell = yield* env.openShell(env.directory)
      const getting = yield* shell.get(cmd.id).pipe(Effect.forkChild({ startImmediately: true }))
      yield* stepClockUntil(() => lists() >= before + 2)

      expect((yield* Fiber.join(getting)).id).toBe(cmd.id)
      expect(lists()).toBe(before + 2)
    }),
  )

  it.effect("unblocks interactive readers after initial timeouts and adopts on background retry", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const cmd = yield* env.withShell(env.directory, (shell) =>
        shell.create({ shell: "/bin/sh", command: "background-retry" }),
      )
      const lists = () => env.daemon.ops.filter((op) => op === "list").length
      const before = lists()
      env.daemon.holdList.count = 3

      const shell = yield* env.openShell(env.directory)
      let unblocked = false
      const initial = yield* shell.list().pipe(
        Effect.tap(() => Effect.sync(() => (unblocked = true))),
        Effect.forkChild({ startImmediately: true }),
      )

      yield* stepClockUntil(() => unblocked)
      expect(yield* Fiber.join(initial)).toEqual([])
      expect(lists()).toBe(before + 3)

      yield* stepClockUntil(() => lists() >= before + 4)
      yield* until(shell.list().pipe(Effect.map((items) => items.some((item) => item.id === cmd.id))))
      expect((yield* shell.get(cmd.id)).status).toBe("running")
      expect(lists()).toBe(before + 4)
    }),
  )

  it.effect("fails fast without retrying when the daemon explicitly rejects listing", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* env.withShell(env.directory, (shell) => shell.create({ shell: "/bin/sh", command: "rejected" }))
      const lists = () => env.daemon.ops.filter((op) => op === "list").length
      const before = lists()
      env.daemon.holdList.fail = "rejected"

      const shell = yield* env.openShell(env.directory)
      expect(yield* shell.list()).toEqual([])
      expect(lists()).toBe(before + 1)
    }),
  )

  it.effect("re-lists live pipes instead of reusing an old boot snapshot when a Location opens later", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const lateDir = (yield* tmpdirScoped()).path
      const cmdA = yield* env.withShell(env.directory, (shell) =>
        shell.create({ shell: "/bin/sh", command: "boot-project" }),
      )
      const expiredLate = yield* env.withShell(lateDir, (shell) =>
        shell.create({ shell: "/bin/sh", command: "forgotten-before-open" }),
      )
      const aliveLate = yield* env.withShell(lateDir, (shell) =>
        shell.create({ shell: "/bin/sh", command: "still-alive" }),
      )
      const expiredProc = env.daemon.processes.find((item) => item.pipe?.metadata.id === expiredLate.id)!
      env.daemon.exit(expiredProc.id, 0)

      const lists = () => env.daemon.ops.filter((op) => op === "list").length
      const before = lists()
      const locA = yield* env.openLocation(env.directory)
      yield* Effect.addFinalizer(() => locA.close)
      expect((yield* locA.shell.list()).map((item) => item.id)).toEqual([cmdA.id])
      expect(lists()).toBe(before + 1)

      // Advance past the short startup coalescing window and forget the exited pipe, as Shell.cleanup does later.
      yield* TestClock.adjust("10 seconds")
      yield* env.pty.terminatePipe(expiredProc.id)

      const locLate = yield* env.openLocation(lateDir)
      yield* Effect.addFinalizer(() => locLate.close)
      expect((yield* locLate.shell.list()).map((item) => item.id)).toEqual([aliveLate.id])
      expect(yield* locLate.shell.get(expiredLate.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
      expect(lists()).toBe(before + 2)
    }),
  )

  it.live("the sweep keeps a running command's file, and deletes a finished one's file and forgets it", () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      const ids = yield* env.withShell(env.directory, (shell) =>
        Effect.gen(function* () {
          const running = yield* shell.create({ shell: "/bin/sh", command: "running" })
          const finished = yield* shell.create({ shell: "/bin/sh", command: "finished" })
          env.daemon.exit(2, 0)
          yield* shell.wait(finished.id)
          const lostFile = yield* shell.create({ shell: "/bin/sh", command: "lost file" })
          env.daemon.exit(3, 0)
          yield* shell.wait(lostFile.id)
          const old = yield* shell.create({ shell: "/bin/sh", command: "old" })
          env.daemon.exit(4, 0)
          yield* shell.wait(old.id)
          return { running, finished, lostFile, old }
        }),
      )
      // A finished process whose file was deleted elsewhere, and one that ended more than 7 days ago.
      yield* Effect.promise(() => rm(ids.lostFile.file))
      const ended = env.daemon.processes.find((process) => process.id === 4)
      if (ended) ended.exited_at = Date.now() - 8 * 24 * 60 * 60 * 1_000
      const expired = new Date(Date.now() - 8 * 24 * 60 * 60 * 1_000)
      yield* Effect.promise(() => utimes(ids.running.file, expired, expired))
      yield* Effect.promise(() => utimes(ids.finished.file, expired, expired))
      const orphan = path.join(path.dirname(ids.running.file), "sh_0123456789abORPHANORPHANOR.out")
      yield* Effect.promise(() => writeFile(orphan, "orphan"))
      yield* Effect.promise(() => utimes(orphan, expired, expired))

      yield* Shell.cleanup().pipe(
        Effect.provide(
          AppNodeBuilder.build(LayerNode.group([FSUtil.node, Global.node, PersistentPty.node]), [
            Global.node.replace(env.global),
            PersistentPty.node.replace(Layer.succeed(PersistentPty.Service, env.pty)),
          ]),
        ),
      )

      expect(existsSync(ids.running.file)).toBe(true)
      expect(existsSync(ids.finished.file)).toBe(false)
      expect(existsSync(orphan)).toBe(false)
      expect(env.daemon.processes.map((process) => process.id)).toEqual([1])
      // The old process's file is recent, so it stays.
      expect(existsSync(ids.old.file)).toBe(true)
    }),
  )
})

it.live("the spawner recreates the output directory removed while the Location is open", () =>
  Effect.gen(function* () {
    const shell = yield* Shell.Service
    const global = yield* Global.Service
    const program = windows ? (Bun.which("pwsh") ?? "powershell.exe") : "/bin/sh"
    const run = (output: string) =>
      shell
        .create({ shell: program, command: windows ? `[Console]::Out.Write('${output}')` : `printf '${output}'` })
        .pipe(Effect.flatMap((info) => shell.result(info)))
    yield* run("first")
    yield* Effect.promise(() => rm(path.join(global.data, Shell.DIRECTORY), { recursive: true }))
    expect(yield* run("second")).toMatchObject({ info: { status: "exited", exit: 0 }, capture: { output: "second" } })
  }).pipe(
    Effect.provide(
      AppNodeBuilder.build(LayerNode.group([Shell.node, Global.node]), [
        Location.node.replace(tempLocationLayer),
        Global.node.replace(tempGlobalLayer),
        Config.node.replace(Config.testLayer()),
        Environment.node.replace(hostEnvironmentLayer),
        PersistentPty.node.replace(disabledPersistentPtyLayer),
      ]),
    ),
  ),
)

// Against the real opencode-pty, like server/test/persistent-pty.test.ts.
const binary = process.env.OPENCODE_PTY_BIN ?? binaryPath
const real = binary !== undefined && existsSync(binary) ? it.live : it.live.skip

describe("Shell on a real process daemon", () => {
  real(
    "starts the daemon on the first command, never on boot or sweep, and runs it with the server's environment",
    () =>
      Effect.gen(function* () {
        const data = (yield* tmpdirScoped()).path
        const directory = (yield* tmpdirScoped()).path
        const state = path.join(data, "state")
        const global = Global.layerWith({ data, state })
        const started = () => existsSync(path.join(state, "pty")) && readdirSync(path.join(state, "pty")).length > 0
        process.env.OPENCODE_TEST_REMOVED = "1"
        yield* Effect.addFinalizer(() => Effect.sync(() => delete process.env.OPENCODE_TEST_REMOVED))
        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service
          const pty = yield* PersistentPty.Service
          yield* Shell.cleanup()
          expect(started()).toBe(false)
          const info = yield* shell.create(
            {
              shell: windows ? (Bun.which("pwsh") ?? "powershell.exe") : "/bin/sh",
              command: windows
                ? "if ($env:OPENCODE_TEST_REMOVED) { exit 1 }; [Console]::Out.Write('unset|' + $env:TERM + '|' + $PWD.Path + [char]10 + 'tail')"
                : 'printf "%s|%s|%s\\n" "${OPENCODE_TEST_REMOVED:-unset}" "$TERM" "$(pwd)"; printf tail',
            },
            (invocation) =>
              Effect.sync(() => {
                delete invocation.env.OPENCODE_TEST_REMOVED
              }),
          )
          expect(started()).toBe(true)
          expect(yield* pty.listPipes()).toMatchObject([{ pid: info.pid, metadata: { id: info.id } }])
          expect(yield* shell.result(info)).toMatchObject({
            info: { status: "exited", exit: 0 },
            capture: {
              output: `unset|xterm-256color|${realpathSync(directory)}\ntail`,
            },
          })
        }).pipe(
          Effect.scoped,
          Effect.provide(
            AppNodeBuilder.build(LayerNode.group([Shell.node, FSUtil.node, Global.node, PersistentPty.node]), [
              Location.node.replace(
                Layer.succeed(
                  Location.Service,
                  Location.Service.of(location(Location.Ref.make({ directory: AbsolutePath.make(directory) }))),
                ),
              ),
              Global.node.replace(global),
              Config.node.replace(Config.testLayer()),
              Environment.node.replace(hostEnvironmentLayer),
            ]),
          ),
        )
      }),
    { timeout: 20_000 },
  )
})

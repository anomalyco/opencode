import { describe, expect } from "bun:test"
import net from "node:net"
import { readFile } from "node:fs/promises"
import path from "node:path"
import { Effect, Fiber, Stream } from "effect"
import { ShellCapture } from "@opencode/core/shell/capture"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

describe("ShellCapture local output", () => {
  it.live("keeps output and byte counts while writing chunks larger than the stream buffer", () =>
    Effect.gen(function* () {
      const directory = yield* tmpdirScoped()
      const file = path.join(directory.path, "output")
      const capture = yield* ShellCapture.createLocalCapture(file)
      const chunk = Buffer.from("line\n".repeat(32_768))
      yield* capture.write(chunk)
      yield* capture.write(chunk)
      yield* capture.dispose()
      expect(yield* Effect.promise(() => readFile(file))).toEqual(Buffer.concat([chunk, chunk]))
      expect(yield* capture.size()).toBe(chunk.length * 2)
      expect(capture.newlines()).toBe(65_536)
      expect(capture.error()).toBeUndefined()
    }),
  )

  // A paused Windows named pipe is a real fs.WriteStream destination whose writes
  // cannot drain until this test starts reading, without mocking filesystem I/O.
  const blocked = process.platform === "win32" ? it.live : it.live.skip
  blocked("stops pulling command output while its destination is full", () =>
    Effect.gen(function* () {
      const endpoint = `\\\\.\\pipe\\opencode-shell-capture-${crypto.randomUUID()}`
      const server = net.createServer()
      const connected = new Promise<net.Socket>((resolve) => {
        server.once("connection", (socket) => {
          socket.pause()
          resolve(socket)
        })
      })
      yield* Effect.acquireRelease(
        Effect.promise(
          () =>
            new Promise<void>((resolve, reject) => {
              server.once("error", reject)
              server.listen(endpoint, resolve)
            }),
        ),
        () => Effect.promise(() => new Promise<void>((resolve) => server.close(() => resolve()))),
      )
      const capture = yield* ShellCapture.createLocalCapture(endpoint)
      const socket = yield* Effect.promise(() => connected)
      let received = 0
      const chunk = Buffer.alloc(1024 * 1024, 65)
      const complete = new Promise<void>((resolve) =>
        socket.on("data", (part) => {
          received += part.length
          if (received === chunk.length * 8) resolve()
        }),
      )
      // Release blocked I/O even if the assertion fails, before capture closes.
      yield* Effect.addFinalizer(() => Effect.sync(() => socket.resume()))
      let pulled = 0
      const writer = yield* Stream.fromIterable(Array.from({ length: 8 }, () => chunk)).pipe(
        Stream.runForEach((part) => Effect.sync(() => pulled++).pipe(Effect.andThen(capture.write(part)))),
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Effect.yieldNow
      expect(pulled).toBe(1)
      expect(writer.pollUnsafe()).toBeUndefined()
      socket.resume()
      yield* Fiber.join(writer)
      yield* capture.dispose()
      yield* Effect.promise(() => complete)
      socket.destroy()
      expect(pulled).toBe(8)
      expect(received).toBe(chunk.length * 8)
      expect(capture.error()).toBeUndefined()
    }),
  )
})

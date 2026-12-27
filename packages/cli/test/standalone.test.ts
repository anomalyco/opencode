import { expect, test } from "bun:test"
import { Clock, Duration, Effect } from "effect"
import path from "node:path"
import { Standalone } from "../src/services/standalone"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { isolatedEnv } from "./fixture/environment"

test("standalone server exits when its owner is killed", async () => {
  // Windows can hold the server's files briefly after it exits; the fixture retries removal on EBUSY.
  await using root = await tmpdir("opencode-cli-standalone-")
  const owner = Bun.spawn([process.execPath, path.join(import.meta.dir, "fixture/standalone-owner.ts")], {
    cwd: path.join(import.meta.dir, ".."),
    env: isolatedEnv(root.path, { OPENCODE_SERVER_USERNAME: "custom" }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })
  const line = await readLine(owner.stdout, "STANDALONE_READY ")
  const [, rawPID, url, status] = line?.split(" ") ?? []
  const pid = Number(rawPID)

  try {
    expect(pid).toBeGreaterThan(0)
    expect(url).toStartWith("http://127.0.0.1:")
    expect(status).toBe("200")
    expect(running(pid)).toBe(true)

    owner.kill("SIGKILL")
    await owner.exited

    expect(await waitForExit(pid)).toBe(true)
  } finally {
    owner.kill("SIGKILL")
    await owner.exited
    if (running(pid)) process.kill(pid, "SIGKILL")
  }
})

test("standalone start fails when the server never reports readiness", async () => {
  await using root = await tmpdir("opencode-cli-standalone-")
  const pidFile = path.join(root.path, "pid")
  const tmpFile = path.join(root.path, "pid.tmp")
  const expire = Promise.withResolvers<void>()
  const live = Clock.Clock.defaultValue()
  // Hold only the 60s readiness timeout until the child writes its PID, so slow startup cannot race it and
  // CrossSpawnSpawner's shutdown timers keep running on the live clock.
  const clock: Clock.Clock = {
    currentTimeMillisUnsafe: () => live.currentTimeMillisUnsafe(),
    currentTimeMillis: live.currentTimeMillis,
    currentTimeNanosUnsafe: () => live.currentTimeNanosUnsafe(),
    currentTimeNanos: live.currentTimeNanos,
    monotonicTimeNanosUnsafe: () => live.monotonicTimeNanosUnsafe(),
    monotonicTimeNanos: live.monotonicTimeNanos,
    sleep: (duration) =>
      Duration.isFinite(duration) && Duration.toMillis(duration) === 60_000
        ? Effect.callback<void>((resume) => {
            void expire.promise.then(() => resume(Effect.void))
          })
        : live.sleep(duration),
  }
  const script = `const fs = require("fs"); fs.writeFileSync(${JSON.stringify(tmpFile)}, String(process.pid)); fs.renameSync(${JSON.stringify(tmpFile)}, ${JSON.stringify(pidFile)}); setInterval(() => {}, 1000)`
  const start = Effect.runPromise(
    Effect.scoped(Standalone.start({ command: [process.execPath, "-e", script] })).pipe(
      Effect.provideService(Clock.Clock, clock),
      Effect.flip,
    ),
  )
  let pid = 0
  let settled = false
  const early = start.then((error) => {
    settled = true
    return error
  })
  try {
    pid = await waitForPid(pidFile, () => settled)
    expect(pid).toBeGreaterThan(0)
    expire.resolve()
    const error = await early
    expect(error.message).toBe(
      "Standalone server did not report readiness within 1m; set OPENCODE_PRINT_LOGS=1 to see its logs",
    )
    expect(await waitForExit(pid)).toBe(true)
  } finally {
    expire.resolve()
    await early.catch(() => {})
    if (running(pid)) process.kill(pid, "SIGKILL")
  }
})

async function readLine(stream: ReadableStream<Uint8Array>, prefix: string) {
  const reader = stream.getReader()
  const decoder = new TextDecoder()
  const chunks: string[] = []
  while (true) {
    const result = await reader.read()
    if (result.done) break
    chunks.push(decoder.decode(result.value, { stream: true }))
    const output = chunks.join("")
    const line = output.split("\n").find((line) => line.startsWith(prefix))
    if (line) {
      reader.releaseLock()
      return line
    }
  }
  reader.releaseLock()
  return (chunks.join("") + decoder.decode()).split("\n").find((line) => line.startsWith(prefix))
}

// The server is the owner's child, not this process's, so there is no exit event to await: check again after each
// event-loop turn. A server that never exits hangs until the test timeout.
async function waitForExit(pid: number) {
  while (running(pid)) await new Promise((resolve) => setImmediate(resolve))
  return true
}

async function waitForPid(file: string, stopped: () => boolean) {
  const deadline = Date.now() + 15_000
  while (!stopped() && Date.now() < deadline) {
    if (await Bun.file(file).exists()) {
      const pid = Number((await Bun.file(file).text()).trim())
      if (Number.isSafeInteger(pid) && pid > 0) return pid
    }
    await Bun.sleep(10)
  }
  throw new Error(`Standalone child did not write PID file: ${file}`)
}

function running(pid: number) {
  if (!Number.isSafeInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

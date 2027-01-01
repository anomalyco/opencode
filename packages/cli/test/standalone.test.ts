import { expect, test } from "bun:test"
import { Effect } from "effect"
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
  const script = `const fs = require("fs"); fs.writeFileSync(${JSON.stringify(tmpFile)}, String(process.pid)); fs.renameSync(${JSON.stringify(tmpFile)}, ${JSON.stringify(pidFile)}); setInterval(() => {}, 1000)`
  const start = Effect.runPromise(
    Effect.scoped(Standalone.start({ command: [process.execPath, "-e", script], readyTimeout: "2 seconds" })).pipe(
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
    // Fail clearly if the timeout fires before the child has even started, instead of racing it.
    pid = await waitForPid(pidFile, () => settled)
    expect(pid).toBeGreaterThan(0)
    const error = await early
    expect(error.message).toBe(
      "Standalone server did not report readiness within 2s; set OPENCODE_PRINT_LOGS=1 to see its logs",
    )
    expect(await waitForExit(pid)).toBe(true)
  } finally {
    await early.catch(() => {})
    if (running(pid)) process.kill(pid, "SIGKILL")
  }
})

// Windows has no SIGUSR2.
test.skipIf(process.platform === "win32")("server survives SIGUSR2", async () => {
  await using root = await tmpdir("opencode-cli-standalone-")
  const server = Bun.spawn([process.execPath, "run", "src/index.ts", "serve", "--stdio", "--port", "0"], {
    cwd: path.join(import.meta.dir, ".."),
    env: isolatedEnv(root.path),
    stdin: "pipe",
    stdout: "pipe",
    stderr: "ignore",
  })
  try {
    expect(await readLine(server.stdout, "{")).toContain("http://127.0.0.1:")
    server.kill("SIGUSR2")
    // SIGTERM's own exit code shows that SIGUSR2 did not end the process first.
    server.kill("SIGTERM")
    expect(await server.exited).toBe(143)
  } finally {
    server.kill("SIGKILL")
    await server.exited
  }
})

test("standalone server finishes plugin cleanup before its owner exits", async () => {
  await using root = await tmpdir("opencode-cli-cleanup-")
  const receipt = path.join(root.path, "cleanup.log")
  await Bun.write(
    path.join(root.path, "config", "plugins", "probe.js"),
    await Bun.file(path.join(import.meta.dir, "fixture/standalone-cleanup-plugin.js")).text(),
  )
  const owner = Bun.spawn([process.execPath, path.join(import.meta.dir, "fixture/standalone-cleanup-owner.ts")], {
    cwd: path.join(import.meta.dir, ".."),
    env: isolatedEnv(root.path, { CLEANUP_FILE: receipt }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })
  const stderr = new Response(owner.stderr).text()
  try {
    expect(await readLine(owner.stdout, "STANDALONE_READY"), await stderr).toBeDefined()
    expect(await owner.exited).toBe(0)
    expect(await Bun.file(receipt).text()).toBe("setup\ncleanup-start\ncleanup-end\n")
  } finally {
    owner.kill("SIGKILL")
    await owner.exited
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

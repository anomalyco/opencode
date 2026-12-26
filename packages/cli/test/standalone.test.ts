import { expect, test } from "bun:test"
import path from "node:path"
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

function running(pid: number) {
  if (!Number.isSafeInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

import { expect, test } from "bun:test"
import path from "node:path"

// Windows cannot catch SIGTERM: the process ends at once, so there is no teardown to bound.
const posix = test.skipIf(process.platform === "win32")

posix("exits when teardown outlives the deadline and names what is pending", async () => {
  await hang(200, async (proc, pid) => {
    proc.kill("SIGTERM")
    const stderr = await new Response(proc.stderr).text()
    expect(stderr).toContain("shutdown did not finish within 200ms")
    expect(stderr).toContain("layer test/Hung releasing")
    expect(stderr).toContain(`child ${pid} running: ${process.execPath} -e setInterval`)
    expect(await proc.exited).toBe(1)
  })
})

posix("a second signal during teardown reports and exits without waiting for the deadline", async () => {
  // A 60s deadline is past the test timeout, so a run that waits for it fails the test.
  await hang(60_000, async (proc, pid) => {
    proc.kill("SIGTERM")
    await readLine(proc.stdout, "SHUTDOWN_STARTED")
    proc.kill("SIGINT")
    const stderr = await new Response(proc.stderr).text()
    expect(stderr).toContain("received SIGINT again during shutdown")
    expect(stderr).toContain("layer test/Hung releasing")
    expect(stderr).toContain(`child ${pid} running:`)
    expect(await proc.exited).toBe(1)
  })
})

posix("logs SIGHUP from a closed terminal as the shutdown signal", async () => {
  let output = ""
  const proc = Bun.spawn([process.execPath, path.join(import.meta.dir, "fixture/shutdown-hang.ts"), "200"], {
    cwd: path.join(import.meta.dir, ".."),
    terminal: { cols: 200, rows: 24, data: (_, data) => void (output += new TextDecoder().decode(data)) },
  })
  try {
    while (!output.includes("SHUTDOWN_READY")) await Bun.sleep(20)
    proc.kill("SIGHUP")
    expect(await proc.exited).toBe(1)
    expect(output).toContain("shutdown started")
    expect(output).toContain("SIGHUP")
    expect(output).not.toContain("SIGTERM")
  } finally {
    proc.kill("SIGKILL")
    const pid = Number(output.match(/SHUTDOWN_READY (\d+)/)?.[1])
    kill(pid)
  }
})

async function hang(
  deadline: number,
  body: (proc: Bun.Subprocess<"ignore", "pipe", "pipe">, pid: number) => Promise<void>,
) {
  const proc = Bun.spawn([process.execPath, path.join(import.meta.dir, "fixture/shutdown-hang.ts"), String(deadline)], {
    cwd: path.join(import.meta.dir, ".."),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })
  const pid = Number((await readLine(proc.stdout, "SHUTDOWN_READY "))?.split(" ")[1])
  try {
    expect(pid).toBeGreaterThan(0)
    await body(proc, pid)
  } finally {
    proc.kill("SIGKILL")
    kill(pid)
  }
}

// Releases the reader rather than cancelling the stream, so a later call can read the fixture's next line.
async function readLine(stream: ReadableStream<Uint8Array>, prefix: string) {
  const reader = stream.getReader()
  const decoder = new TextDecoder()
  const chunks: string[] = []
  try {
    while (true) {
      const result = await reader.read()
      if (result.done) return undefined
      chunks.push(decoder.decode(result.value, { stream: true }))
      const line = chunks
        .join("")
        .split("\n")
        .find((line) => line.startsWith(prefix))
      if (line) return line
    }
  } finally {
    reader.releaseLock()
  }
}

// The fixture's child can exit between any liveness check and the kill, so a missing process is not an error.
function kill(pid: number) {
  if (!Number.isSafeInteger(pid) || pid <= 0) return
  try {
    process.kill(pid, "SIGKILL")
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error
  }
}

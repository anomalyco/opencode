import { expect, test } from "bun:test"
import { spawn } from "node:child_process"
import os from "node:os"
import path from "node:path"

const windows24H2 = process.platform === "win32" && Number(os.release().split(".")[2]) >= 26100
const windows = windows24H2 ? test : test.skip

windows(
  "attach gives a detached Windows process a windowless console inherited by unhidden children",
  async () => {
    const fixture = path.join(import.meta.dir, "fixture", "hidden-console-probe.ts")
    const child = spawn(process.execPath, [fixture], {
      detached: true,
      windowsHide: true,
      stdio: ["ignore", "pipe", "pipe"],
    })

    const stdout: Buffer[] = []
    const stderr: Buffer[] = []
    child.stdout?.on("data", (chunk: Buffer) => stdout.push(chunk))
    child.stderr?.on("data", (chunk: Buffer) => stderr.push(chunk))

    const code = await new Promise<number | null>((resolve, reject) => {
      child.once("error", reject)
      child.once("close", resolve)
    }).finally(() => {
      if (child.exitCode === null && child.signalCode === null) child.kill()
    })

    const out = Buffer.concat(stdout).toString("utf8")
    const err = Buffer.concat(stderr).toString("utf8")
    expect(code).toBe(0)
    expect(err).toContain("STDERR_OK")

    const report = JSON.parse(out) as {
      before: { count: number; hwnd: string }
      first: number | null
      second: number | null
      after: { count: number; hwnd: string }
      child: { count: number; hwnd: string }
    }
    expect(report.before).toEqual({ count: 0, hwnd: "0" })
    expect(report.first).toBeNull()
    expect(report.second).toBeNull()
    expect(report.after).toEqual({ count: 1, hwnd: "0" })
    expect(report.child).toEqual({ count: 2, hwnd: "0" })
  },
  30_000,
)

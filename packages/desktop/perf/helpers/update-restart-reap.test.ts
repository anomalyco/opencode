import { describe, expect, test } from "bun:test"
import { existsSync, linkSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

import { collectRecordedPids } from "./run-update-restart"
import {
  buildIsolatedEnv,
  killPidTree,
  normalizeWinWorkDir,
  rmWithRetry,
  sweepWindowsRunProcesses,
} from "./variant"

function isPidAlive(pid: number): boolean {
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

function withTempDir<T>(prefix: string, fn: (dir: string) => T | Promise<T>): Promise<T> {
  const dir = mkdtempSync(join(tmpdir(), prefix))
  return Promise.resolve()
    .then(() => fn(dir))
    .finally(() => rmWithRetry(dir, 10, 50))
}

describe("buildIsolatedEnv", () => {
  test("strips __COMPAT_LAYER case-insensitively and preserves OPENCODE_NO_LOCAL_SERVER override", async () => {
    await withTempDir("opencode-upd-bench-env-", (dir) => {
      const prevUpper = process.env.__COMPAT_LAYER
      const prevOpencode = process.env.OPENCODE_STALE_TEST_VAR
      const prevCustom = process.env.BENCH_KEEP_TEST_VAR
      process.env.__COMPAT_LAYER = "HighDpiAware"
      process.env.OPENCODE_STALE_TEST_VAR = "stale"
      process.env.BENCH_KEEP_TEST_VAR = "keep"
      try {
        const env = buildIsolatedEnv(join(dir, "home"), {
          OPENCODE_NO_LOCAL_SERVER: "1",
        })
        const upperKeys = new Set(Object.keys(env).map((k) => k.toUpperCase()))
        expect(upperKeys.has("__COMPAT_LAYER")).toBe(false)
        expect(env.OPENCODE_STALE_TEST_VAR).toBeUndefined()
        expect(env.BENCH_KEEP_TEST_VAR).toBe("keep")
        expect(env.OPENCODE_NO_LOCAL_SERVER).toBe("1")
      } finally {
        if (prevUpper === undefined) delete process.env.__COMPAT_LAYER
        else process.env.__COMPAT_LAYER = prevUpper
        if (prevOpencode === undefined) delete process.env.OPENCODE_STALE_TEST_VAR
        else process.env.OPENCODE_STALE_TEST_VAR = prevOpencode
        if (prevCustom === undefined) delete process.env.BENCH_KEEP_TEST_VAR
        else process.env.BENCH_KEEP_TEST_VAR = prevCustom
      }
    })
  })
})

describe("normalizeWinWorkDir", () => {
  test("accepts nested absolute Windows and UNC paths and normalizes separators", () => {
    expect(normalizeWinWorkDir("C:\\Users\\demo\\AppData\\Local\\Temp\\opencode-upd-bench-abc\\")).toBe(
      "C:\\Users\\demo\\AppData\\Local\\Temp\\opencode-upd-bench-abc",
    )
    expect(normalizeWinWorkDir("\\\\?\\C:/Users/demo/Temp/opencode-upd-bench-o'brien $1 (a)/")).toBe(
      "C:\\Users\\demo\\Temp\\opencode-upd-bench-o'brien $1 (a)",
    )
    expect(normalizeWinWorkDir("\\\\server\\share\\opencode-upd-bench-abc")).toBe(
      "\\\\server\\share\\opencode-upd-bench-abc",
    )
  })

  test("rejects empty, relative, drive-root, and shallow top-level paths", () => {
    expect(normalizeWinWorkDir("")).toBeNull()
    expect(normalizeWinWorkDir("   ")).toBeNull()
    expect(normalizeWinWorkDir("C:\\")).toBeNull()
    expect(normalizeWinWorkDir("C:")).toBeNull()
    expect(normalizeWinWorkDir("C:\\Windows")).toBeNull()
    expect(normalizeWinWorkDir("C:\\Temp\\")).toBeNull()
    expect(normalizeWinWorkDir("relative\\bench\\dir")).toBeNull()
    expect(normalizeWinWorkDir("/tmp/opencode-upd-bench-abc")).toBeNull()
    expect(normalizeWinWorkDir("\\\\server\\share")).toBeNull()
  })
})

describe("collectRecordedPids", () => {
  test("collects PIDs from apply.log (including truncated and nested), apply-timing.json, and launch trace", async () => {
    await withTempDir("opencode-upd-bench-pids-", (dir) => {
      const updates = join(dir, "updates")
      const home = join(dir, "home")
      const nestedUpdates = join(home, "xdg", "state", "updates")
      mkdirSync(updates, { recursive: true })
      mkdirSync(nestedUpdates, { recursive: true })
      const tracePath = join(dir, "relaunch-trace.jsonl")

      writeFileSync(
        join(updates, "apply.log"),
        [
          "[pid 1101] started C:\\Users\\demo\\app.exe (pid 1102); spawn took 500 us [+1200 us]",
          "[pid 1101] started C:\\Users\\demo\\app.exe (pid 1103)",
          "[pid 1104] spawned replacement pid 1105",
          "[pid 9999] launched /Applications/App.app (pid 9999)",
        ].join("\n"),
      )
      writeFileSync(
        join(nestedUpdates, "apply.log"),
        "[pid 1201] started C:\\Users\\demo\\app.exe (pid 1202); spawn took 100 us [+200 us]\n",
      )
      writeFileSync(join(updates, "apply-timing.json"), JSON.stringify({ pid: 1301, child_pid: 1302 }))
      writeFileSync(join(nestedUpdates, "apply-timing.json"), "{truncated")
      writeFileSync(
        tracePath,
        [
          JSON.stringify({ v: 1, pid: 1401 }),
          "{bad json line",
          JSON.stringify({ v: 1, pid: -5 }),
          JSON.stringify({ v: 1, pid: 14.5 }),
          JSON.stringify({ v: 1, pid: 9999 }),
        ].join("\n"),
      )

      const found = new Set<number>()
      collectRecordedPids({ updates, home, tracePath, target: found, excludePid: 9999 })
      expect([...found].sort((a, b) => a - b)).toEqual([1101, 1102, 1103, 1104, 1105, 1201, 1202, 1301, 1302, 1401])
    })
  })

  test("ignores missing directories and files", async () => {
    await withTempDir("opencode-upd-bench-empty-", (dir) => {
      const found = new Set<number>()
      collectRecordedPids({
        updates: join(dir, "missing-updates"),
        home: join(dir, "missing-home"),
        tracePath: join(dir, "missing-trace.jsonl"),
        target: found,
      })
      expect(found.size).toBe(0)
    })
  })
})

describe("run-update-restart teardown", () => {
  test("propagates errors without emitting stdout metrics and removes scratch dir", async () => {
    await withTempDir("opencode-upd-bench-cli-", (dir) => {
      const scratchParent = join(dir, "scratch")
      const fakeExe = join(dir, "fake-app.exe")
      const fakeFixture = join(dir, "fixture.json")
      writeFileSync(fakeExe, "stub")
      writeFileSync(fakeFixture, "{}")
      const script = join(import.meta.dir, "run-update-restart.ts")

      const env: Record<string, string> = {}
      for (const [k, v] of Object.entries(process.env)) {
        if (v !== undefined && !k.startsWith("OPENCODE_UPDATE_")) env[k] = v
      }
      env.OPENCODE_UPDATE_BENCH_DIR = scratchParent

      const res = Bun.spawnSync(
        [process.execPath, script, "--exe", fakeExe, "--fixture", fakeFixture, "--mode", "full-click"],
        { env, stdout: "pipe", stderr: "pipe", windowsHide: true },
      )
      expect(res.exitCode).not.toBe(0)
      expect(new TextDecoder().decode(res.stdout).trim()).toBe("")
      expect(new TextDecoder().decode(res.stderr)).toContain("OPENCODE_UPDATE_CLICK_SCRIPT")
      expect(existsSync(scratchParent)).toBe(true)
      expect(readdirSync(scratchParent)).toEqual([])
      rmSync(scratchParent, { recursive: true, force: true })
    })
  })
})

if (process.platform === "win32") {
  describe("Windows process reaping", () => {
    test("killPidTree waits until the target process exits and ignores self/invalid PIDs", async () => {
      killPidTree(0)
      killPidTree(-42)
      killPidTree(Number.NaN)
      killPidTree(process.pid)
      expect(isPidAlive(process.pid)).toBe(true)

      const child = Bun.spawn([process.execPath, "-e", "setTimeout(() => {}, 30000)"], {
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
        windowsHide: true,
      })
      try {
        await Bun.sleep(50)
        expect(isPidAlive(child.pid)).toBe(true)
        killPidTree(child.pid, 5_000)
        expect(isPidAlive(child.pid)).toBe(false)
      } finally {
        try {
          child.kill()
        } catch {}
        await child.exited.catch(() => {})
      }
    })

    test("sweepWindowsRunProcesses reaps orphans and work/appId matches while sparing unrelated processes", async () => {
      await withTempDir("opencode-upd-bench-o'brien $1 (a)-", async (work) => {
        const appId = `opencode.perf.update.test.${process.pid}.${Date.now()}`
        const procs: Array<ReturnType<typeof Bun.spawn>> = []
        const extraPids: number[] = []
        const spawnSleeper = (extraArgs: string[] = []) => {
          const p = Bun.spawn([process.execPath, "-e", "setTimeout(() => {}, 60000)", ...extraArgs], {
            stdin: "ignore",
            stdout: "ignore",
            stderr: "ignore",
            windowsHide: true,
          })
          procs.push(p)
          return p
        }

        try {
          // Anchor created before all test processes so unrelated ones are NOT spared solely by age.
          const anchor = spawnSleeper()
          await Bun.sleep(50)

          // Unrelated sibling processes with prefix-colliding path and app-id must survive.
          const unrelatedPrefix = spawnSleeper([
            "--launch-trace",
            `${work}2\\relaunch-trace.jsonl`,
            `--app-id=${appId}9`,
          ])
          const unrelatedPlain = spawnSleeper()

          // Matching processes (special-char work path in argv, ExecutablePath inside work, and exact --app-id) must be reaped.
          const matchWork = spawnSleeper(["--launch-trace", join(work, "relaunch-trace.jsonl")])
          const matchAppId = spawnSleeper([`--app-id=${appId}`])
          let matchExe: ReturnType<typeof Bun.spawn> | null = null
          try {
            const exeCopy = join(work, "worker.exe")
            linkSync(process.execPath, exeCopy)
            matchExe = Bun.spawn([exeCopy, "-e", "setTimeout(() => {}, 60000)"], {
              stdin: "ignore",
              stdout: "ignore",
              stderr: "ignore",
              windowsHide: true,
            })
            procs.push(matchExe)
          } catch {
            // Skip ExecutablePath check if temp dir is on a different volume than the Bun binary.
          }

          // Orphaned grandchild whose parent exits before the sweep runs must be reaped.
          const midParent = Bun.spawn(
            [
              process.execPath,
              "-e",
              "const c = Bun.spawn([process.execPath, '-e', 'setTimeout(() => {}, 60000)'], { stdin: 'ignore', stdout: 'ignore', stderr: 'ignore', windowsHide: true, detached: true }); console.log(c.pid); c.unref(); process.exit(0);",
            ],
            { stdin: "ignore", stdout: "pipe", stderr: "ignore", windowsHide: true },
          )
          const midPid = midParent.pid
          const orphanPid = Number((await new Response(midParent.stdout).text()).trim())
          await midParent.exited
          expect(Number.isInteger(orphanPid) && orphanPid > 0).toBe(true)
          extraPids.push(orphanPid)

          await Bun.sleep(80)
          expect(isPidAlive(anchor.pid)).toBe(true)
          expect(isPidAlive(unrelatedPrefix.pid)).toBe(true)
          expect(isPidAlive(unrelatedPlain.pid)).toBe(true)
          expect(isPidAlive(matchWork.pid)).toBe(true)
          expect(isPidAlive(matchAppId.pid)).toBe(true)
          if (matchExe) expect(isPidAlive(matchExe.pid)).toBe(true)
          expect(isPidAlive(midPid)).toBe(false)
          expect(isPidAlive(orphanPid)).toBe(true)

          // Root work path must be rejected and spare unrelated processes.
          sweepWindowsRunProcesses({
            work: "C:\\",
            selfPid: anchor.pid,
            timeoutMs: 3_000,
          })
          expect(isPidAlive(unrelatedPlain.pid)).toBe(true)
          expect(isPidAlive(matchWork.pid)).toBe(true)

          sweepWindowsRunProcesses({
            work,
            appId,
            seedPids: [midPid],
            exitedSeedPids: [midPid],
            selfPid: anchor.pid,
            timeoutMs: 5_000,
          })

          expect(isPidAlive(matchWork.pid)).toBe(false)
          expect(isPidAlive(matchAppId.pid)).toBe(false)
          if (matchExe) expect(isPidAlive(matchExe.pid)).toBe(false)
          expect(isPidAlive(orphanPid)).toBe(false)
          expect(isPidAlive(anchor.pid)).toBe(true)
          expect(isPidAlive(unrelatedPrefix.pid)).toBe(true)
          expect(isPidAlive(unrelatedPlain.pid)).toBe(true)
        } finally {
          for (const pid of extraPids) killPidTree(pid, 2_000)
          for (const p of procs) {
            killPidTree(p.pid, 2_000)
            await p.exited.catch(() => {})
          }
        }
      })
    }, 20_000)
  })
}

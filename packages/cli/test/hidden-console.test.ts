import { describe, expect, test } from "bun:test"
import { writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { fileURLToPath } from "node:url"

// The detached service owns no console, so every console child it spawns in-process (git
// probes, plugin spawnSync, MCP cmd shims) allocates a fresh one - and the default terminal
// hands that to a visible window (#52266). These tests take a service-shaped process (no
// console), attach the console the service now attaches at start, and ask Windows - not our
// code - whether anything painted and whether children inherit instead of allocating.
//
// Each case runs in a fresh child bun process: a service attaches exactly once at startup,
// and FreeConsole/Alloc cycles in one process are not what ships (and, measured, are not
// even reliable). Grandchildren are spawned from a script file, not `-e`: measured, the
// console-sharing behaviour we assert is only faithful for the file form.

const module = fileURLToPath(new URL("../src/services/hidden-console.ts", import.meta.url))

const grandchildSource = `
const { dlopen } = require("bun:ffi")
const k = dlopen("kernel32.dll", {
  GetConsoleProcessList: { args: ["ptr", "u32"], returns: "u32" },
})
try {
  const buffer = new Uint32Array(32)
  process.stdout.write(String(k.symbols.GetConsoleProcessList(buffer, buffer.length)))
} finally {
  k.close()
}
`

function writeGrandchild(name: string): string {
  const path = join(tmpdir(), `opencode-hidden-console-${name}.ts`)
  writeFileSync(path, grandchildSource)
  return path
}

async function runInFreshProcess(caseBody: string): Promise<Record<string, unknown>> {
  const script = `
    const m = await import(${JSON.stringify(module)});
    let out = {};
    ${caseBody}
    process.stdout.write(JSON.stringify(out));
  `
  const probe = Bun.spawnSync([process.execPath, "-e", script], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })
  if (probe.exitCode !== 0) {
    // Surface the child's own failure, not just the exit code.
    throw new Error(`child failed: ${probe.stderr.toString()}`)
  }
  return JSON.parse(probe.stdout.toString())
}

describe.skipIf(process.platform !== "win32")("hidden service console", () => {
  test("a console-less process acquires a console that never paints", async () => {
    const out = await runInFreshProcess(`
      m.freeConsole();
      const before = m.consoleAttached();
      const status = m.attachHiddenConsole();
      const second = m.attachHiddenConsole();
      out = { before, status, second, attached: m.consoleAttached(), visible: m.consoleWindowVisible() };
    `)
    expect(out.before).toBe(false)
    expect(["no-window", "hidden"]).toContain(String(out.status))
    expect(out.attached).toBe(true)
    expect(out.visible).toBe(false)
    // The service-restart-in-process case: attach must not fail or stack.
    expect(out.second).toBe("already-attached")
  })

  test("console children inherit the hidden console instead of allocating their own", async () => {
    const grandchild = writeGrandchild("inherit")
    const out = await runInFreshProcess(`
      m.freeConsole();
      const status = m.attachHiddenConsole();
      // A console-subsystem grandchild reports the process list of the console it ended up
      // on. Two or more means it joined ours; one would mean it allocated a fresh console.
      const child = Bun.spawnSync([process.execPath, "run", ${JSON.stringify(grandchild)}], {
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      });
      out = { status, childCount: Number(child.stdout.toString()), visible: m.consoleWindowVisible() };
    `)
    expect(["no-window", "hidden"]).toContain(String(out.status))
    expect(out.childCount).toBeGreaterThanOrEqual(2)
    expect(out.visible).toBe(false)
  })

  test("the Windows 10 fallback attaches a console whose window never appears on-screen", async () => {
    // Force the pre-24H2 path even on a machine that has the modern API, so the fallback
    // that covers Windows 10 is exercised everywhere. "Never appears" means: not shown, and
    // if a child re-shows it, parked off-screen as a tool window (consoleWindowVisible
    // checks both, because IsWindowVisible alone was measured to go true on a child spawn).
    const out = await runInFreshProcess(`
      m.freeConsole();
      const status = m.attachHiddenConsole({ classic: true });
      out = { status, attached: m.consoleAttached(), visible: m.consoleWindowVisible(), count: m.consoleProcessCount() };
    `)
    expect(out.status).toBe("hidden")
    expect(out.attached).toBe(true)
    expect(out.visible).toBe(false)
    expect(out.count).toBeGreaterThanOrEqual(1)
  })
})

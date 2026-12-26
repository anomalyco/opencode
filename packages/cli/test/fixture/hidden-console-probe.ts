import { dlopen } from "bun:ffi"
import { HiddenConsole } from "#hidden-console"

function inspectConsole() {
  const kernel32 = dlopen("kernel32.dll", {
    GetConsoleProcessList: { args: ["buffer", "u32"], returns: "u32" },
    GetConsoleWindow: { args: [], returns: "u64" },
  })
  try {
    const pids = new Uint32Array(4)
    const count = kernel32.symbols.GetConsoleProcessList(pids, pids.length)
    const hwnd = kernel32.symbols.GetConsoleWindow().toString()
    return { count, hwnd }
  } finally {
    kernel32.close()
  }
}

if (process.argv.includes("--child")) {
  process.stdout.write(JSON.stringify(inspectConsole()))
  process.exit(0)
}

const before = inspectConsole()
const first = HiddenConsole.attach()
const second = HiddenConsole.attach()
const after = inspectConsole()

const child = Bun.spawn([process.execPath, import.meta.filename, "--child"], {
  stdout: "pipe",
  stderr: "pipe",
  windowsHide: false,
})
const [exitCode, stdout, stderr] = await Promise.all([
  child.exited,
  new Response(child.stdout).text(),
  new Response(child.stderr).text(),
])
if (exitCode !== 0) throw new Error(`child probe exited with ${exitCode}: ${stderr}`)

process.stderr.write("STDERR_OK\n")
process.stdout.write(
  JSON.stringify({
    before,
    first: first ?? null,
    second: second ?? null,
    after,
    child: JSON.parse(stdout),
  }),
)

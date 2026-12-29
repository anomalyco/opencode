// H.4 proof: sends the same simulation UI requests to the TS and the Rust `OPENCODE_DRIVE` endpoints, checks
// every response against the protocol schema (`packages/protocol/src/simulation.ts`), and compares the captures.
//
//   bun run parity/scenarios/H.4/drive.ts
//
// One TS server runs in simulation mode (`OPENCODE_SIMULATE=1`) in a fresh sandbox home, never the user's service.
// Each client runs headless against it with its own drive manifest. Captures go to `parity/out/H.4/` (ignored by git).
// Build the Rust binary first (`cargo build -p opencode-cli --bin opencode-native`) or set OPENCODE_RS_BIN.

import { mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { Schema } from "effect"
import { Frontend, Handshake } from "@opencode/protocol/simulation"
import { Terminal } from "@opencode/protocol/simulation/terminal"
import { buildRust, command, parityRoot, sandbox, type Side } from "../../cli/client"
import { connectDrive } from "../../sim/drive"

const viewport = { cols: 100, rows: 30 }
const password = "drive-parity"

// Each step: the request, the schema its result must decode with (none: an error is expected), the capture name to
// keep, and whether to repeat a `ui.matches` until it is true.
type Step = {
  method: string
  params?: unknown
  result?: Schema.ConstraintDecoder<unknown>
  capture?: string
  until?: boolean
}
const steps: Step[] = [
  {
    method: "simulation.handshake",
    params: {
      client: { name: "drive-parity", version: "1" },
      expectedRole: "ui",
      offeredVersions: [1],
      requiredCapabilities: ["ui.type", "ui.capture"],
      optionalCapabilities: [],
    },
    result: Handshake.Response,
  },
  { method: "ui.matches", params: { text: "ctrl+p commands" }, result: Frontend.Matches, until: true },
  { method: "ui.capture", result: Terminal.CapturedFrame, capture: "home" },
  { method: "ui.type", params: { text: "hello drive" }, result: Frontend.State },
  { method: "ui.matches", params: { text: "hello drive" }, result: Frontend.Matches },
  { method: "ui.capture", result: Terminal.CapturedFrame, capture: "typed" },
  // The simulated server has no provider, so both clients answer a submit with the integration dialog.
  { method: "ui.enter", result: Frontend.State },
  { method: "ui.matches", params: { text: "Popular" }, result: Frontend.Matches, until: true },
  { method: "ui.capture", result: Terminal.CapturedFrame, capture: "submitted" },
  { method: "ui.press", params: { key: "escape" }, result: Frontend.State },
  { method: "ui.press", params: { key: "backspace" }, result: Frontend.State },
  { method: "ui.press", params: { key: "a", modifiers: { ctrl: true } }, result: Frontend.State },
  { method: "ui.arrow", params: { direction: "right" }, result: Frontend.State },
  { method: "ui.mouse", params: { action: "move", x: 10, y: 5 }, result: Frontend.State },
  { method: "ui.mouse", params: { action: "scroll", x: 10, y: 5, direction: "down" }, result: Frontend.State },
  { method: "ui.mouse", params: { action: "move", x: 100, y: 5 } },
  { method: "ui.resize", params: { cols: 90, rows: 28 }, result: Frontend.State },
  { method: "ui.capture", result: Terminal.CapturedFrame, capture: "edited-resized" },
  // TS lists its renderables; the Rust TUI has no renderable numbers and lists none (`T14a-drive-capabilities`).
  { method: "ui.state", result: Frontend.State },
]

const box = await sandbox({ OPENCODE_PASSWORD: password })
await mkdir(path.join(box.env.XDG_CONFIG_HOME, "opencode"), { recursive: true })
await writeFile(
  path.join(box.env.XDG_CONFIG_HOME, "opencode", "cli.json"),
  // The TS CLI from source is the `local` channel, which shows the DevTools bar by default.
  JSON.stringify({ experimental: { "new-designs": true }, animations: false, debug: { devtools: false } }),
)
await buildRust(["rs"])
// The server asks the kernel for its port at bind time and prints the address it bound, so no other parity run can
// take a checked-then-bound port in between (flakes-n).
const serve = Bun.spawn(command("ts", ["serve", "--port", "0"]), {
  cwd: box.cwd,
  env: { ...box.env, OPENCODE_SIMULATE: "1" },
  stdout: Bun.file(path.join(box.root, "server.stdout")),
  stderr: Bun.file(path.join(box.root, "server.log")),
})
const children: { kill(): void }[] = [serve]
process.on("exit", () => children.forEach((child) => child.kill()))

const report: Record<string, unknown> = {}
try {
  const server = await waitForEndpoint(path.join(box.root, "server.stdout"), /server listening on (http:\/\/\S+)/)
  await waitForServer(server)
  const results = {} as Record<Side, Awaited<ReturnType<typeof drive>>>
  for (const side of ["ts", "rs"] as const) results[side] = await drive(side, server)
  const out = path.join(parityRoot, "out", "H.4")
  await mkdir(out, { recursive: true })
  for (const side of ["ts", "rs"] as const)
    for (const [name, frame] of Object.entries(results[side].captures))
      await writeFile(path.join(out, `${name}.${side}.txt`), text(frame) + "\n")
  for (const name of Object.keys(results.ts.captures)) {
    const ts = results.ts.captures[name]
    const rs = results.rs.captures[name]
    report[name] = compare(ts, rs)
  }
  report.responses = steps.map((step, index) => ({
    method: step.method,
    ts: results.ts.outcomes[index],
    rs: results.rs.outcomes[index],
  }))
  await writeFile(path.join(out, "report.json"), JSON.stringify(report, null, 2) + "\n")
  console.log(JSON.stringify(report, null, 2))
} finally {
  children.forEach((child) => child.kill())
}

async function drive(side: Side, server: string) {
  const registry = path.join(box.root, `drive-${side}`)
  await mkdir(registry, { recursive: true })
  await writeFile(
    path.join(registry, "parity.json"),
    JSON.stringify({
      // The client binds its own UI endpoint; it never uses the backend one (the TUI does not connect to it).
      endpoints: { ui: "ws://127.0.0.1:0", backend: "ws://127.0.0.1:0" },
      viewport,
    }),
  )
  const client = Bun.spawn(command(side, ["--server", server]), {
    cwd: box.cwd,
    env: {
      ...box.env,
      OPENCODE_DRIVE: "parity",
      DRIVE_REGISTRY_DIR: registry,
      OPENCODE_DRIVE_RENDERER: "headless",
      TERM: "xterm-256color",
    },
    stdin: "ignore",
    stdout: Bun.file(path.join(box.root, `${side}.stdout`)),
    stderr: Bun.file(path.join(box.root, `${side}.stderr`)),
  })
  children.push(client)
  const endpoint = await waitForEndpoint(
    path.join(box.root, `${side}.stderr`),
    /opencode drive ui websocket: (ws:\/\/\S+)/,
  )
  const drive = await connectDrive(endpoint, side)
  const call = drive.call
  const captures: Record<string, Terminal.CapturedFrame> = {}
  const outcomes: unknown[] = []
  for (const step of steps) {
    console.error(`${side} ${step.method} ${JSON.stringify(step.params ?? {})}`)
    const deadline = Date.now() + 30_000
    let response = await call(step.method, step.params)
    while (step.until && response.result !== true && Date.now() < deadline) {
      await Bun.sleep(50)
      response = await call(step.method, step.params)
    }
    if (response.error) {
      outcomes.push({ error: response.error.message })
      continue
    }
    if (!step.result) throw new Error(`${side} ${step.method}: expected an error, got a result`)
    const decoded = Schema.decodeUnknownSync(step.result)(response.result)
    if (step.capture) captures[step.capture] = decoded as Terminal.CapturedFrame
    outcomes.push(summary(step.method, decoded))
  }
  drive.close()
  client.kill()
  await client.exited
  return { captures, outcomes }
}

// What the report keeps of a decoded result: TS states list hundreds of renderables, so only their count stays.
function summary(method: string, decoded: unknown) {
  if (method === "simulation.handshake") return { capabilities: (decoded as Handshake.Response).capabilities }
  if (method === "ui.capture") {
    const frame = decoded as Terminal.CapturedFrame
    return { cols: frame.cols, rows: frame.rows, cursor: frame.cursor }
  }
  if (method === "ui.matches") return decoded
  const state = decoded as Frontend.State
  return { editor: state.focused.editor, elements: state.elements.length }
}

function text(frame: Terminal.CapturedFrame) {
  return frame.lines
    .map((line) =>
      line.spans
        .map((span) => span.text)
        .join("")
        .trimEnd(),
    )
    .join("\n")
}

// Cells that differ in text, colors, or attributes, and the rows with a text difference.
function compare(ts: Terminal.CapturedFrame, rs: Terminal.CapturedFrame) {
  const cells = (frame: Terminal.CapturedFrame) =>
    frame.lines.map((line) =>
      line.spans.flatMap((span) => {
        const chars = [...span.text]
        return Array.from({ length: span.width }, (_, index) => ({
          char: chars[index] ?? "",
          style: JSON.stringify([span.fg, span.bg, span.attributes]),
        }))
      }),
    )
  const a = cells(ts)
  const b = cells(rs)
  let textCells = 0
  const styles: { x: number; y: number; char: string; ts: string; rs?: string }[] = []
  a.forEach((row, y) =>
    row.forEach((cell, x) => {
      const other = b[y]?.[x]
      if (other?.char !== cell.char) textCells++
      if (other?.style !== cell.style) styles.push({ x, y, char: cell.char, ts: cell.style, rs: other?.style })
    }),
  )
  const styleCells = styles.length
  const tsRows = text(ts).split("\n")
  const rsRows = text(rs).split("\n")
  const rows = tsRows.flatMap((row, y) => (row === rsRows[y] ? [] : [{ y, ts: row, rs: rsRows[y] }]))
  // The first few style differences, enough to tell a cursor cell from a theme difference.
  return { size: [ts.cols, ts.rows, rs.cols, rs.rows], textCells, styleCells, rows, styles: styles.slice(0, 5) }
}

async function waitForServer(url: string) {
  const deadline = Date.now() + 60_000
  while (Date.now() < deadline) {
    const ok = await fetch(`${url}/api/health`).then(
      () => true,
      () => false,
    )
    if (ok) return
    await Bun.sleep(200)
  }
  throw new Error("the simulated server did not start")
}

// The endpoint a process printed after binding: the only way to learn the port it asked the kernel for.
async function waitForEndpoint(file: string, pattern: RegExp) {
  const deadline = Date.now() + 60_000
  while (Date.now() < deadline) {
    const match = pattern.exec(
      await Bun.file(file)
        .text()
        .catch(() => ""),
    )
    if (match?.[1]) return match[1]
    await Bun.sleep(100)
  }
  throw new Error(`no ${pattern} line in ${file}`)
}

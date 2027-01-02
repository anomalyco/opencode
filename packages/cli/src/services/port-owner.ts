import { AppProcess } from "@opencode/util/process"
import { Duration, Effect } from "effect"
import { ChildProcess } from "effect/process"
import net from "node:net"

export * as PortOwner from "./port-owner"

// Best effort: names the process listening on a TCP port so a failed bind can say who holds it.
export const describe = Effect.fnUntraced(function* (
  port: number,
  hostname?: string,
  timeout: Duration.Input = "1 second",
) {
  if (process.platform === "win32") {
    const pid = windowsListeners(yield* run("netstat", ["-ano"], timeout)).find(
      (listener) => listener.port === String(port) && matches(listener.address, hostname),
    )?.pid
    if (pid === undefined) return undefined
    const image = (yield* run("tasklist", ["/FI", `PID eq ${pid}`, "/FO", "CSV", "/NH"], timeout)).match(/^"([^"]+)"/)
    return image ? `PID ${pid} (${image[1]})` : `PID ${pid}`
  }
  const pid = listeners(yield* run("lsof", ["-nP", `-iTCP:${port}`, "-sTCP:LISTEN", "-Fpn"], timeout)).find(
    (listener) => matches(listener.address, hostname),
  )?.pid
  if (pid === undefined) return undefined
  const command = (yield* run("ps", ["-o", "command=", "-p", pid], timeout)).replace(/\s+/g, " ")
  if (!command) return `PID ${pid}`
  return `PID ${pid} (${command.length > 200 ? command.slice(0, 199) + "…" : command})`
})

// Bun.serve collapses WSAEACCES (10013, a port refused by Windows with no listener) into EADDRINUSE,
// hiding the only signal that separates an excluded port from one another process holds. Probe with
// node:net to read the underlying Winsock error before deciding whether the service can move.
export const kernelRefused = Effect.fnUntraced(function* (
  port: number,
  hostname?: string,
  platform = process.platform,
) {
  if (platform !== "win32") return false
  const host = hostname?.replace(/^\[(.*)\]$/, "$1")
  return yield* Effect.promise((signal) =>
    new Promise<boolean>((resolve) => {
      const server = net.createServer()
      const onError = (error: NodeJS.ErrnoException) =>
        resolve(error.code === "EACCES" || error.code === "EPERM")
      signal.addEventListener(
        "abort",
        () => {
          server.off("error", onError)
          if (server.listening) server.close()
        },
        { once: true },
      )
      server.once("error", onError)
      server.listen({ port, host }, () => server.close(() => resolve(false)))
    }),
  ).pipe(Effect.timeout("1 second"), Effect.catch(() => Effect.succeed(false)))
})

// Windows refuses to bind a port in one of its excluded ranges (Hyper-V, WinNAT, WSL) with WSAEACCES;
// netsh only names the range for diagnostics. Returns the range, like "19405-19504".
export const reserved = Effect.fnUntraced(function* (
  port: number,
  hostname?: string,
  timeout: Duration.Input = "1 second",
  platform = process.platform,
) {
  if (platform !== "win32") return undefined
  const family = net.isIPv6(hostname?.replace(/^\[(.*)\]$/, "$1") ?? "") ? "ipv6" : "ipv4"
  const output = yield* run("netsh", ["interface", family, "show", "excludedportrange", "protocol=tcp"], timeout)
  return reservedRange(output, port)
})

export function reservedRange(output: string, port: number) {
  // Match only the rows of numbers: netsh localizes its headings.
  const range = output
    .split("\n")
    .map((line) => line.match(/^\s*(\d+)\s+(\d+)(?:\s+\*)?\s*$/))
    .find((row) => row !== null && Number(row[1]) <= port && port <= Number(row[2]))
  if (!range) return undefined
  return range[1] === range[2] ? range[1] : `${range[1]}-${range[2]}`
}

// A port in a Windows excluded range has no listener: the kernel refuses the bind itself. Windows and
// WSL reserve inside the dynamic port pool (and WSL mirrored networking hides a 4096-port block from
// netsh), so prefer the 0x7000 block used by defaultPort; if a real process holds it, let the OS pick.
// Only a managed service can move, because clients follow its registration file; a foreground listener
// must honour the port the user asked for.
export function fallbackPort(port: number | undefined, refused: boolean, managed: boolean) {
  if (!managed || port === undefined || !refused) return []
  const preferred = 0x7000 | (port & 0xfff)
  return preferred === port ? [0] : [preferred, 0]
}

// What to do about a port the service can't bind. On Windows the usual holder is an OpenCode server that stopped
// responding, so a new service can't take it over; name the process to end, since few users know about taskkill.
export function remedy(owner: string | undefined) {
  const holder = owner?.match(/^PID (\d+)(?: \((.+)\))?$/)
  const image = holder?.[2]
  if (process.platform !== "win32" || (image !== undefined && !/^(opencode.*|bun)\.exe$/i.test(image)))
    return "Configure another port with `opencode service set port <port>` and start the service again."
  const configure = "configure another port with `opencode service set port <port>`. Then start the service again."
  if (!holder)
    return `If an OpenCode process stopped responding, end opencode.exe, opencode-cli.exe or bun.exe in Task Manager's Details tab, or ${configure}`
  const end = `end it in Task Manager's Details tab or with \`taskkill /PID ${holder[1]} /F\``
  // Without the image name (tasklist failed), the PID may or may not be OpenCode.
  if (image === undefined || image.toLowerCase() === "bun.exe")
    return `If it is an OpenCode process that stopped responding, ${end}; otherwise ${configure}`
  return `It is likely an OpenCode process that stopped responding: ${end}, or ${configure}`
}
const run = Effect.fnUntraced(function* (command: string, args: ReadonlyArray<string>, timeout: Duration.Input) {
  const appProcess = yield* AppProcess.Service
  return yield* appProcess
    .run(ChildProcess.make(command, args, { stdin: "ignore", killSignal: "SIGKILL" }), {
      timeout,
      maxOutputBytes: 1024 * 1024,
    })
    .pipe(
      Effect.map((result) => (result.exitCode === 0 ? result.stdout.toString("utf8").trim() : "")),
      Effect.orElseSucceed(() => ""),
    )
})

function listeners(output: string) {
  const found: { pid: string; address: string }[] = []
  let pid: string | undefined
  for (const line of output.split("\n")) {
    if (line.startsWith("p")) pid = /^\d+$/.test(line.slice(1)) ? line.slice(1) : undefined
    if (line.startsWith("n") && pid !== undefined)
      found.push({ pid, address: line.slice(1, line.lastIndexOf(":")).replace(/^\[(.*)\]$/, "$1") })
  }
  return found
}

// `netstat -ano` rows are protocol, local address, foreign address, state and PID. The state is localized, but a
// listening socket's foreign port is always 0. Wildcard addresses become `*`, as lsof prints them.
function windowsListeners(output: string) {
  return output.split("\n").flatMap((line) => {
    const columns = line.trim().split(/\s+/)
    const local = columns[1]
    const pid = columns.at(-1)
    if (columns[0] !== "TCP" || local === undefined || !columns[2]?.endsWith(":0") || !pid || !/^\d+$/.test(pid))
      return []
    const address = local.slice(0, local.lastIndexOf(":")).replace(/^\[(.*)\]$/, "$1")
    return [
      {
        pid,
        port: local.slice(local.lastIndexOf(":") + 1),
        address: address === "0.0.0.0" || address === "::" ? "*" : address,
      },
    ]
  })
}

// lsof shows wildcard listeners as `*`; those also hold the port for any specific address.
function matches(address: string, hostname: string | undefined) {
  const host = hostname?.replace(/^\[(.*)\]$/, "$1")
  if (host === undefined || net.isIP(host) === 0 || host === "0.0.0.0" || host === "::") return true
  return address === "*" || address === host
}

export * as AcpConnection from "./connection.js"

import {
  ClientSideConnection,
  PROTOCOL_VERSION,
  RequestError,
  ndJsonStream,
  type InitializeResponse,
  type RequestPermissionRequest,
  type RequestPermissionResponse,
  type SessionNotification,
} from "@agentclientprotocol/sdk"
import { Effect } from "effect"

export interface Spec {
  readonly command: string
  readonly args: ReadonlyArray<string>
  readonly cwd: string
  readonly env?: Readonly<Record<string, string>>
}

export interface Handlers {
  readonly sessionUpdate: (notification: SessionNotification) => void
  readonly requestPermission: (request: RequestPermissionRequest) => Promise<RequestPermissionResponse>
}

export interface Interface {
  readonly rpc: ClientSideConnection
  readonly initialized: InitializeResponse
  /** Settles when the process ends, with a message that includes the last of its stderr. */
  readonly exited: Promise<string>
  /** Runs a request, failing with the exit message when the process ends first. */
  readonly guard: <A>(request: Promise<A>) => Promise<A>
  readonly pid: number
  /** Kills the process and everything it started. */
  readonly close: () => void
}

/** The agent answered a request with an authentication error. */
export class AuthRequired extends Error {
  constructor(message: string) {
    super(message)
    this.name = "AcpAuthRequired"
  }
}

export class Exited extends Error {
  constructor(message: string) {
    super(message)
    this.name = "AcpExited"
  }
}

/** JSON-RPC code ACP agents use for `auth_required`. */
export const AUTH_CODE = -32000

export const isAuthError = (error: unknown) => error instanceof AuthRequired || (error instanceof RequestError && error.code === AUTH_CODE)

const STDERR_TAIL = 2_000

// Each harness runs in its own process group, which would outlive opencode, so they are killed on exit.
const running = new Set<number>()
const watching = { exit: false }

export async function open(spec: Spec, handlers: Handlers): Promise<Interface> {
  const proc = Bun.spawn([spec.command, ...spec.args], {
    cwd: spec.cwd,
    env: { ...process.env, ...spec.env },
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
    // Own process group, so closing can kill the whole tree.
    detached: process.platform !== "win32",
  })
  running.add(proc.pid)
  if (!watching.exit) {
    watching.exit = true
    process.once("exit", () => running.forEach(kill))
  }
  const stderr = { text: "" }
  void proc.stderr
    .pipeTo(
      new WritableStream<Uint8Array>({
        write: (chunk) => {
          stderr.text = (stderr.text + new TextDecoder().decode(chunk)).slice(-STDERR_TAIL)
        },
      }),
    )
    .catch(() => undefined)
  const exited = proc.exited.then((code) => {
    running.delete(proc.pid)
    const tail = stderr.text.trim()
    return `${spec.command} exited with code ${code}${tail ? `: ${tail}` : ""}`
  })
  const stdin = new WritableStream<Uint8Array>({
    write: (chunk) => {
      proc.stdin.write(chunk)
      proc.stdin.flush()
    },
    close: () => {
      proc.stdin.end()
    },
  })
  const close = () => kill(proc.pid)
  // A dying process closes the stream just before `exited` settles, so a closed stream waits briefly for the reason.
  const explain = async (error: unknown): Promise<never> => {
    if (error instanceof RequestError) throw error
    const message = await Promise.race([exited, Bun.sleep(1_000).then(() => undefined)])
    throw message === undefined ? error : new Exited(message)
  }
  const guard = <A>(request: Promise<A>) =>
    Promise.race([request.catch(explain), exited.then((message) => Promise.reject(new Exited(message)))])
  const rpc = new ClientSideConnection(
    () => ({
      sessionUpdate: (notification) => handlers.sessionUpdate(notification),
      requestPermission: (request) => handlers.requestPermission(request),
    }),
    ndJsonStream(stdin, proc.stdout),
  )
  const initialized = await guard(
    rpc.initialize({
      protocolVersion: PROTOCOL_VERSION,
      // opencode owns neither files nor terminals for the harness: it reads and writes with its own tools.
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
      clientInfo: { name: "opencode", version: "1.0.0" },
    }),
  ).catch((error) => {
    close()
    throw error
  })
  return { rpc, initialized, exited, guard, pid: proc.pid, close }
}

export function kill(pid: number) {
  if (process.platform === "win32") {
    Bun.spawn(["taskkill", "/PID", String(pid), "/T", "/F"], { stdout: "ignore", stderr: "ignore" })
    return
  }
  // A failure means the group is already gone.
  Effect.runSync(Effect.try(() => process.kill(-pid, "SIGKILL")).pipe(Effect.ignore))
}

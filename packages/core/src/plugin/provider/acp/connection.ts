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
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Cause, Effect, Exit, ManagedRuntime, Queue, Scope, Stream } from "effect"
import { ChildProcess } from "effect/process"
import { ChildProcessSpawner } from "effect/process/ChildProcessSpawner"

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

// The repo's cross-platform spawner (cross-spawn underneath): it finds npm `.cmd` shims on Windows, runs the harness
// in its own process group elsewhere and kills the whole tree (`taskkill /T /F` on Windows) when asked.
const runtime = { current: undefined as ManagedRuntime.ManagedRuntime<ChildProcessSpawner, never> | undefined }
const services = () => (runtime.current ??= ManagedRuntime.make(LayerNode.compile(CrossSpawnSpawner.node)))

export async function open(spec: Spec, handlers: Handlers): Promise<Interface> {
  const scope = Scope.makeUnsafe()
  const outgoing = Effect.runSync(Queue.unbounded<Uint8Array, Cause.Done>())
  const handle = await services().runPromise(
    Effect.gen(function* () {
      const spawner = yield* ChildProcessSpawner
      return yield* spawner.spawn(
        ChildProcess.make(spec.command, [...spec.args], {
          cwd: spec.cwd,
          env: spec.env,
          extendEnv: true,
          stdin: { stream: Stream.fromQueue(outgoing), endOnDone: true },
          stdout: "pipe",
          stderr: "pipe",
        }),
      )
    }).pipe(Scope.provide(scope)),
  )
  const stderr = { text: "" }
  void services()
    .runPromise(
      handle.stderr.pipe(
        Stream.decodeText(),
        Stream.runForEach((text) => Effect.sync(() => void (stderr.text = (stderr.text + text).slice(-STDERR_TAIL)))),
      ),
    )
    .catch(() => undefined)
  const exited = services()
    .runPromise(handle.exitCode)
    .then(
      (code) => {
        const tail = stderr.text.trim()
        return `${spec.command} exited with code ${code}${tail ? `: ${tail}` : ""}`
      },
      (error: unknown) => `${spec.command} failed: ${error instanceof Error ? error.message : String(error)}`,
    )
  const stdin = new WritableStream<Uint8Array>({
    write: (chunk) => void Queue.offerUnsafe(outgoing, chunk),
    close: () => void Queue.endUnsafe(outgoing),
  })
  const close = () =>
    void services()
      .runPromise(handle.kill({ killSignal: "SIGKILL" }).pipe(Effect.ignore, Effect.andThen(Scope.close(scope, Exit.void))))
      .catch(() => undefined)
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
    ndJsonStream(stdin, Stream.toReadableStream(handle.stdout)),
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
  return { rpc, initialized, exited, guard, pid: Number(handle.pid), close }
}

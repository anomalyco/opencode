import { spawn } from "node:child_process"
import { readFile } from "node:fs/promises"
import net from "node:net"
import path from "node:path"
import { Cause, Data, Duration, Effect, Schema, Semaphore } from "effect"
import type { Handoff } from "@opencode/schema/persistent-pty"

const ProtocolVersion = 9
const MaxFrameBytes = 8 * 1024 * 1024

const Lifecycle = Schema.Union([
  Schema.Struct({ status: Schema.Literal("running") }),
  Schema.Struct({
    status: Schema.Literal("exited"),
    exit_code: Schema.NullOr(Schema.Number),
    signal: Schema.optional(Schema.NullOr(Schema.String)),
  }),
  Schema.Struct({ status: Schema.Literal("failed"), message: Schema.String }),
])

const PtyInfo = Schema.Struct({
  title: Schema.String,
  user_title: Schema.NullOr(Schema.String),
  foreground_process: Schema.NullOr(Schema.String),
  cols: Schema.Number,
  rows: Schema.Number,
})

export const Metadata = Schema.Record(Schema.String, Schema.Unknown)
export type Metadata = typeof Metadata.Type

const PipeInfo = Schema.Struct({
  output_path: Schema.String,
  output_lines: Schema.Number,
  output_error: Schema.optional(Schema.NullOr(Schema.String)),
  metadata: Metadata,
})

export const ProcessInfo = Schema.Struct({
  id: Schema.Number,
  mode: Schema.Literals(["pty", "pipe"]),
  pid: Schema.NullOr(Schema.Number),
  command: Schema.Array(Schema.String),
  cwd: Schema.String,
  group_id: Schema.String,
  lifecycle: Lifecycle,
  output_head: Schema.Number,
  output_tail: Schema.Number,
  started_at: Schema.Number,
  exited_at: Schema.optional(Schema.NullOr(Schema.Number)),
  pty: Schema.optional(Schema.NullOr(PtyInfo)),
  pipe: Schema.optional(Schema.NullOr(PipeInfo)),
})
export type ProcessInfo = typeof ProcessInfo.Type

export type Signal = "SIGTERM" | "SIGINT" | "SIGKILL"

const Registration = Schema.Struct({
  instance_id: Schema.String,
  pid: Schema.Number,
  protocol: Schema.Number,
  socket: Schema.String,
  token: Schema.String,
  features: Schema.Array(Schema.String),
})
type Registration = typeof Registration.Type

export const WireResponse = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("pong"),
    instance_id: Schema.String,
    pid: Schema.Number,
    protocol: Schema.Number,
    features: Schema.Array(Schema.String),
  }),
  Schema.Struct({ type: Schema.Literal("created"), process: ProcessInfo }),
  Schema.Struct({ type: Schema.Literal("processes"), processes: Schema.Array(ProcessInfo) }),
  Schema.Struct({ type: Schema.Literal("process"), process: ProcessInfo }),
  Schema.Struct({ type: Schema.Literal("ok") }),
  Schema.Struct({ type: Schema.Literal("owned") }),
  Schema.Struct({ type: Schema.Literal("handoff"), ticket: Schema.String, expires_at: Schema.Number }),
  Schema.Struct({
    type: Schema.Literal("snapshot"),
    process: ProcessInfo,
    text: Schema.String,
    checkpoint_base64: Schema.String,
    cursor_x: Schema.Number,
    cursor_y: Schema.Number,
  }),
  Schema.Struct({
    type: Schema.Literal("rows"),
    process: ProcessInfo,
    lines: Schema.Array(Schema.String),
    cursor_x: Schema.Number,
    cursor_y: Schema.Number,
  }),
  Schema.Struct({
    type: Schema.Literal("attached"),
    process: ProcessInfo,
    role: Schema.Literals(["controller", "observer"]),
    generation: Schema.Number,
    requested_offset: Schema.Number,
    available_offset: Schema.Number,
    end_offset: Schema.Number,
    truncated: Schema.Boolean,
    replay_base64: Schema.String,
  }),
  Schema.Struct({
    type: Schema.Literal("resized"),
    cols: Schema.Number,
    rows: Schema.Number,
    generation: Schema.Number,
    checkpoint_base64: Schema.String,
  }),
  Schema.Struct({
    type: Schema.Literal("exited"),
    exit_code: Schema.NullOr(Schema.Number),
    signal: Schema.optional(Schema.NullOr(Schema.String)),
    final_offset: Schema.Number,
    // Pipe processes only.
    output_lines: Schema.optional(Schema.Number),
    output_error: Schema.optional(Schema.NullOr(Schema.String)),
    exited_at: Schema.Number,
  }),
  Schema.Struct({
    type: Schema.Literal("controller_changed"),
    attachment_id: Schema.NullOr(Schema.String),
    generation: Schema.Number,
  }),
  Schema.Struct({ type: Schema.Literal("title_changed"), title: Schema.String }),
  Schema.Struct({ type: Schema.Literal("foreground_process_changed"), process: Schema.NullOr(Schema.String) }),
  Schema.Struct({ type: Schema.Literal("error"), message: Schema.String }),
])
export type WireResponse = typeof WireResponse.Type
export type Exited = Extract<WireResponse, { type: "exited" }>

export type Role = "controller" | "observer"

export type StreamEvent =
  | { readonly type: "output"; readonly start: number; readonly end: number; readonly data: Uint8Array }
  | {
      readonly type: "resized"
      readonly cols: number
      readonly rows: number
      readonly generation: number
      /** Base64 checkpoint forwarded verbatim from the daemon without decode/re-encode. */
      readonly checkpoint: string
    }
  | { readonly type: "exited"; readonly exitCode?: number; readonly finalOffset: number }
  | { readonly type: "controller_changed"; readonly attachmentID?: string; readonly generation: number }
  | { readonly type: "title_changed"; readonly title: string }
  | { readonly type: "foreground_process_changed"; readonly process: string | null }

export type SubscribeInput = {
  readonly cursor: number
  readonly attachmentID: string
  readonly role: Role
  readonly takeover?: boolean
  readonly onEvent: (event: StreamEvent) => void
  readonly onEnd: () => void
}

export type DaemonAttachment = {
  readonly terminal: ProcessInfo
  readonly role: Role
  readonly generation: number
  readonly replay: {
    readonly requestedOffset: number
    readonly availableOffset: number
    readonly endOffset: number
    readonly truncated: boolean
    readonly data: Uint8Array
  }
  readonly activate: () => void
  readonly detach: () => void
}

/**
 * `connect`, `spawn`, `registration` and `protocol` mean the daemon could not be reached or started and the
 * request never ran. `response` means the request was sent but its reply was lost. `request` is the daemon's
 * own `error` reply.
 */
export class DaemonError extends Data.TaggedError("PersistentPty.DaemonError")<{
  readonly kind: "connect" | "response" | "registration" | "protocol" | "spawn" | "request"
  readonly message: string
  readonly pid?: number
}> {}

export interface DaemonTransport {
  readonly request: (value: object, start?: boolean) => Effect.Effect<WireResponse, DaemonError>
  readonly requestIfRunning: (value: object) => Effect.Effect<WireResponse | undefined, DaemonError>
  /** Waits on its own connection, with no timeout, until the pipe process exits. Never starts the daemon. */
  readonly wait: (id: number) => Effect.Effect<Exited, DaemonError>
  readonly shutdown: Effect.Effect<WireResponse | undefined, DaemonError>
  readonly handoff: Effect.Effect<Handoff | null, DaemonError>
  readonly subscribe: (id: number, input: SubscribeInput) => Effect.Effect<DaemonAttachment, DaemonError>
}

export const makeDaemonTransport = Effect.fn("PersistentPty.makeDaemonTransport")(function* (
  root: string,
  initialID: string,
  binary: () => Promise<string> = () => Promise.resolve(process.env.OPENCODE_PTY_BIN || "opencode-pty"),
  inherited?: Handoff,
) {
  const startup = Semaphore.makeUnsafe(1)
  // Each daemon owns the runtime directory `<root>/<id>`.
  let id = initialID
  let registration: Registration | undefined
  let owner: Awaited<ReturnType<typeof openOwner>> | undefined
  let closed = false
  // Set once a daemon we spawned turned out to speak another protocol.
  let incompatible: DaemonError | undefined
  yield* Effect.addFinalizer(() =>
    Effect.sync(() => {
      closed = true
      owner?.socket.destroy()
    }),
  )

  const claim = (current: Registration, ticket?: string) =>
    Effect.tryPromise({
      try: async (signal) => {
        const connection = await openOwner(current, ticket, signal)
        if (closed || signal.aborted) {
          connection.socket.destroy()
          throw new Error("PTY owner scope is closed")
        }
        owner = connection
        registration = current
        connection.socket.once("close", () => {
          if (owner !== connection) return
          owner = undefined
          registration = undefined
        })
      },
      catch: (cause) => failure("connect", cause),
    }).pipe(
      Effect.timeoutOrElse({
        duration: Duration.seconds(5),
        orElse: () => Effect.fail(new DaemonError({ kind: "connect", message: "PTY ownership claim timed out" })),
      }),
    )

  const discover = Effect.fn("PersistentPty.daemon.discover")(function* (directory = path.join(root, id)) {
    const value = yield* Effect.tryPromise({
      try: () => readFile(path.join(directory, "service.json"), "utf8"),
      catch: (cause) => failure("connect", cause),
    })
    const decoded = yield* Schema.decodeUnknownEffect(Schema.fromJsonString(Registration))(value).pipe(
      Effect.mapError((cause) => failure("protocol", cause)),
    )
    if (decoded.protocol !== ProtocolVersion)
      return yield* Effect.fail(
        new DaemonError({
          kind: "protocol",
          message: `opencode-pty protocol mismatch: daemon=${decoded.protocol}, client=${ProtocolVersion}`,
          pid: decoded.pid,
        }),
      )
    const response = yield* oneShot(decoded, { op: "ping" })
    if (
      response.type !== "pong" ||
      response.instance_id !== decoded.instance_id ||
      response.pid !== decoded.pid ||
      response.protocol !== ProtocolVersion
    )
      return yield* Effect.fail(new DaemonError({ kind: "protocol", message: "opencode-pty registration mismatch" }))
    return decoded
  })

  const spawnDaemon = Effect.fn("PersistentPty.daemon.spawn")(function* () {
    const executable = yield* Effect.tryPromise({ try: binary, catch: (cause) => failure("spawn", cause) })
    const child = yield* Effect.tryPromise({
      try: () =>
        new Promise<ReturnType<typeof spawn>>((resolve, reject) => {
          const child = spawn(executable, ["daemon", "--runtime-dir", root, "--name", id], {
            detached: true,
            windowsHide: true,
            stdio: "ignore",
          })
          child.once("spawn", () => {
            child.unref()
            resolve(child)
          })
          child.once("error", reject)
        }),
      catch: (cause) => failure("spawn", cause),
    })
    return yield* Effect.gen(function* () {
      const deadline = Date.now() + 5_000
      let last: DaemonError | undefined
      while (Date.now() < deadline && child.exitCode === null && child.signalCode === null) {
        const found = yield* discover().pipe(
          Effect.map((value) => ({ value })),
          Effect.catch((error) => {
            // The binary we just started speaks another protocol: waiting longer cannot help.
            if (error.kind === "protocol" && error.pid !== undefined && error.pid === child.pid) {
              incompatible = error
              return Effect.fail(error)
            }
            last = error
            return Effect.succeed(undefined)
          }),
        )
        if (found) {
          yield* claim(found.value)
          return found.value
        }
        yield* Effect.sleep(50)
      }
      return yield* Effect.fail(
        last ?? new DaemonError({ kind: "connect", message: "opencode-pty did not become ready" }),
      )
    }).pipe(
      Effect.onError(() =>
        Effect.sync(() => {
          child.kill("SIGTERM")
        }),
      ),
    )
  })

  // An unreachable daemon, or one left by another release, can still hold this directory's lock, so retry once in a
  // fresh directory. A binary that cannot be spawned, or that speaks another protocol, fails the same way again.
  const start = () =>
    spawnDaemon().pipe(
      Effect.catch((error) =>
        Effect.gen(function* () {
          if (error.kind === "spawn" || error === incompatible) return yield* Effect.fail(error)
          yield* Effect.logWarning("Starting opencode-pty in a fresh runtime directory", { cause: error.message })
          abandon()
          return yield* spawnDaemon()
        }),
      ),
    )

  const abandon = () => {
    owner?.socket.destroy()
    owner = undefined
    registration = undefined
    id = crypto.randomUUID()
  }

  const connect = Effect.fn("PersistentPty.daemon.connect")(function* (shouldStart: boolean) {
    if (closed) return yield* Effect.fail(new DaemonError({ kind: "connect", message: "PTY owner scope is closed" }))
    if (registration) return registration
    return yield* startup.withPermit(
      Effect.gen(function* () {
        if (registration) return registration
        const found = yield* discover().pipe(
          Effect.catch((error) => {
            // Starting the same incompatible binary again would only fail again.
            if (shouldStart && error.kind === "connect") return incompatible ? Effect.fail(incompatible) : start()
            return Effect.fail(error)
          }),
        )
        if (!owner) yield* claim(found)
        registration = found
        return found
      }),
    )
  })

  // Runs against the live registration and forgets it when the daemon rejects it as stale.
  const withRegistration = <A>(shouldStart: boolean, run: (current: Registration) => Effect.Effect<A, DaemonError>) =>
    Effect.gen(function* () {
      const current = yield* connect(shouldStart)
      return yield* run(current).pipe(
        Effect.catch((error) => {
          if (error.kind === "registration" && registration === current) registration = undefined
          return Effect.fail(error)
        }),
      )
    })

  const attempt = (value: object, shouldStart: boolean) =>
    withRegistration(shouldStart, (current) => oneShot(current, value))

  const request = Effect.fnUntraced(function* (value: object, shouldStart = false) {
    return yield* attempt(value, shouldStart).pipe(
      Effect.catch((error) => {
        if (error.kind === "registration") return attempt(value, shouldStart)
        if (error.kind !== "connect") return Effect.fail(error)
        registration = undefined
        if (!shouldStart) return Effect.fail(error)
        return attempt(value, true)
      }),
    )
  })

  const requestIfRunning = (value: object) =>
    request(value).pipe(
      Effect.catch((error) => (error.kind === "connect" ? Effect.succeed(undefined) : Effect.fail(error))),
    )

  const wait = Effect.fn("PersistentPty.daemon.wait")(function* (processID: number) {
    const attempt = withRegistration(false, (current) =>
      Effect.tryPromise({
        try: (signal) => waitPromise(current, processID, signal),
        catch: (cause) => (cause instanceof DaemonError ? cause : failure("connect", cause)),
      }),
    )
    return yield* attempt.pipe(Effect.catch((error) => (error.kind === "registration" ? attempt : Effect.fail(error))))
  })

  const shutdown = Effect.gen(function* () {
    const response = yield* requestIfRunning({ op: "shutdown" })
    registration = undefined
    if (!response) return undefined
    const deadline = Date.now() + 5_000
    while (Date.now() < deadline) {
      const running = yield* discover().pipe(
        Effect.as(true),
        Effect.orElseSucceed(() => false),
      )
      if (!running) return response
      yield* Effect.sleep(50)
    }
    return yield* Effect.fail(new DaemonError({ kind: "connect", message: "opencode-pty did not stop" }))
  })

  const handoff = startup.withPermit(
    Effect.gen(function* () {
      const current = owner
      const registered = registration
      if (!current || !registered) return null
      const response = yield* Effect.tryPromise({
        try: (signal) => current.exchange({ op: "prepare_handoff" }, signal),
        catch: (cause) => failure("response", cause),
      }).pipe(
        Effect.timeoutOrElse({
          duration: Duration.seconds(5),
          orElse: () =>
            Effect.fail(new DaemonError({ kind: "response", message: "PTY handoff preparation timed out" })),
        }),
      )
      if (response.type !== "handoff")
        return yield* Effect.fail(new DaemonError({ kind: "protocol", message: "Expected PTY handoff ticket" }))
      return {
        directory: path.join(root, id),
        instanceID: registered.instance_id,
        ticket: response.ticket,
        expiresAt: response.expires_at,
      }
    }),
  )

  const subscribe = Effect.fn("PersistentPty.daemon.subscribe")(function* (terminalID: number, input: SubscribeInput) {
    const attempt = withRegistration(false, (current) =>
      Effect.tryPromise({
        try: () => subscribePromise(current, terminalID, input),
        catch: (cause) => (cause instanceof DaemonError ? cause : failure("connect", cause)),
      }),
    )
    return yield* attempt.pipe(Effect.catch((error) => (error.kind === "registration" ? attempt : Effect.fail(error))))
  })

  // A replacement must own its inherited daemon before the server becomes ready. Terminals are
  // best-effort: any failure abandons the old daemon so the restart itself always succeeds.
  if (inherited) {
    let found: Registration | undefined
    yield* Effect.gen(function* () {
      if (inherited.expiresAt <= Date.now())
        return yield* Effect.fail(new DaemonError({ kind: "registration", message: "PTY restart handoff expired" }))
      id = path.basename(inherited.directory)
      found = yield* discover(inherited.directory)
      if (found.instance_id !== inherited.instanceID)
        return yield* Effect.fail(new DaemonError({ kind: "registration", message: "PTY restart daemon changed" }))
      yield* claim(found, inherited.ticket)
    }).pipe(
      Effect.catchCause((cause) =>
        Effect.gen(function* () {
          if (Cause.hasInterruptsOnly(cause)) return yield* Effect.failCause(cause)
          yield* Effect.logWarning("Discarding PTY restart handoff; persistent terminals will start fresh", {
            cause: Cause.pretty(cause),
          })
          if (found) yield* oneShot(found, { op: "shutdown" }).pipe(Effect.ignore)
          abandon()
        }),
      ),
    )
  }

  return { request, requestIfRunning, wait, shutdown, handoff, subscribe } satisfies DaemonTransport
})

async function openOwner(registration: Registration, ticket: string | undefined, signal: AbortSignal) {
  const socket = net.createConnection({ path: registration.socket })
  const frames = decoder(socket)
  const abort = () => socket.destroy()
  signal.addEventListener("abort", abort, { once: true })
  const exchange = async (request: object, signal: AbortSignal) => {
    if (signal.aborted) throw new Error("PTY ownership request interrupted")
    signal.addEventListener("abort", abort, { once: true })
    try {
      socket.write(encode({ token: registration.token, request }))
      const frame = await frames.next()
      if (frame.done) throw new Error("PTY daemon closed its ownership connection")
      const response = decode(frame.value)
      if (response.type === "error") throw new Error(response.message)
      return response
    } finally {
      signal.removeEventListener("abort", abort)
    }
  }
  try {
    await new Promise<void>((resolve, reject) => {
      socket.once("connect", resolve)
      socket.once("error", reject)
      socket.once("close", () => reject(new Error("PTY ownership connection closed")))
    })
    const response = await exchange({ op: "own", instance_id: registration.instance_id, ticket }, signal)
    if (response.type !== "owned") throw new Error("PTY daemon does not support server ownership")
    socket.unref()
    return { socket, exchange }
  } catch (error) {
    socket.destroy()
    throw error
  } finally {
    signal.removeEventListener("abort", abort)
  }
}

const oneShot = Effect.fnUntraced(function* (registration: Registration, request: object) {
  const payload = yield* Effect.try({
    try: () => encode({ token: registration.token, request }),
    catch: (cause) => failure("protocol", cause),
  })
  let dispatched = false
  return yield* Effect.acquireUseRelease(
    Effect.tryPromise({
      try: (signal) =>
        new Promise<net.Socket>((resolve, reject) => {
          const socket = net.createConnection({ path: registration.socket, signal })
          socket.once("connect", () => resolve(socket))
          socket.once("error", reject)
        }),
      catch: (cause) => failure("connect", cause),
    }),
    (socket) =>
      Effect.gen(function* () {
        yield* Effect.try({
          try: () => {
            dispatched = true
            socket.write(payload)
          },
          catch: (cause) => failure("response", cause),
        })
        const first = yield* Effect.tryPromise({
          try: async (signal) => {
            const frames = decoder(socket)
            const abort = () => socket.destroy()
            signal.addEventListener("abort", abort, { once: true })
            try {
              const frame = await frames.next()
              if (frame.done) throw new Error("opencode-pty closed without response")
              return frame.value
            } finally {
              signal.removeEventListener("abort", abort)
            }
          },
          catch: (cause) => failure("response", cause),
        })
        const response = yield* Effect.try({
          try: () => decode(first),
          catch: (cause) => failure("response", cause),
        })
        if (response.type === "error") return yield* Effect.fail(responseError(response.message))
        return response
      }),
    (socket) => Effect.sync(() => socket.destroy()),
  ).pipe(
    Effect.timeoutOrElse({
      duration: Duration.seconds(5),
      orElse: () =>
        Effect.fail(
          new DaemonError({
            kind: dispatched ? "response" : "connect",
            message: "opencode-pty request timed out",
          }),
        ),
    }),
  )
})

async function subscribePromise(
  registration: Registration,
  id: number,
  input: SubscribeInput,
): Promise<DaemonAttachment> {
  const socket = net.createConnection(registration.socket)
  const buffer = new FrameBuffer()
  try {
    await new Promise<void>((resolve, reject) => {
      socket.once("connect", resolve)
      socket.once("error", reject)
    })

    let ready = false
    let activated = false
    let detached = false
    let ended = false
    let finished = false
    let failed = false

    const finish = () => {
      if (finished) return
      finished = true
      if (!detached) input.onEnd()
    }

    const dispatch = (frame: Buffer) => {
      if (frame[0] === 0) {
        if (frame.length < 17) throw new Error("invalid opencode-pty output frame")
        input.onEvent({
          type: "output",
          start: readUInt64BE(frame, 1),
          end: readUInt64BE(frame, 9),
          data: frame.subarray(17),
        })
        return false
      }
      const event = decode(frame)
      if (event.type === "resized")
        input.onEvent({
          type: "resized",
          cols: event.cols,
          rows: event.rows,
          generation: event.generation,
          checkpoint: event.checkpoint_base64,
        })
      if (event.type === "controller_changed")
        input.onEvent({
          type: "controller_changed",
          attachmentID: event.attachment_id ?? undefined,
          generation: event.generation,
        })
      if (event.type === "title_changed") input.onEvent({ type: "title_changed", title: event.title })
      if (event.type === "foreground_process_changed")
        input.onEvent({ type: "foreground_process_changed", process: event.process })
      if (event.type === "exited") {
        input.onEvent({
          type: "exited",
          exitCode: event.exit_code ?? undefined,
          finalOffset: event.final_offset,
        })
        return true
      }
      return false
    }

    const drain = () => {
      if (!activated || detached || finished) return
      try {
        while (!detached && !finished) {
          const frame = buffer.shift()
          if (!frame) break
          if (dispatch(frame)) {
            socket.destroy()
            finish()
            return
          }
        }
        if (failed || ended) finish()
      } catch {
        socket.destroy()
        finish()
      }
    }

    const initial = await new Promise<Buffer | undefined>((resolve, reject) => {
      const resolveOnce = (value: Buffer | undefined) => {
        if (ready) return
        ready = true
        resolve(value)
      }
      const rejectOnce = (error: unknown) => {
        if (ready) return
        ready = true
        reject(error)
      }
      socket.on("data", (value: Buffer | string) => {
        buffer.push(Buffer.isBuffer(value) ? value : Buffer.from(value))
        if (!ready) {
          try {
            const frame = buffer.shift()
            if (!frame) return
            // Pause until the caller applies replay and invokes activate().
            socket.pause()
            resolveOnce(frame)
          } catch (error) {
            rejectOnce(error)
          }
          return
        }
        drain()
      })
      socket.on("error", (error) => {
        if (!ready) {
          rejectOnce(error)
          return
        }
        failed = true
        drain()
      })
      const onClosed = () => {
        if (!ready) {
          if (buffer.hasPending()) {
            rejectOnce(new Error("opencode-pty truncated frame"))
            return
          }
          resolveOnce(undefined)
          return
        }
        ended = true
        drain()
      }
      socket.on("end", onClosed)
      socket.on("close", onClosed)
      socket.write(
        encode({
          token: registration.token,
          request: {
            op: "subscribe",
            id,
            offset: input.cursor,
            attachment_id: input.attachmentID,
            role: input.role,
            takeover: input.takeover ?? false,
          },
        }),
      )
    })

    if (!initial) throw new Error("opencode-pty closed before attachment")
    const response = decode(initial)
    if (response.type === "error") throw responseError(response.message)
    if (response.type !== "attached") throw new Error(`unexpected opencode-pty response: ${response.type}`)

    return {
      terminal: response.process,
      role: response.role,
      generation: response.generation,
      replay: {
        requestedOffset: response.requested_offset,
        availableOffset: response.available_offset,
        endOffset: response.end_offset,
        truncated: response.truncated,
        data: Buffer.from(response.replay_base64, "base64"),
      },
      activate() {
        if (activated || detached) return
        activated = true
        drain()
        if (!detached && !finished && !ended) socket.resume()
      },
      detach() {
        if (detached) return
        detached = true
        socket.destroy()
      },
    }
  } catch (error) {
    socket.destroy()
    throw error
  }
}

async function waitPromise(registration: Registration, id: number, signal: AbortSignal): Promise<Exited> {
  const socket = net.createConnection({ path: registration.socket })
  const abort = () => socket.destroy()
  signal.addEventListener("abort", abort, { once: true })
  try {
    await new Promise<void>((resolve, reject) => {
      socket.once("connect", resolve)
      socket.once("error", reject)
    })
    socket.write(encode({ token: registration.token, request: { op: "wait", id } }))
    const frame = await decoder(socket).next()
    // The connection was open, so a missing reply means the daemon went away while the process ran.
    if (frame.done) throw failure("connect", "opencode-pty closed before the process exited")
    const response = decode(frame.value)
    if (response.type === "error") throw responseError(response.message)
    if (response.type !== "exited") throw failure("response", `unexpected opencode-pty response: ${response.type}`)
    return response
  } finally {
    signal.removeEventListener("abort", abort)
    socket.destroy()
  }
}

function encode(value: unknown) {
  const payload = Buffer.from(JSON.stringify(value))
  if (payload.length > MaxFrameBytes) throw new Error("opencode-pty frame too large")
  const output = Buffer.allocUnsafe(payload.length + 4)
  output.writeUInt32BE(payload.length)
  payload.copy(output, 4)
  return output
}

const EMPTY_BUFFER = Buffer.alloc(0)
const FRAME_COMPACT_HEAD = 64

class FrameBuffer {
  private chunks: Buffer[] = []
  private head = 0
  private offset = 0
  private total = 0
  private frameLength = -1

  push(chunk: Buffer) {
    if (chunk.length === 0) return
    this.chunks.push(chunk)
    this.total += chunk.length
  }

  hasPending() {
    return this.total > 0
  }

  private advance(count: number) {
    let remaining = count
    this.total -= count
    while (remaining > 0) {
      const current = this.chunks[this.head]
      const available = current.length - this.offset
      if (remaining < available) {
        this.offset += remaining
        return
      }
      remaining -= available
      this.chunks[this.head] = EMPTY_BUFFER
      this.head += 1
      this.offset = 0
    }
    if (this.head === this.chunks.length) {
      this.chunks.length = 0
      this.head = 0
    }
  }

  private readHeaderLength() {
    const first = this.chunks[this.head]
    if (first.length - this.offset >= 4) return first.readUInt32BE(this.offset)
    let value = 0
    let needed = 4
    let index = this.head
    let pos = this.offset
    while (needed > 0) {
      const current = this.chunks[index]
      while (pos < current.length && needed > 0) {
        value = value * 256 + current[pos]
        pos += 1
        needed -= 1
      }
      index += 1
      pos = 0
    }
    return value
  }

  private compact() {
    if (this.head > FRAME_COMPACT_HEAD && this.head * 2 >= this.chunks.length) {
      this.chunks = this.chunks.slice(this.head)
      this.head = 0
    }
  }

  shift(): Buffer | undefined {
    if (this.frameLength === -1) {
      if (this.total < 4) return undefined
      const length = this.readHeaderLength()
      if (length > MaxFrameBytes) throw new Error("opencode-pty frame too large")
      this.frameLength = length
    }
    const needed = this.frameLength + 4
    if (this.total < needed) return undefined
    const length = this.frameLength
    this.frameLength = -1

    const first = this.chunks[this.head]
    if (first.length - this.offset >= needed) {
      const start = this.offset + 4
      const frame = first.subarray(start, start + length)
      this.advance(needed)
      this.compact()
      return frame
    }

    this.advance(4)
    const payloadChunk = this.chunks[this.head]
    if (payloadChunk && payloadChunk.length - this.offset >= length) {
      const frame = payloadChunk.subarray(this.offset, this.offset + length)
      this.advance(length)
      this.compact()
      return frame
    }

    const out = Buffer.allocUnsafe(length)
    let written = 0
    while (written < length) {
      const current = this.chunks[this.head]
      const available = current.length - this.offset
      const take = Math.min(length - written, available)
      current.copy(out, written, this.offset, this.offset + take)
      written += take
      this.total -= take
      if (take < available) {
        this.offset += take
        continue
      }
      this.chunks[this.head] = EMPTY_BUFFER
      this.head += 1
      this.offset = 0
    }
    if (this.head === this.chunks.length) {
      this.chunks.length = 0
      this.head = 0
      return out
    }
    this.compact()
    return out
  }
}

function readUInt64BE(buf: Buffer, offset: number) {
  return buf.readUInt32BE(offset) * 0x1_0000_0000 + buf.readUInt32BE(offset + 4)
}

async function* decoder(socket: net.Socket) {
  const buffer = new FrameBuffer()
  for await (const value of socket) {
    buffer.push(Buffer.isBuffer(value) ? value : Buffer.from(value))
    while (true) {
      const frame = buffer.shift()
      if (!frame) break
      yield frame
    }
  }
  if (buffer.hasPending()) throw new Error("opencode-pty truncated frame")
}

const decodeWireResponse = Schema.decodeUnknownSync(Schema.fromJsonString(WireResponse))

function decode(payload: Buffer) {
  return decodeWireResponse(payload.toString("utf8"))
}

function responseError(message: string) {
  return new DaemonError({ kind: message === "authentication failed" ? "registration" : "request", message })
}

function failure(kind: DaemonError["kind"], cause: unknown) {
  return new DaemonError({ kind, message: cause instanceof Error ? cause.message : String(cause) })
}

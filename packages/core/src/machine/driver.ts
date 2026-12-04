import { Refusal, type Transport } from "@opencode/schema/machine"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { posix, win32 } from "node:path"
import { Cause, Deferred, Duration, Effect, PlatformError, Queue, Redacted, Schema, Sink, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { Environment } from "../environment/index.js"
import { Failed, NotFound, WrongKind, type DirEntry, type FileInfo } from "../environment/files.js"
import { Frames } from "./frames.js"
import {
  ProcessID,
  Signal,
  UpdateState,
  Version,
  WORKER_VERSION,
  type FileCall,
  type FromWorker,
  type Hello,
  type Instance,
  type PeerCall,
  type PeerLink,
  type ToWorker,
  type UpdateMode,
} from "./wire.js"

/** How long a start whose connection was lost waits for the worker to come back before it is reported unknown. */
const START_GRACE = "15 seconds"
/** The worker has 30 seconds to accept a peer link; leave time for the reply to reach the home. */
const PEER_CONTROL_DEADLINE = "45 seconds"
/**
 * Which peer requests must settle within {@link PEER_CONTROL_DEADLINE}. A handshake or a control call that changes
 * state answers promptly or not at all, while a file transfer may still be running when the home stops waiting, so it
 * keeps no short deadline. Exhaustive, so a new request has to choose.
 */
export const USES_CONTROL_DEADLINE = {
  "peer-accept": true,
  "peer-connect": true,
  "peer-allow": true,
  "peer-forward": true,
  "peer-close": true,
  "peer-revoke": true,
  "peer-receive": false,
  "peer-send": false,
} satisfies Record<PeerCall["type"], boolean>
/** How long an update waits for the worker's first answer. */
const UPDATE_DEADLINE = "30 seconds"
/** The worker refuses a stdin write larger than 64 KiB. */
const MAX_STDIN_CHUNK_SIZE = 64 * 1024
const utf8 = new TextEncoder()

export { Refusal }

export const describeRefusal = (refusal: Refusal) => {
  switch (refusal.type) {
    case "protocol-mismatch":
      return `worker speaks protocol ${refusal.worker}, this server needs ${refusal.server}; ${
        refusal.worker < refusal.server ? "update opencode-worker on that machine" : "update OpenCode on this server"
      }`
    case "protocol-error":
      return "worker sent a first message this server can't read; update opencode-worker on that machine"
  }
}

/** Why a machine has no connection to send on. */
export const Offline = Schema.Union([
  Schema.TaggedStruct("Disconnected", {}),
  /** The worker's last connection was refused, and it has not connected since. */
  Schema.TaggedStruct("Refused", { reason: Refusal }),
])
export type Offline = typeof Offline.Type

const disconnected: Offline = { _tag: "Disconnected" }

export class NotSent extends Schema.TaggedError<NotSent>()("Machine.NotSent", {
  machine: Environment.ID,
  offline: Offline,
}) {
  override get message() {
    const message = `${this.machine} is offline, command not sent`
    return this.offline._tag === "Refused" ? `${message}: ${describeRefusal(this.offline.reason)}` : message
  }
}

export class Unknown extends Schema.TaggedError<Unknown>()("Machine.Unknown", { machine: Environment.ID }) {
  override get message() {
    return `Lost connection to ${this.machine}. The command may or may not have started.`
  }
}

/** A peer control request that did not answer within the control deadline, so its outcome is unknown. */
export class PeerTimeout extends Unknown {
  override get message() {
    return `${this.machine}'s peer request timed out; the outcome is unknown`
  }
}

/** Why the worker can no longer give a process back. */
export const LostReason = Schema.Union([
  /** A new worker instance answered: every process the old one held is gone. */
  Schema.TaggedStruct("Restarted", {}),
  /** The same worker reconnected without listing the process. */
  Schema.TaggedStruct("Missing", {}),
  /** The worker refused to resume the process's output, for the reason it gave. */
  Schema.TaggedStruct("Refused", { detail: Schema.String }),
])
export type LostReason = typeof LostReason.Type
export class ProcessLost extends Schema.TaggedError<ProcessLost>()("Machine.ProcessLost", {
  machine: Environment.ID,
  reason: LostReason,
}) {
  override get message() {
    switch (this.reason._tag) {
      case "Restarted":
        return `${this.machine}'s worker restarted, the process was lost`
      case "Missing":
        return `${this.machine}'s worker no longer has the process`
      case "Refused":
        return `${this.machine}'s worker refused to resume the process: ${this.reason.detail}`
    }
  }
}

/** A worker refused or could not finish a peer request. */
export class PeerFailed extends Schema.TaggedError<PeerFailed>()("Machine.PeerFailed", {
  machine: Environment.ID,
  reason: Schema.String,
}) {
  override get message() {
    return `${this.machine}: ${this.reason}`
  }
}

/** A worker version that is not `major.minor.patch`. */
export class InvalidVersion extends Schema.TaggedError<InvalidVersion>()("Machine.InvalidVersion", {
  version: Schema.String,
}) {
  override get message() {
    return `${JSON.stringify(this.version)} is not a worker version. Use major.minor.patch, such as ${WORKER_VERSION}.`
  }
}

/** A worker refused an update for the `reason` it gave, or predates remote updates (`"unsupported"`). */
export class UpdateFailed extends Schema.TaggedError<UpdateFailed>()("Machine.UpdateFailed", {
  machine: Environment.ID,
  reason: Schema.String,
  detail: Schema.optionalKey(Schema.String),
}) {
  override get message() {
    return `${this.machine}'s worker did not update: ${this.detail ?? this.reason}`
  }
}

/** A worker gave no answer to an update in time. */
export class UpdateTimeout extends Schema.TaggedError<UpdateTimeout>()("Machine.UpdateTimeout", {
  machine: Environment.ID,
}) {
  override get message() {
    return `${this.machine}'s worker did not answer the update within ${UPDATE_DEADLINE}.`
  }
}

/** What a worker answered an update with: where the update is, and the work in progress it waits for. */
export const UpdateResult = Schema.Struct({
  version: Version,
  state: UpdateState,
  runningProcesses: Schema.optionalKey(Schema.Int),
  activeForwards: Schema.optionalKey(Schema.Int),
})
export type UpdateResult = typeof UpdateResult.Type

export interface UpdateOptions {
  /** The version to run; when absent, updates to `WORKER_VERSION` unless the worker already runs it or newer. */
  readonly version?: string
  /** `drain` when absent. */
  readonly mode?: UpdateMode
}

/** The path rules, shell, and default path case-sensitivity of the machine that sent `hello`: Node names Windows `win32`. None is a POSIX `sh`. */
export const rules = (hello: Partial<Pick<Hello, "os" | "shell">>) => ({
  path: hello.os === "win32" ? win32 : posix,
  shell: hello.shell ?? "sh",
  caseInsensitive: hello.os === "darwin" || hello.os === "win32",
})

/** A peer request as the home asks for it, before it is given a `req`. */
export type PeerRequest<M = PeerCall> = M extends unknown ? Omit<M, "req"> : never

/** A machine's connection now: connected with its hello, or offline and why. */
export type Status = Offline | { readonly _tag: "Connected"; readonly hello: Hello; readonly connection?: Transport }

/** One connection from the worker, as the endpoint that accepted it hands it over. */
export interface Connection {
  readonly describe?: () => Transport
  readonly hello: Hello
  /** Queues the message and returns. A message queued on a connection that is lost is dropped. */
  readonly send: (message: ToWorker) => void
  /** The messages after `hello`. Ends when the connection is lost. */
  readonly messages: Stream.Stream<Exclude<FromWorker, Hello>>
  /**
   * Told once when the connection is served, then on every change while it is current, whether the machine has work in
   * flight on it: a process, a file call, stdin write, peer request or update not yet answered, or a peer link up. Work in
   * flight lives in this home's memory alone, so an endpoint that can lose that memory with the connection still open
   * (a hibernating Durable Object) must not resume the connection without it.
   */
  readonly busy?: (busy: boolean) => void
}

export interface Interface {
  /**
   * The machine's environment, the same handle for its whole life. Its path rules and shell are those of the newest
   * hello, kept while the machine is offline; before any hello it is a POSIX machine running `sh`.
   */
  readonly environment: Environment.Interface
  /**
   * Serves one connection until it is lost. A newer connection replaces it: the one being served counts as lost the
   * moment the newer one arrives, and its end changes nothing after that.
   */
  readonly connect: (connection: Connection) => Effect.Effect<void>
  /**
   * Ends the machine for good: loses its connection and fails every process still tracked with `error`, so nothing
   * waits on an instance that will not be used again.
   */
  readonly close: (error: Error) => void
  /** Records why a connection was refused, for `NotSent` to say until the next connection is served. */
  readonly refuse: (reason: Refusal) => void
  /** The hello of the connection being served, or `NotSent` saying why there is none. */
  readonly connected: Effect.Effect<Hello, NotSent>
  /** Whether file paths on this machine ignore case by default (`darwin` or `win32`), from its newest hello; `undefined` before any hello. */
  readonly caseInsensitive: () => boolean | undefined
  readonly status: () => Status
  /** Sends one peer request on the current connection and waits for its answer. */
  readonly peer: (request: PeerRequest) => Effect.Effect<void, PeerFailed | NotSent | Unknown>
  /** The peer links that are up, as the current connection's hello and messages since report them. */
  readonly links: () => ReadonlySet<PeerLink>
  /**
   * Asks the worker on the current connection to update itself, and waits for its first answer. Fails with
   * `UpdateFailed` (`reason: "unsupported"`) without sending anything when the worker reports no version in its hello
   * (pre-0.2.0). When `options.version` is absent and the worker already reports `WORKER_VERSION` or newer, returns
   * `up-to-date` at once without sending an update. Progress after the first answer (draining, restarting) is only
   * logged: a worker that restarts on the new version connects again with a new hello.
   */
  readonly update: (
    options?: UpdateOptions,
  ) => Effect.Effect<UpdateResult, InvalidVersion | UpdateFailed | UpdateTimeout | NotSent | Unknown>
}

type Reply = Extract<FromWorker, { type: "fs" }>
type PeerReply = Extract<FromWorker, { type: "peer" }>
type UpdateReply = Extract<FromWorker, { type: "update" }>

interface Link {
  readonly describe: Connection["describe"]
  readonly busy: Connection["busy"]
  readonly hello: Hello
  readonly send: Connection["send"]
  readonly lost: Deferred.Deferred<void>
  /** File calls sent on this connection and not yet answered. */
  readonly calls: Map<number, Deferred.Deferred<Reply, Unknown>>
  readonly inputs: Map<number, { id: ProcessID; reply: Deferred.Deferred<void, Error> }>
  /** Peer requests sent on this connection and not yet answered. */
  readonly peers: Map<number, Deferred.Deferred<PeerReply, Unknown>>
  /** Updates sent on this connection and not yet answered. */
  readonly updates: Map<number, Deferred.Deferred<UpdateReply, Unknown>>
  readonly links: Set<PeerLink>
  /** What `busy` was last told, so it hears only of changes. */
  told?: boolean
}

type OutputQueue = Queue.Queue<Uint8Array, PlatformError.PlatformError | Cause.Done>

interface ProcessQueues {
  readonly stdout: OutputQueue
  readonly stderr: OutputQueue
  readonly all: OutputQueue
}

interface Process {
  readonly started: Deferred.Deferred<number, Error>
  readonly output?: ProcessQueues
  readonly exited: Deferred.Deferred<Extract<FromWorker, { type: "exit" }>, Error>
  /** Bytes of output passed on so far, which is where an attach resumes. */
  delivered: number
  selectedView?: "merged" | "separate"
}

/** A file call as the files ask for it, before it is given a `req`. */
type Call<M = FileCall> = M extends unknown ? Omit<M, "type" | "req"> : never

/** A machine reached through a worker that dials in: its environment, and where the worker's connections arrive. */
export const make = (id: Environment.ID): Interface => {
  // Each change to this state, with the messages it sends, is one synchronous step: nothing else runs and nothing is
  // interrupted half-way through one, so a command is never reported unsent after it was sent. Hence the plain
  // variables and the `Unsafe` calls.
  // Every collection `busy` counts reports its changes, so no change is missed wherever it is made.
  const processes = new Watched<ProcessID, Process>(() => report())
  let state: Offline | { readonly _tag: "Connected"; readonly link: Link } = disconnected
  const link = () => (state._tag === "Connected" ? state.link : undefined)
  const report = () => {
    const current = link()
    if (!current?.busy) return
    const busy =
      processes.size > 0 ||
      current.calls.size > 0 ||
      current.inputs.size > 0 ||
      current.peers.size > 0 ||
      current.updates.size > 0 ||
      current.links.size > 0
    if (current.told === busy) return
    current.told = busy
    current.busy(busy)
  }
  let next = Deferred.makeUnsafe<Link>()
  /** The worker behind the newest connection. Every process in `processes` was started on it. */
  let instance: Instance | undefined
  /** The newest hello, which says what kind of machine this is, kept while it is offline. */
  let reported: Hello | undefined
  let req = 0
  const notSent = () => new NotSent({ machine: id, offline: state._tag === "Connected" ? disconnected : state })
  const online = Effect.suspend(() => {
    const current = link()
    return current ? Effect.succeed(current) : Deferred.await(next)
  })
  const connected = Effect.suspend(() => {
    const current = link()
    return current ? Effect.succeed(current.hello) : Effect.fail(notSent())
  })
  const platform = (method: string) => (cause: Error) =>
    PlatformError.systemError({ _tag: "Unknown", module: "Machine", method, description: cause.message, cause })
  const unsupported = (what: string) =>
    PlatformError.badArgument({ module: "Machine", method: "spawn", description: `${what} not supported on ${id}` })

  // Idempotent, so a replaced connection ending later changes nothing.
  const lose = (current: Link) => {
    if (link() === current) state = disconnected
    Deferred.doneUnsafe(current.lost, Effect.void)
    current.calls.forEach((call) => Deferred.doneUnsafe(call, Effect.fail(new Unknown({ machine: id }))))
    current.inputs.forEach((input) => Deferred.doneUnsafe(input.reply, Effect.fail(new Unknown({ machine: id }))))
    current.inputs.clear()
    current.peers.forEach((reply) => Deferred.doneUnsafe(reply, Effect.fail(new Unknown({ machine: id }))))
    current.updates.forEach((reply) => Deferred.doneUnsafe(reply, Effect.fail(new Unknown({ machine: id }))))
    current.links.clear()
  }

  const settleGone = (process: Process, error: Error) => {
    Deferred.doneUnsafe(process.started, Effect.fail(error))
    Deferred.doneUnsafe(process.exited, Effect.fail(error))
    if (process.output) {
      Object.values(process.output).forEach((queue) =>
        Queue.failCauseUnsafe(queue, Cause.fail(platform("output")(error))),
      )
    }
  }

  // The process will not be heard from again: whoever waits on it gets `error`.
  const gone = (processID: ProcessID, process: Process, error: Error) => {
    processes.delete(processID)
    settleGone(process, error)
  }

  // Ends the machine for good: once its instance is dropped, nothing else can settle what it still tracks.
  const close = (error: Error) => {
    const current = link()
    if (current) lose(current)
    for (const [processID, process] of processes) gone(processID, process, error)
  }

  const connect = (connection: Connection) =>
    Effect.suspend(() => {
      const previous = link()
      if (previous) lose(previous)
      const current: Link = {
        describe: connection.describe,
        busy: connection.busy,
        hello: connection.hello,
        send: connection.send,
        lost: Deferred.makeUnsafe(),
        calls: new Watched(report),
        inputs: new Watched(report),
        peers: new Watched(report),
        updates: new Watched(report),
        links: new WatchedSet(report, connection.hello.links),
      }
      const restarted = connection.hello.instance !== instance
      instance = connection.hello.instance
      reported = connection.hello
      const listed = new Map(connection.hello.processes.map((entry) => [entry.id, entry]))
      // Nothing here will ever read a process this home does not know, so it is stopped and forgotten. The worker
      // signals at once and the release drops it, so its exit is never reported. A release is safe to repeat.
      for (const entry of connection.hello.processes) {
        if (processes.has(entry.id)) continue
        if (entry.state === "running") current.send({ type: "kill", id: entry.id, signal: "SIGKILL" })
        current.send({ type: "release", id: entry.id })
      }
      const lost: Array<() => void> = []
      for (const [processID, process] of processes) {
        const entry = listed.get(processID)
        if (entry && !restarted) {
          // Settles a start whose reply was lost with the last connection.
          Deferred.doneUnsafe(process.started, Effect.succeed(entry.pid))
          current.send({ type: "attach", id: processID, from: process.delivered })
          continue
        }
        // A start the same worker does not list never reached it, so a retry is safe. A new worker lost everything, and
        // the same one may have forgotten a process it ran.
        const error = Deferred.isDoneUnsafe(process.started)
          ? new ProcessLost({ machine: id, reason: { _tag: restarted ? "Restarted" : "Missing" } })
          : restarted
            ? new Unknown({ machine: id })
            : new NotSent({ machine: id, offline: disconnected })
        processes.delete(processID)
        lost.push(() => settleGone(process, error))
      }
      state = { _tag: "Connected", link: current }
      report()
      for (const finish of lost) finish()
      Deferred.doneUnsafe(next, Effect.succeed(current))
      next = Deferred.makeUnsafe()
      return connection.messages.pipe(
        Stream.interruptWhen(Deferred.await(current.lost)),
        Stream.runForEach((message) =>
          message.type === "update" ? updated(current, message) : Effect.sync(() => receive(current, message)),
        ),
        Effect.ensuring(Effect.sync(() => lose(current))),
      )
    })

  // The first answer to an update settles its request; what follows with the same `req`, or with none, is progress.
  const updated = (current: Link, message: UpdateReply) =>
    Effect.suspend(() => {
      if (link() !== current) return Effect.void
      if (message.req !== undefined) {
        const reply = current.updates.get(message.req)
        // Removed here, not when the waiter resumes, so a frame read before then with the same `req` counts as progress.
        if (reply) {
          current.updates.delete(message.req)
          Deferred.doneUnsafe(reply, Effect.succeed(message))
          return Effect.void
        }
      }
      if (!message.ok)
        return Effect.logWarning(
          `${id}'s worker update failed: ${message.message ?? message.reason ?? "no reason given"}`,
        )
      return Effect.logInfo(`${id}'s worker update is ${message.state ?? "under way"}`)
    })

  const receive = (current: Link, message: Exclude<FromWorker, Hello | UpdateReply>) => {
    if (link() !== current) return
    if (message.type === "stdin") {
      const input = current.inputs.get(message.req)
      if (input?.id !== message.id) return
      current.inputs.delete(message.req)
      Deferred.doneUnsafe(input.reply, message.ok ? Effect.void : Effect.fail(new Error(message.message)))
      return
    }
    if (message.type === "fs") {
      const call = current.calls.get(message.req)
      if (call) Deferred.doneUnsafe(call, Effect.succeed(message))
      return
    }
    if (message.type === "peer") {
      const reply = current.peers.get(message.req)
      if (reply) Deferred.doneUnsafe(reply, Effect.succeed(message))
      return
    }
    if (message.type === "peer-closed") {
      current.links.delete(message.link)
      return
    }
    const process = processes.get(message.id)
    if (!process) return
    switch (message.type) {
      case "started":
        Deferred.doneUnsafe(process.started, Effect.succeed(message.pid))
        return
      case "failed":
        // A refused start never ran. A refused attach can leave the process running on the worker, for one whose
        // offline output outgrew its buffer, so it is killed and released before nothing tracks it. A refused kill
        // changes nothing: the exit still arrives through the attach, or the attach is refused too.
        if (message.request === "start") gone(message.id, process, new Error(message.message))
        if (message.request === "attach") {
          current.send({ type: "kill", id: message.id, signal: "SIGKILL" })
          current.send({ type: "release", id: message.id })
          gone(
            message.id,
            process,
            new ProcessLost({ machine: id, reason: { _tag: "Refused", detail: message.message } }),
          )
        }
        return
      case "output": {
        if (!process.output) return
        // A chunk past what was delivered follows a lost one; the exit's byte count attaches again from the gap.
        if (message.offset > process.delivered) return
        const fresh = message.data.subarray(process.delivered - message.offset)
        process.delivered += fresh.length
        if (fresh.length > 0) {
          Queue.offerUnsafe(process.output[message.stream], fresh)
          Queue.offerUnsafe(process.output.all, fresh)
        }
        return
      }
      case "exit":
        if (process.output && message.bytes > process.delivered) {
          current.send({ type: "attach", id: message.id, from: process.delivered })
          return
        }
        current.send({ type: "release", id: message.id })
        processes.delete(message.id)
        Deferred.doneUnsafe(process.exited, Effect.succeed(message))
        if (process.output) Object.values(process.output).forEach(Queue.endUnsafe)
    }
  }

  const startProcess = Effect.fnUntraced(function* (input: {
    readonly command: string
    readonly args: ReadonlyArray<string | Redacted.Redacted<string>>
    readonly cwd: string
    readonly env: Readonly<Record<string, string | Redacted.Redacted<string> | undefined>>
    readonly stdin: boolean
    readonly killSignal: Signal
    readonly forceKillAfter?: Duration.Input
    readonly output?: ProcessQueues
    readonly outputFile?: string
  }) {
    const processID = ProcessID.make(crypto.randomUUID())
    const process: Process = {
      started: Deferred.makeUnsafe(),
      output: input.output,
      exited: Deferred.makeUnsafe(),
      delivered: 0,
    }

    // Until the process is gone, sends the signal on each connection as it becomes current, as a kill is safe to
    // repeat.
    const terminate = (signal: Signal) =>
      Effect.flatMap(Deferred.isDone(process.exited), (exited) =>
        exited
          ? Effect.void
          : Effect.raceFirst(
              Effect.ignore(Deferred.await(process.exited)),
              Effect.forever(
                Effect.flatMap(online, (current) => {
                  current.send({ type: "kill", id: processID, signal })
                  return Deferred.await(current.lost)
                }),
              ),
            ),
      )
    const stop = (stopOptions?: ChildProcess.KillOptions) => {
      const signal = stopOptions?.killSignal ?? input.killSignal
      if (!Schema.is(Signal)(signal)) return Effect.fail(unsupported(`${signal} is`))
      if (stopOptions?.forceKillAfter === undefined) return terminate(signal)
      return Effect.timeoutOrElse(terminate(signal), {
        duration: stopOptions.forceKillAfter,
        orElse: () => terminate("SIGKILL"),
      })
    }
    const start: ToWorker = {
      type: "start",
      stdin: input.stdin,
      id: processID,
      argv: [input.command, ...input.args.map(reveal)],
      cwd: input.cwd,
      // The worker's own environment is the base: the server's never crosses, and an unset cannot be sent.
      env: Object.fromEntries(
        Object.entries(input.env).flatMap(([key, value]) => (value === undefined ? [] : [[key, reveal(value)]])),
      ),
      ...(input.outputFile === undefined ? {} : { outputFile: input.outputFile }),
    }
    // Registered and sent in one step, on the connection that is current in that step. Stopped like a local process
    // when the scope that spawned it closes, a start still unanswered included, but never waiting for a machine that
    // is away: a process still there is forgotten, and stopped when the machine's next hello lists it.
    const live = yield* Effect.acquireRelease(
      Effect.suspend(() => {
        const current = link()
        if (!current) return Effect.fail(platform("spawn")(notSent()))
        if (input.outputFile !== undefined && !current.hello.capabilities?.includes("output-file"))
          return Effect.succeed(undefined)
        processes.set(processID, process)
        current.send(start)
        return Effect.succeed(current)
      }),
      (started) =>
        !started
          ? Effect.void
          : stop({ forceKillAfter: input.forceKillAfter ?? CrossSpawnSpawner.RELEASE_FORCE_KILL_AFTER }).pipe(
              Effect.raceFirst(
                Effect.suspend(() => {
                  const current = link()
                  return current ? Deferred.await(current.lost) : Effect.void
                }),
              ),
              Effect.ignore,
              Effect.ensuring(Effect.sync(() => processes.delete(processID))),
            ),
    )
    if (!live) return undefined
    const pid = yield* Deferred.await(process.started).pipe(
      Effect.raceFirst(
        Deferred.await(live.lost).pipe(
          Effect.andThen(Effect.sleep(START_GRACE)),
          Effect.andThen(Effect.fail(new Unknown({ machine: id }))),
        ),
      ),
      Effect.tapError((error) => Effect.sync(() => gone(processID, process, error))),
      Effect.mapError(platform("spawn")),
    )
    return { processID, process, pid, stop }
  })

  const spawner = ChildProcessSpawner.make((command) =>
    Effect.gen(function* () {
      if (command._tag === "PipedCommand") return yield* unsupported("piped commands are")
      const options = command.options
      const killSignal = options.killSignal ?? "SIGTERM"
      const input =
        options.stdin === undefined || typeof options.stdin === "string" || Stream.isStream(options.stdin)
          ? { stream: options.stdin ?? "ignore", endOnDone: true }
          : options.stdin
      const piped = input.stream === "pipe" || Stream.isStream(input.stream)
      if (input.stream !== "ignore" && !piped) return yield* unsupported("stdin is")
      if (options.shell) return yield* unsupported("the shell option is")
      if (options.additionalFds) return yield* unsupported("extra file descriptors are")
      if (options.cwd === undefined) return yield* unsupported("a command without a working directory is")
      if (!Schema.is(Signal)(killSignal)) return yield* unsupported(`${killSignal} is`)

      const queues: ProcessQueues = yield* Effect.all({
        stdout: Queue.unbounded<Uint8Array, PlatformError.PlatformError | Cause.Done>(),
        stderr: Queue.unbounded<Uint8Array, PlatformError.PlatformError | Cause.Done>(),
        all: Queue.unbounded<Uint8Array, PlatformError.PlatformError | Cause.Done>(),
      })
      const started = yield* startProcess({
        command: command.command,
        args: command.args,
        cwd: options.cwd,
        env: options.env ?? {},
        stdin: piped,
        killSignal,
        forceKillAfter: options.forceKillAfter,
        output: queues,
      })
      if (!started) return yield* platform("spawn")(notSent())
      const processID = started.processID
      const process = started.process
      const stop = started.stop

      const write = (data: Uint8Array | null) =>
        Effect.suspend(() => {
          const current = link()
          if (!current) return Effect.fail(notSent())
          if ([...current.inputs.values()].some((pending) => pending.id === processID))
            return Effect.fail(new Error("stdin write already pending"))
          const reply = Deferred.makeUnsafe<void, Error>()
          const request = ++req
          current.inputs.set(request, { id: processID, reply })
          current.send({ type: "stdin", id: processID, req: request, data })
          return Deferred.await(reply).pipe(Effect.ensuring(Effect.sync(() => current.inputs.delete(request))))
        }).pipe(
          Effect.mapError((cause) =>
            PlatformError.systemError({
              _tag: "Unknown",
              module: "Machine",
              method: "stdin",
              description:
                cause instanceof Unknown
                  ? `Lost connection to ${id}. The stdin operation's outcome is unknown.`
                  : cause.message,
              cause,
            }),
          ),
        )
      const stdin = piped
        ? Sink.forEach((data: Uint8Array) =>
            Effect.forEach(
              Array.from({ length: Math.ceil(data.length / MAX_STDIN_CHUNK_SIZE) }, (_, index) =>
                data.subarray(index * MAX_STDIN_CHUNK_SIZE, (index + 1) * MAX_STDIN_CHUNK_SIZE),
              ),
              write,
              { discard: true },
            ),
          ).pipe(Sink.mapEffect(() => (input.endOnDone === false ? Effect.void : write(null))))
        : Sink.fail(unsupported("stdin is"))
      // Stop only when delivery was lost: unsent or unacknowledged input cannot be replayed.
      if (Stream.isStream(input.stream))
        yield* Effect.forkScoped(
          Stream.run(input.stream, stdin).pipe(
            Effect.tapError((error) =>
              error.reason.cause instanceof NotSent || error.reason.cause instanceof Unknown ? stop() : Effect.void,
            ),
          ),
        )
      // As with local pipes, consume either all or stdout/stderr. Drop the unused view,
      // so a long-lived stdio server does not retain a second, unread copy forever.
      const output = (stream: keyof ProcessQueues) =>
        Stream.suspend(() => {
          if (process.selectedView === undefined) {
            process.selectedView = stream === "all" ? "merged" : "separate"
            if (process.selectedView === "merged") {
              Queue.shutdownUnsafe(queues.stdout)
              Queue.shutdownUnsafe(queues.stderr)
            }
            if (process.selectedView === "separate") Queue.shutdownUnsafe(queues.all)
          }
          if ((process.selectedView === "merged") !== (stream === "all"))
            return Stream.fail(
              PlatformError.badArgument({
                module: "Machine",
                method: "output",
                description: "read either all, or stdout and stderr, not both",
              }),
            )
          return Stream.fromQueue(queues[stream])
        })
      return ChildProcessSpawner.makeHandle({
        pid: ChildProcessSpawner.ProcessId(started.pid),
        exitCode: Deferred.await(process.exited).pipe(
          Effect.flatMap((exit) =>
            exit.code === null
              ? Effect.fail(new CrossSpawnSpawner.KilledBySignal(exit.signal as NodeJS.Signals))
              : Effect.succeed(ChildProcessSpawner.ExitCode(exit.code)),
          ),
          Effect.mapError(platform("exitCode")),
        ),
        isRunning: Effect.map(Deferred.isDone(process.exited), (done) => !done),
        kill: stop,
        stdin,
        stdout: output("stdout"),
        stderr: output("stderr"),
        all: output("all"),
        getInputFd: () => Sink.fail(unsupported("extra file descriptors are")),
        getOutputFd: () => Stream.fail(unsupported("extra file descriptors are")),
        unref: Effect.succeed(Effect.void),
      })
    }),
  )

  const spawnToFile: NonNullable<Environment.Driver["spawnToFile"]> = (input) =>
    Effect.gen(function* () {
      const started = yield* startProcess({
        command: input.command,
        args: input.args,
        cwd: input.cwd,
        env: input.env,
        stdin: false,
        killSignal: "SIGTERM",
        forceKillAfter: input.forceKillAfter,
        outputFile: input.outputFile,
      })
      if (!started) return undefined
      return {
        pid: started.pid,
        exit: Deferred.await(started.process.exited).pipe(
          Effect.map((exit): Environment.SpawnedFileExit => ({
            code: exit.code,
            ...(exit.code === null ? { signal: exit.signal } : {}),
            bytes: exit.bytes,
            ...(exit.lines === undefined ? {} : { lines: exit.lines }),
            ...(exit.outputError === undefined ? {} : { outputError: exit.outputError }),
          })),
          Effect.mapError(platform("exitCode")),
        ),
        kill: started.stop,
      }
    })

  // Exact UTF-8 JSON byte length of an outbound `fs` request without base64-encoding `bytes` on the heap.
  const fsBytes = (callID: number, request: Call) => {
    if (request.call === "write" || request.call === "append") {
      const base64 = Math.ceil(request.bytes.byteLength / 3) * 4
      const envelope = utf8.encode(
        JSON.stringify({ type: "fs", req: callID, call: request.call, path: request.path, bytes: "" }),
      ).byteLength
      return envelope + base64
    }
    return utf8.encode(JSON.stringify({ type: "fs", req: callID, ...request })).byteLength
  }

  // The worker keeps the `Files` contract: each call is answered with its own result and only the refusals it allows.
  const call = <A, E extends NotFound | WrongKind = never>(path: string, request: Call) =>
    Effect.suspend(() => {
      const current = link()
      if (!current) {
        const cause = notSent()
        return Effect.fail(
          new Failed({
            path,
            cause,
            ...(cause.offline._tag === "Disconnected" ? { transient: true } : {}),
          }),
        )
      }
      if (
        request.call === "read" &&
        request.range !== undefined &&
        (!Number.isSafeInteger(request.range.offset) ||
          request.range.offset < 0 ||
          !Number.isSafeInteger(request.range.length) ||
          request.range.length < 0)
      ) {
        return Effect.fail(new Failed({ path, cause: new Error("Invalid read range") }))
      }
      const callID = req + 1
      if (fsBytes(callID, request) > Frames.MAX_MESSAGE) {
        return Effect.fail(
          new Failed({
            path,
            cause: new Error(`File ${request.call} exceeds maximum message size (${Frames.MAX_MESSAGE} bytes)`),
          }),
        )
      }
      req = callID
      const reply = Deferred.makeUnsafe<Reply, Unknown>()
      current.calls.set(callID, reply)
      current.send({ type: "fs", req: callID, ...request })
      return Deferred.await(reply).pipe(
        Effect.ensuring(Effect.sync(() => current.calls.delete(callID))),
        Effect.mapError((cause) => new Failed({ path, cause, transient: true })),
      )
    }).pipe(
      Effect.flatMap((reply): Effect.Effect<A, E | Failed> => {
        if (reply.ok) return Effect.succeed(reply.result as A)
        if (reply.error.kind === "not_found") return Effect.fail(new NotFound({ path }) as E)
        if (reply.error.kind === "wrong_kind")
          return Effect.fail(new WrongKind({ path, actual: reply.error.actual }) as E)
        return Effect.fail(new Failed({ path, cause: new Error(reply.error.message) }))
      }),
    )

  const peer = (request: PeerRequest) =>
    Effect.suspend((): Effect.Effect<void, PeerFailed | NotSent | Unknown> => {
      const current = link()
      if (!current) return Effect.fail(notSent())
      const peerID = ++req
      const reply = Deferred.makeUnsafe<PeerReply, Unknown>()
      current.peers.set(peerID, reply)
      current.send({ ...request, req: peerID })
      const wait = Deferred.await(reply)
      const settled = USES_CONTROL_DEADLINE[request.type]
        ? wait.pipe(
            Effect.timeoutOrElse({
              duration: PEER_CONTROL_DEADLINE,
              orElse: () => Effect.fail(new PeerTimeout({ machine: id })),
            }),
          )
        : wait
      return settled.pipe(
        Effect.flatMap((answer) => {
          if (!answer.ok) return Effect.fail(new PeerFailed({ machine: id, reason: answer.message }))
          if (link() !== current) return Effect.void
          if (request.type === "peer-accept" || request.type === "peer-connect") current.links.add(request.link)
          if (request.type === "peer-close") current.links.delete(request.link)
          return Effect.void
        }),
        Effect.ensuring(Effect.sync(() => current.peers.delete(peerID))),
      )
    })

  const update = (options: UpdateOptions = {}) =>
    Effect.suspend(
      (): Effect.Effect<UpdateResult, InvalidVersion | UpdateFailed | UpdateTimeout | NotSent | Unknown> => {
        const version = options.version ?? WORKER_VERSION
        if (!Schema.is(Version)(version)) return Effect.fail(new InvalidVersion({ version }))
        const current = link()
        if (!current) return Effect.fail(notSent())
        if (current.hello.version === undefined)
          return Effect.fail(
            new UpdateFailed({
              machine: id,
              reason: "unsupported",
              detail: "worker predates remote updates; update opencode-worker on that machine manually once",
            }),
          )
        if (options.version === undefined && atLeast(current.hello.version, WORKER_VERSION))
          return Effect.succeed({ version: current.hello.version, state: "up-to-date" })
        const updateID = ++req
        const reply = Deferred.makeUnsafe<UpdateReply, Unknown>()
        current.updates.set(updateID, reply)
        current.send({ type: "update", req: updateID, version, mode: options.mode ?? "drain" })
        return Deferred.await(reply).pipe(
          Effect.timeoutOrElse({
            duration: UPDATE_DEADLINE,
            orElse: () => Effect.fail(new UpdateTimeout({ machine: id })),
          }),
          Effect.flatMap((answer) => {
            if (!answer.ok)
              return Effect.fail(
                new UpdateFailed({
                  machine: id,
                  reason: answer.reason ?? "refused",
                  ...(answer.message === undefined ? {} : { detail: answer.message }),
                }),
              )
            return Effect.succeed({
              version,
              // Every update the worker takes on starts by fetching the new version.
              state: answer.state ?? "downloading",
              ...(answer.runningProcesses === undefined ? {} : { runningProcesses: answer.runningProcesses }),
              ...(answer.activeForwards === undefined ? {} : { activeForwards: answer.activeForwards }),
            })
          }),
          Effect.ensuring(Effect.sync(() => current.updates.delete(updateID))),
        )
      },
    )

  return {
    connect,
    close,
    peer,
    update,
    refuse: (reason) => {
      if (state._tag !== "Connected") state = { _tag: "Refused", reason }
    },
    connected,
    links: () => link()?.links ?? new Set(),
    caseInsensitive: () => (reported ? rules(reported).caseInsensitive : undefined),
    status: () => {
      if (state._tag !== "Connected") return state
      const connection = state.link.describe?.()
      return { _tag: "Connected", hello: state.link.hello, ...(connection ? { connection } : {}) }
    },
    // Its driver runs only argv, cwd and env, under the shell the worker names: `sh -c` when it names none, which is
    // the contract every worker can meet. The path rules and shell are read on each use, so a handle taken before the
    // worker first connected follows the machine it turns out to be.
    environment: {
      ...Environment.make(
        id,
        {
          spawner,
          spawnToFile,
          overrides: {
            stat: (path) => call<FileInfo, NotFound>(path, { call: "stat", path }),
            list: (path) => call<ReadonlyArray<DirEntry>, NotFound | WrongKind>(path, { call: "list", path }),
            read: (path, range) =>
              call<{ info: FileInfo; bytes: Uint8Array }, NotFound | WrongKind>(path, { call: "read", path, range }),
            write: (path, bytes) => call<void>(path, { call: "write", path, bytes }),
            append: (path, bytes) => call<void>(path, { call: "append", path, bytes }),
            remove: (path) => call<void>(path, { call: "remove", path }),
            mkdir: (path) => call<void>(path, { call: "mkdir", path }),
            move: (from, to) => call<void, NotFound>(from, { call: "move", from, to }),
          },
        },
        {
          home: Effect.map(connected, (hello) => hello.home),
        },
      ),
      get path() {
        return rules(reported ?? {}).path
      },
      get shell() {
        return rules(reported ?? {}).shell
      },
      get caseInsensitive() {
        return reported ? rules(reported).caseInsensitive : undefined
      },
    },
  }
}

/** A Map that calls `changed` after each change to what it holds. */
class Watched<K, V> extends Map<K, V> {
  constructor(private readonly changed: () => void) {
    super()
  }
  override set(key: K, value: V) {
    super.set(key, value)
    this.changed()
    return this
  }
  override delete(key: K) {
    const deleted = super.delete(key)
    if (deleted) this.changed()
    return deleted
  }
  override clear() {
    super.clear()
    this.changed()
  }
}

/** A Set that calls `changed` after each change to what it holds. */
class WatchedSet<T> extends Set<T> {
  constructor(
    private readonly changed: () => void,
    values: Iterable<T> = [],
  ) {
    // Not `super(values)`, which would call `add` before `changed` is set.
    super()
    for (const value of values) super.add(value)
  }
  override add(value: T) {
    super.add(value)
    this.changed()
    return this
  }
  override delete(value: T) {
    const deleted = super.delete(value)
    if (deleted) this.changed()
    return deleted
  }
  override clear() {
    super.clear()
    this.changed()
  }
}

const parseVersion = (version: string) => {
  if (!Schema.is(Version)(version)) return undefined
  const parts = version.split(".").map(Number)
  return parts.every(Number.isSafeInteger) ? (parts as [number, number, number]) : undefined
}

const atLeast = (version: string, minimum: string) => {
  const left = parseVersion(version)
  const right = parseVersion(minimum)
  if (!left || !right) return false
  if (left[0] !== right[0]) return left[0] > right[0]
  if (left[1] !== right[1]) return left[1] > right[1]
  return left[2] >= right[2]
}

const reveal = (value: string | Redacted.Redacted<string>) =>
  Redacted.isRedacted(value) ? Redacted.value(value) : value

export * as MachineDriver from "./driver.js"

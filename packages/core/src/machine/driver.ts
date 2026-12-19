import { Machine, Refusal, type Transport } from "@opencode/schema/machine"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { posix, win32 } from "node:path"
import { Cause, Deferred, Duration, Effect, PlatformError, Queue, Redacted, Schema, Sink, Stream, Struct } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { Environment } from "../environment/index.js"
import { Failed, isValidReadRange, NotFound, WrongKind, type DirEntry, type FileInfo, type StreamOptions } from "../environment/files.js"
import { Frames } from "./frames.js"
import { Mux } from "./mux.js"
import {
  ListResult,
  ProcessID,
  ReadResult,
  Signal,
  StatResult,
  Version,
  WORKER_VERSION,
  type FileCall,
  type FromWorker,
  type Hello,
  type PeerCall,
  type PeerLink,
  type ToWorker,
  type UpdateMode,
} from "./wire.js"

/** How long a start whose connection was lost waits for the worker to come back before it is reported unknown. */
const START_GRACE = "15 seconds"
/** How long a replaced same-instance link keeps draining in-flight RPC replies before failing them. */
const DRAIN_GRACE = "5 seconds"
/** How long an update waits for the worker's first answer. */
const UPDATE_DEADLINE = "30 seconds"
/** The worker refuses a stdin write larger than 64 KiB. */
const MAX_STDIN_CHUNK_SIZE = 64 * 1024
/** Files over 64 KiB (and all unbounded reads/streams) use binary `mux-v1` `bulk` channels when available. */
const BULK_THRESHOLD = 64 * 1024
/** Cap whole-file buffered `files.read` over `bulk-read` (64 MiB on Node/Bun, 16 MiB on workerd's 128 MB isolates; use `stream` for larger files). */
const MAX_BUFFERED_BULK_READ = 64 * 1024 * 1024
const MAX_WORKERD_BUFFERED_BULK_READ = 16 * 1024 * 1024
/** Receive window asked for on each forwarded connection: enough for interactive traffic without holding the link's budget. */
const FORWARD_CREDIT = 256 * 1024
/** How long a forwarded connection waits for the worker to answer its open, above the worker's own 30-second connect. */
const FORWARD_OPEN_DEADLINE = "45 seconds"
/** How long a forward waits for a worker's `SETTINGS` to say whether it takes `forward` channels. */
const SETTINGS_DEADLINE = "10 seconds"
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

/**
 * A worker that cannot take connections forwarded from the home: its link carries no `mux-v1` channels (protocol 3), or
 * its `SETTINGS` do not list `forward`.
 */
export class ForwardUnsupported extends Schema.TaggedError<ForwardUnsupported>()("Machine.ForwardUnsupported", {
  machine: Environment.ID,
}) {
  override get message() {
    return `${this.machine}'s worker cannot take ports forwarded from this server; update opencode-worker on ${this.machine}.`
  }
}

/** A worker that did not send its `SETTINGS` in time, so whether it takes `forward` channels is unknown. */
export class ChannelsUnannounced extends Schema.TaggedError<ChannelsUnannounced>()("Machine.ChannelsUnannounced", {
  machine: Environment.ID,
}) {
  override get message() {
    return `${this.machine}'s worker did not announce its channels`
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
export const UpdateResult = Schema.Struct(Struct.omit(Machine.UpdateResult.fields, ["machine"]))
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

/** What a connection asks of the home serving it, beyond the messages it carries. */
export interface ConnectOptions {
  /** Peer links this home ended while the worker was away, closed on it as the connection is served. */
  readonly closeLinks?: ReadonlyArray<PeerLink>
  /** Told as the worker reports one of those links over. */
  readonly linkClosed?: (link: PeerLink) => void
}

/** One connection from the worker, as the endpoint that accepted it hands it over. */
export interface Connection {
  readonly describe?: () => Transport
  readonly hello: Hello
  /**
   * The worker key the link proved, base64url, when its handshake proved one. The home refuses the connection when its
   * machine wears another key by the time it is served, since the worker behind this one no longer belongs to it. A
   * link resumed from an older saved state carries none.
   */
  readonly key?: string
  /** Queues the message and returns. A message queued on a connection that is lost is dropped. */
  readonly send: (message: ToWorker) => void
  /** The messages after `hello`. Ends when the connection is lost. */
  readonly messages: Stream.Stream<Exclude<FromWorker, Hello>>
  /** Present on protocol 4 (`mux-v1`) connections for binary bulk, MCP, forward, and PTY channels. */
  readonly mux?: Mux.Session<Exclude<FromWorker, Hello>, ToWorker>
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
   * Serves one connection until it is lost. A newer connection replaces it for new calls at once; if the newer
   * connection comes from the same worker instance while the previous link still has in-flight RPCs, the previous
   * link stays draining for up to `DRAIN_GRACE` (5 seconds) so those replies can still land without affecting the
   * newer connection. A restarted instance fails the previous link immediately. A connection arriving after `close`
   * is not served.
   */
  readonly connect: (connection: Connection, options?: ConnectOptions) => Effect.Effect<void>
  /**
   * Loses the current connection and fails every process still tracked with `error`, so nothing waits on a worker that
   * will not serve the machine again. The next connection serves it as usual.
   */
  readonly disconnect: (error: Error) => void
  /**
   * Ends the machine for good: `disconnect` and no connection after it is served, so nothing reattaches to an instance
   * that will not be used again.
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
  /**
   * Succeeds while the current connection can carry `forward` channels (protocol 4, with `forward` among the channels
   * the worker's `SETTINGS` list), so a forward fails before it listens.
   */
  readonly forwardable: Effect.Effect<void, NotSent | ForwardUnsupported | ChannelsUnannounced>
  /**
   * Opens a `forward` channel on the current connection: the worker connects to `127.0.0.1:<port>` and the channel
   * carries that connection, a FIN half-closing it. The worker's refusal fails the open with its reason, and so does its
   * silence past `FORWARD_OPEN_DEADLINE`, resetting the channel.
   */
  readonly forward: (
    port: number,
  ) => Effect.Effect<Mux.Channel, NotSent | ForwardUnsupported | ChannelsUnannounced | Mux.ChannelError>
  /**
   * Completes once the current connection is no longer current: lost, or replaced by a newer one. Completes at once
   * while offline.
   */
  readonly detached: Effect.Effect<void>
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

type RpcReply = Extract<FromWorker, { type: "fs" | "stdin" | "peer" | "update" }>
type UpdateReply = Extract<FromWorker, { type: "update" }>

interface Pending {
  readonly stdinProcess?: ProcessID
  readonly deliver: (message: RpcReply) => boolean
  readonly fail: (error: Unknown) => void
}

interface Link {
  readonly describe: Connection["describe"]
  readonly busy: Connection["busy"]
  readonly hello: Hello
  readonly send: Connection["send"]
  readonly mux?: Connection["mux"]
  /** Told as the worker reports a link over, for the home to forget what it asked it to close. */
  readonly closed?: (link: PeerLink) => void
  /** Completed once this link is no longer current (`"drain"` on same-instance replacement, `"lost"` otherwise). */
  readonly detached: Deferred.Deferred<"lost" | "drain">
  /** Completed once a draining link has no pending RPCs remaining. */
  readonly drained: Deferred.Deferred<void>
  readonly lost: Deferred.Deferred<void>
  /** Requests sent on this connection and not yet answered (file calls, stdin writes, peer requests, updates). */
  readonly pending: Map<number, Pending>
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

/** Whether a worker's answer fits the call it answers, rather than another call's result decoded into it. */
const matchesReply = (call: Call["call"], result: unknown) => {
  switch (call) {
    case "stat":
      return Schema.is(StatResult)(result)
    case "list":
      return Schema.is(ListResult)(result)
    case "read":
      return Schema.is(ReadResult)(result)
    case "write":
    case "append":
    case "remove":
    case "mkdir":
    case "move":
      return result === null
  }
}

/** The refusals each call's `Files` contract allows; every other kind is a failure the call has to report as `Failed`. */
const allowsRefusal = (call: Call["call"], kind: "not_found" | "wrong_kind") => {
  if (call === "stat" || call === "move") return kind === "not_found"
  return call === "list" || call === "read"
}

/** A machine reached through a worker that dials in: its environment, and where the worker's connections arrive. */
export const make = (id: Environment.ID): Interface => {
  // Each change to this state, with the messages it sends, is one synchronous step: nothing else runs and nothing is
  // interrupted half-way through one, so a command is never reported unsent after it was sent. Hence the plain
  // variables and the `Unsafe` calls.
  // Every collection `busy` counts reports its changes, so no change is missed wherever it is made.
  const processes = new Watched<ProcessID, Process>(() => report())
  const draining = new Set<Link>()
  let state: Offline | { readonly _tag: "Connected"; readonly link: Link } = disconnected
  const link = () => (state._tag === "Connected" ? state.link : undefined)
  const report = () => {
    const current = link()
    if (!current?.busy) return
    const busy =
      processes.size > 0 ||
      current.pending.size > 0 ||
      current.links.size > 0 ||
      draining.size > 0 ||
      (current.mux?.openChannels() ?? 0) > 0
    if (current.told === busy) return
    current.told = busy
    current.busy(busy)
  }
  let next = Deferred.makeUnsafe<Link>()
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
  // A protocol 4 worker that predates `forward` cannot decode its OPEN, so only one whose SETTINGS list it gets one.
  const forwarding = Effect.suspend(
    (): Effect.Effect<NonNullable<Link["mux"]>, NotSent | ForwardUnsupported | ChannelsUnannounced> => {
      const current = link()
      if (!current) return Effect.fail(notSent())
      const mux = current.mux
      if (!mux) return Effect.fail(new ForwardUnsupported({ machine: id }))
      return mux.peerChannels.pipe(
        Effect.timeoutOrElse({
          duration: SETTINGS_DEADLINE,
          orElse: () => Effect.fail(new ChannelsUnannounced({ machine: id })),
        }),
        Effect.flatMap((channels) =>
          channels.includes("forward") ? Effect.succeed(mux) : Effect.fail(new ForwardUnsupported({ machine: id })),
        ),
      )
    },
  )
  const platform = (method: string) => (cause: Error) =>
    PlatformError.systemError({ _tag: "Unknown", module: "Machine", method, description: cause.message, cause })
  const unsupported = (what: string) =>
    PlatformError.badArgument({ module: "Machine", method: "spawn", description: `${what} not supported on ${id}` })

  // Idempotent, so a replaced or draining connection ending later changes nothing on the active link.
  const lose = (current: Link) => {
    const wasDraining = draining.delete(current)
    if (link() === current) state = disconnected
    Deferred.doneUnsafe(current.detached, Effect.succeed("lost"))
    Deferred.doneUnsafe(current.lost, Effect.void)
    const error = new Unknown({ machine: id })
    current.pending.forEach((entry) => entry.fail(error))
    current.pending.clear()
    current.links.clear()
    if (wasDraining) report()
  }

  const drainLink = (previous: Link) => {
    draining.add(previous)
    previous.mux?.goAway(Mux.ResetCode.Superseded, "link superseded")
    // Detach `previous` from `state` before process reconciliation runs so `processes.delete` never reports `busy` on it.
    if (link() === previous) state = disconnected
    Deferred.doneUnsafe(previous.detached, Effect.succeed("drain"))
  }

  const sendRequest = <A, E = never>(
    current: Link,
    message: (requestID: number) => ToWorker,
    match: (msg: RpcReply) => Effect.Effect<A, E> | undefined,
    stdinProcess?: ProcessID,
  ) => {
    const requestID = ++req
    const reply = Deferred.makeUnsafe<A, E | Unknown>()
    current.pending.set(requestID, {
      stdinProcess,
      deliver: (msg) => {
        const outcome = match(msg)
        if (!outcome) return false
        // Removed here, not when the waiter resumes, so a later frame with the same `req` is not matched again.
        current.pending.delete(requestID)
        Deferred.doneUnsafe(reply, outcome)
        return true
      },
      fail: (error) => Deferred.doneUnsafe(reply, Effect.fail(error)),
    })
    current.send(message(requestID))
    return Deferred.await(reply).pipe(Effect.ensuring(Effect.sync(() => current.pending.delete(requestID))))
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

  // Nothing is served after this: the machine is gone, whatever connection is on its way.
  let closed = false

  // Loses the current connection and any draining links, and with them every process the worker held.
  const disconnect = (error: Error) => {
    const current = link()
    if (current) lose(current)
    for (const old of [...draining]) lose(old)
    for (const [processID, process] of processes) gone(processID, process, error)
  }

  const close = (error: Error) => {
    closed = true
    disconnect(error)
  }

  const connect = (connection: Connection, options?: ConnectOptions) =>
    Effect.suspend(() => {
      if (closed) return Effect.void
      const previous = link()
      const restarted = connection.hello.instance !== reported?.instance
      if (restarted) {
        if (previous) lose(previous)
        for (const old of [...draining]) lose(old)
      }
      if (!restarted && previous)
        (previous.pending.size > 0 || (previous.mux?.openChannels() ?? 0) > 0 ? drainLink : lose)(previous)
      // Links this home ended while the worker was away are not links of this connection: they are left out before
      // anything counts them busy, and closed once the connection is served.
      const ended = new Set(options?.closeLinks ?? [])
      const checkDrained = () => {
        if (draining.has(current) && current.pending.size === 0 && (current.mux?.openChannels() ?? 0) === 0)
          Deferred.doneUnsafe(current.drained, Effect.void)
        report()
      }
      const current: Link = {
        describe: connection.describe,
        busy: connection.busy,
        hello: connection.hello,
        send: connection.send,
        mux: connection.mux,
        closed: options?.linkClosed,
        detached: Deferred.makeUnsafe(),
        drained: Deferred.makeUnsafe(),
        lost: Deferred.makeUnsafe(),
        pending: new Watched(checkDrained),
        links: new WatchedSet(
          report,
          (connection.hello.links ?? []).filter((stale) => !ended.has(stale)),
        ),
      }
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
      // The worker kept links this home ended while it was away: they close here, in the same step the connection is
      // served, so a removal or a re-pair it missed leaves no Iroh link behind. Any `peer` reply is final (a pending
      // or absent link sends no `peer-closed`, and a worker built without Iroh replies `ok: false`), so forget it then.
      for (const stale of ended) {
        const closeReq = ++req
        current.pending.set(closeReq, {
          deliver: (message) => {
            if (message.type !== "peer") return false
            current.pending.delete(closeReq)
            current.closed?.(stale)
            return true
          },
          fail: () => {},
        })
        current.send({ type: "peer-close", req: closeReq, link: stale })
      }
      for (const finish of lost) finish()
      Deferred.doneUnsafe(next, Effect.succeed(current))
      next = Deferred.makeUnsafe()
      const stop = Effect.raceFirst(
        Deferred.await(current.lost),
        Deferred.await(current.detached).pipe(
          Effect.flatMap((reason) =>
            reason === "drain"
              ? Effect.raceFirst(Deferred.await(current.drained), Effect.sleep(DRAIN_GRACE)).pipe(
                  Effect.andThen(Effect.sync(() => lose(current))),
                )
              : Effect.void,
          ),
        ),
      )
      const unwatchMux = current.mux?.onChannelsChange(checkDrained)
      return connection.messages.pipe(
        Stream.interruptWhen(stop),
        Stream.runForEach((message) =>
          message.type === "update" ? updated(current, message) : Effect.sync(() => receive(current, message)),
        ),
        Effect.ensuring(
          Effect.sync(() => {
            unwatchMux?.()
            lose(current)
          }),
        ),
      )
    })

  // Request IDs are unique per driver instance, so on the active link a reply for an in-flight peer/update call
  // started before make-before-break failover can also settle the entry waiting on a draining link.
  const deliverPending = (current: Link, active: boolean, requestID: number, message: RpcReply) => {
    if (current.pending.get(requestID)?.deliver(message)) return true
    if (!active) return false
    for (const old of draining) {
      if (old.pending.get(requestID)?.deliver(message)) return true
    }
    return false
  }

  // The first answer to an update settles its request; what follows with the same `req`, or with none, is progress.
  const updated = (current: Link, message: UpdateReply) =>
    Effect.suspend(() => {
      const active = link() === current
      if (!active && !draining.has(current)) return Effect.void
      if (message.req !== undefined && deliverPending(current, active, message.req, message)) return Effect.void
      if (!active) return Effect.void
      if (!message.ok)
        return Effect.logWarning(
          `${id}'s worker update failed: ${message.message ?? message.reason ?? "no reason given"}`,
        )
      return Effect.logInfo(`${id}'s worker update is ${message.state ?? "under way"}`)
    })

  const receive = (current: Link, message: Exclude<FromWorker, Hello | UpdateReply>) => {
    const active = link() === current
    if (!active && !draining.has(current)) return
    if (message.type === "stdin" || message.type === "fs" || message.type === "peer") {
      deliverPending(current, active, message.req, message)
      return
    }
    if (!active) return
    if (message.type === "peer-closed") {
      current.links.delete(message.link)
      current.closed?.(message.link)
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
        // means the worker has no running process by that ID, and its exit may never have reached this connection:
        // attaching again brings the exit, or a refused attach.
        if (message.request === "start") gone(message.id, process, new Error(message.message))
        if (message.request === "kill") current.send({ type: "attach", id: message.id, from: process.delivered })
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
                  return Deferred.await(current.detached)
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
          return Effect.fail(
            platform("spawn")(
              new Error(`${id}'s worker does not support output-file; update opencode-worker on that machine`),
            ),
          )
        processes.set(processID, process)
        current.send(start)
        return Effect.succeed(current)
      }),
      () =>
        stop({ forceKillAfter: input.forceKillAfter ?? CrossSpawnSpawner.RELEASE_FORCE_KILL_AFTER }).pipe(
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
      const processID = started.processID
      const process = started.process
      const stop = started.stop

      const write = (data: Uint8Array | null) =>
        Effect.suspend(() => {
          const current = link()
          if (!current) return Effect.fail(notSent())
          if (
            [current, ...draining].some((entry) =>
              [...entry.pending.values()].some((pending) => pending.stdinProcess === processID),
            )
          )
            return Effect.fail(new Error("stdin write already pending"))
          return sendRequest(
            current,
            (requestID) => ({ type: "stdin", id: processID, req: requestID, data }),
            (msg) =>
              msg.type === "stdin" && msg.id === processID
                ? msg.ok
                  ? Effect.void
                  : Effect.fail(new Error(msg.message))
                : undefined,
            processID,
          )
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
      // For producer failures before EOF, still close remote stdin unless `endOnDone` is false so the child does not hang.
      if (Stream.isStream(input.stream))
        yield* Effect.forkScoped(
          Stream.run(
            input.endOnDone === false
              ? input.stream
              : input.stream.pipe(Stream.tapError(() => write(null).pipe(Effect.ignore))),
            stdin,
          ).pipe(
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
      return {
        pid: started.pid,
        exit: Deferred.await(started.process.exited).pipe(
          Effect.map(
            (exit): Environment.SpawnedFileExit => ({
              code: exit.code,
              ...(exit.code === null ? { signal: exit.signal } : {}),
              bytes: exit.bytes,
              ...(exit.lines === undefined ? {} : { lines: exit.lines }),
              ...(exit.outputError === undefined ? {} : { outputError: exit.outputError }),
            }),
          ),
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
      if (request.call === "read" && request.range !== undefined && !isValidReadRange(request.range)) {
        return Effect.fail(new Failed({ path, cause: new Error("Invalid read range") }))
      }
      const maxMessage = current.mux ? Mux.MAX_CONTROL_MESSAGE : Frames.MAX_MESSAGE
      if (fsBytes(req + 1, request) > maxMessage) {
        return Effect.fail(
          new Failed({
            path,
            cause: new Error(`File ${request.call} exceeds maximum message size (${maxMessage} bytes)`),
          }),
        )
      }
      return sendRequest(
        current,
        (requestID) => ({ type: "fs", req: requestID, ...request }),
        (msg) => (msg.type === "fs" ? Effect.succeed(msg) : undefined),
      ).pipe(Effect.mapError((cause) => new Failed({ path, cause, transient: true })))
    }).pipe(
      Effect.flatMap((reply): Effect.Effect<A, E | Failed> => {
        if (!reply.ok) {
          if (reply.error.kind === "not_found" && allowsRefusal(request.call, reply.error.kind))
            return Effect.fail(new NotFound({ path }) as E)
          if (reply.error.kind === "wrong_kind" && allowsRefusal(request.call, reply.error.kind))
            return Effect.fail(new WrongKind({ path, actual: reply.error.actual }) as E)
          // A refusal this call cannot report as itself is the failure its own contract allows instead.
          return Effect.fail(new Failed({ path, cause: new Error(reply.error.message) }))
        }
        if (!matchesReply(request.call, reply.result))
          return Effect.fail(
            new Failed({ path, cause: new Error(`Worker answered ${request.call} with an unexpected result`) }),
          )
        return Effect.succeed(reply.result as A)
      }),
    )

  const peer = (request: PeerRequest) =>
    Effect.suspend((): Effect.Effect<void, PeerFailed | NotSent | Unknown> => {
      const current = link()
      if (!current) return Effect.fail(notSent())
      return sendRequest(
        current,
        (requestID) => ({ ...request, req: requestID }),
        (msg) => {
          if (msg.type !== "peer") return undefined
          if (!msg.ok) return Effect.fail(new PeerFailed({ machine: id, reason: msg.message }))
          // Update the current active link (not `current`, which may be draining after same-instance failover) before
          // `pending.delete` runs so `busy` never dips to false. If no link is connected, the next `hello.links`
          // carries the worker's live peer links.
          const active = link()
          if (request.type === "peer-accept" || request.type === "peer-connect") active?.links.add(request.link)
          if (request.type === "peer-close") active?.links.delete(request.link)
          return Effect.void
        },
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
        return sendRequest(
          current,
          (requestID) => ({ type: "update", req: requestID, version, mode: options.mode ?? "drain" }),
          (msg) => (msg.type === "update" ? Effect.succeed(msg) : undefined),
        ).pipe(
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
        )
      },
    )

  const caseInsensitive = () => (reported ? rules(reported).caseInsensitive : undefined)

  const isRelayedLink = (current: Link) => {
    const desc = current.describe?.()
    return desc?.type === "iroh" && desc.route?.path === "relayed"
  }

  const mapChannelWriteError = (path: string, error: Mux.ChannelError): Failed => {
    if (error.fsError) return new Failed({ path, cause: new Error(error.fsError.message) })
    const transient = error.code === Mux.ResetCode.Superseded || error.code === Mux.ResetCode.Cancel
    return new Failed({ path, cause: error, ...(transient ? { transient: true } : {}) })
  }

  const mapChannelReadError = (path: string, error: Mux.ChannelError): NotFound | WrongKind | Failed => {
    if (error.fsError) {
      if (error.fsError.kind === "not_found") return new NotFound({ path })
      if (error.fsError.kind === "wrong_kind") return new WrongKind({ path, actual: error.fsError.actual })
      return new Failed({ path, cause: new Error(error.fsError.message) })
    }
    return mapChannelWriteError(path, error)
  }

  const openBulkRead = (
    current: Link,
    mux: Mux.Session<Exclude<FromWorker, Hello>, ToWorker>,
    path: string,
    range?: { readonly offset: number; readonly length: number },
  ) => {
    if (range !== undefined && !isValidReadRange(range))
      return Effect.fail(new Failed({ path, cause: new Error("Invalid read range") }))
    const credit = isRelayedLink(current) ? Mux.RELAYED_PER_CHANNEL_BULK_CREDIT : Mux.PER_CHANNEL_BULK_CREDIT
    return mux
      .open({ kind: "bulk-read", path, ...(range === undefined ? {} : { range }), initialCredit: credit }, "bulk")
      .pipe(
        Effect.mapError((error) => mapChannelReadError(path, error)),
        Effect.flatMap((channel) => {
          const info = channel.ack.info
          if (!info) {
            channel.reset(Mux.ResetCode.ProtocolError, "missing FileInfo on bulk-read ack")
            return Effect.fail(new Failed({ path, cause: new Error("Worker omitted FileInfo on bulk-read") }))
          }
          return Effect.succeed({ info, channel })
        }),
      )
  }

  const bulkReadAll = (
    current: Link,
    mux: Mux.Session<Exclude<FromWorker, Hello>, ToWorker>,
    path: string,
    range?: { readonly offset: number; readonly length: number },
  ) =>
    Effect.acquireUseRelease(
      openBulkRead(current, mux, path, range),
      ({ info, channel }) => {
        const cap = mux.bulkBudget() <= Mux.WORKERD_BUDGETS.bulk ? MAX_WORKERD_BUFFERED_BULK_READ : MAX_BUFFERED_BULK_READ
        const expectedSize =
          range === undefined ? info.size : Math.min(Math.max(0, info.size - range.offset), range.length)
        if (expectedSize > cap)
          return Effect.fail(
            new Failed({
              path,
              cause: new Error(`File read exceeds maximum buffered size (${cap} bytes); use stream`),
            }),
          )
        // Preallocate one buffer from expectedSize to avoid 3x peak memory from Buffer.concat + copy; fall back to
        // growing if the file grew concurrently on disk (still bounded by `cap`).
        let out = new Uint8Array(expectedSize)
        let offset = 0
        return Stream.runForEach(channel.chunks, (chunk) => {
          const next = offset + chunk.byteLength
          if (next > cap)
            return Effect.fail(
              new Failed({
                path,
                cause: new Error(`File read exceeds maximum buffered size (${cap} bytes); use stream`),
              }),
            )
          if (next > out.byteLength) {
            const grown = new Uint8Array(Math.min(cap, Math.max(next, out.byteLength * 2)))
            grown.set(out.subarray(0, offset))
            out = grown
          }
          out.set(chunk, offset)
          offset = next
          return Effect.void
        }).pipe(
          Effect.mapError((error) => (error instanceof Failed ? error : mapChannelReadError(path, error))),
          Effect.map(() => ({
            info,
            bytes: offset === out.byteLength ? out : out.subarray(0, offset),
          })),
        )
      },
      ({ channel }) =>
        // Reset is a no-op once the channel already closed cleanly on remote FIN; guarantees zero leaks on early exit/interrupt.
        Effect.sync(() => channel.reset(Mux.ResetCode.Cancel, "Read finished")),
    )

  const readBulkWriteOutcome = (path: string, channel: Mux.Channel) =>
    Stream.runCollect(channel.chunks).pipe(
      Effect.mapError((error) => mapChannelWriteError(path, error)),
      Effect.flatMap((replyChunks) => {
        const replyBytes =
          replyChunks.length === 0
            ? new Uint8Array(0)
            : replyChunks.length === 1
              ? replyChunks[0]
              : new Uint8Array(Buffer.concat(replyChunks))
        const decoded = Mux.decodeBulkWriteOutcome(new TextDecoder().decode(replyBytes))
        if (decoded._tag === "None")
          return Effect.fail(new Failed({ path, cause: new Error("Worker returned unreadable bulk-write outcome") }))
        if (!decoded.value.ok) return Effect.fail(new Failed({ path, cause: new Error(decoded.value.error.message) }))
        return Effect.void
      }),
    )

  const bulkWriteStream = <E>(
    mux: Mux.Session<Exclude<FromWorker, Hello>, ToWorker>,
    path: string,
    mode: "write" | "append",
    chunks: Stream.Stream<Uint8Array, E>,
  ): Effect.Effect<void, E | Failed> =>
    Effect.acquireUseRelease(
      mux
        .open({ kind: "bulk-write", path, mode, initialCredit: 4096 }, "bulk")
        .pipe(Effect.mapError((error) => mapChannelWriteError(path, error))),
      (channel) => {
        // Read outcome concurrently with sending so a mid-write disk error immediately interrupts blocked senders.
        const sendAll = Stream.runForEach(chunks, (chunk) =>
          channel.send(chunk).pipe(Effect.mapError((error) => mapChannelWriteError(path, error))),
        ).pipe(
          Effect.andThen(channel.finish().pipe(Effect.mapError((error) => mapChannelWriteError(path, error)))),
        )
        return Effect.all([sendAll, readBulkWriteOutcome(path, channel)], {
          concurrency: 2,
          discard: true,
        })
      },
      (channel, exit) =>
        exit._tag === "Failure"
          ? Effect.sync(() => channel.reset(Mux.ResetCode.Cancel, "Write aborted"))
          : Effect.void,
    )

  const muxStream = (
    path: string,
    options?: StreamOptions,
  ): Stream.Stream<Uint8Array, NotFound | WrongKind | Failed> => {
    if (options?.bytesToRead !== undefined && options.bytesToRead <= 0) return Stream.empty
    return Stream.unwrap(
      Effect.suspend(() => {
        const current = link()
        if (!current) {
          const cause = notSent()
          return Effect.fail(
            new Failed({ path, cause, ...(cause.offline._tag === "Disconnected" ? { transient: true } : {}) }),
          )
        }
        if (!current.mux) return Effect.fail(new Failed({ path, cause: new Error("Link does not support mux bulk") }))
        const range =
          options?.offset !== undefined || options?.bytesToRead !== undefined
            ? { offset: Math.max(0, options?.offset ?? 0), length: options?.bytesToRead ?? Number.MAX_SAFE_INTEGER }
            : undefined
        return Effect.acquireRelease(openBulkRead(current, current.mux, path, range), ({ channel }) =>
          Effect.sync(() => channel.reset(Mux.ResetCode.Cancel, "Stream closed")),
        ).pipe(
          Effect.map(({ channel }) =>
            channel.chunks.pipe(Stream.mapError((error) => mapChannelReadError(path, error))),
          ),
        )
      }),
    )
  }

  const muxWriteStream = <E>(path: string, chunks: Stream.Stream<Uint8Array, E>): Effect.Effect<void, E | Failed> =>
    Effect.suspend(() => {
      const current = link()
      if (!current) {
        const cause = notSent()
        return Effect.fail(
          new Failed({ path, cause, ...(cause.offline._tag === "Disconnected" ? { transient: true } : {}) }),
        )
      }
      if (!current.mux) return Effect.fail(new Failed({ path, cause: new Error("Link does not support mux bulk") }))
      return bulkWriteStream(current.mux, path, "write", chunks)
    })
  return {
    connect,
    disconnect,
    close,
    peer,
    update,
    refuse: (reason) => {
      if (state._tag !== "Connected") state = { _tag: "Refused", reason }
    },
    connected,
    forwardable: Effect.asVoid(forwarding),
    forward: (port) =>
      Effect.flatMap(forwarding, (mux) =>
        mux.open({ kind: "forward", port, initialCredit: FORWARD_CREDIT }, "forward").pipe(
          // Interrupting the open resets the channel, so a worker that answers late finds it gone.
          Effect.timeoutOrElse({
            duration: FORWARD_OPEN_DEADLINE,
            orElse: () =>
              Effect.fail(
                new Mux.ChannelError({
                  code: Mux.ResetCode.Cancel,
                  message: `${id}'s worker did not answer within ${FORWARD_OPEN_DEADLINE}`,
                }),
              ),
          }),
        ),
      ),
    detached: Effect.suspend(() => {
      const current = link()
      return current ? Effect.asVoid(Deferred.await(current.detached)) : Effect.void
    }),
    links: () => link()?.links ?? new Set(),
    caseInsensitive,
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
              Effect.suspend(() => {
                const current = link()
                if (current?.mux && (range === undefined || range.length > BULK_THRESHOLD))
                  return bulkReadAll(current, current.mux, path, range)
                return call<{ info: FileInfo; bytes: Uint8Array }, NotFound | WrongKind>(path, {
                  call: "read",
                  path,
                  range,
                })
              }),
            write: (path, bytes) =>
              Effect.suspend(() => {
                const current = link()
                if (current?.mux && bytes.byteLength > BULK_THRESHOLD)
                  return bulkWriteStream(current.mux, path, "write", Stream.succeed(bytes))
                return call<void>(path, { call: "write", path, bytes })
              }),
            append: (path, bytes) =>
              Effect.suspend(() => {
                const current = link()
                if (current?.mux && bytes.byteLength > BULK_THRESHOLD)
                  return bulkWriteStream(current.mux, path, "append", Stream.succeed(bytes))
                return call<void>(path, { call: "append", path, bytes })
              }),
            get stream() {
              return link()?.mux ? muxStream : undefined
            },
            get writeStream() {
              return link()?.mux ? muxWriteStream : undefined
            },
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
        return caseInsensitive()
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

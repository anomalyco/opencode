export * as Shell from "./shell.js"

import path from "path"
import { isUtf8 } from "node:buffer"
import {
  Clock,
  Context,
  Deferred,
  Duration,
  Effect,
  Exit,
  Fiber,
  FiberSet,
  Latch,
  Layer,
  Option,
  type PlatformError,
  Result,
  Schema,
  Schedule,
  type Scope,
  Stream,
} from "effect"
import { ChildProcess } from "effect/process"
import { produce } from "immer"
import { Shell } from "@opencode/schema/shell"
import { AppProcess } from "@opencode/util/process"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import type { ShellCreateBefore } from "@opencode/plugin/effect/shell"
import { Bus } from "./bus.js"
import { Config } from "./config.js"
import { EnvironmentHost } from "./environment/host.js"
import { Environment } from "./environment/index.js"
import { EnvironmentPath } from "./environment/path.js"
import { FileRetention } from "./file-retention.js"
import { Location } from "./location.js"
import { PersistentPty } from "./persistent-pty.js"
import { PluginHooks } from "./plugin/hooks.js"
import { SessionEnvironment } from "./session/environment.js"
import { SessionSchema } from "./session/schema.js"
import { EnvSecret } from "./env-secret.js"
import { Flag } from "./flag.js"
import { ShellCapture } from "./shell/capture.js"
import { ShellResult } from "./shell/result.js"
import { ShellSelect } from "./shell/select.js"
import { ToolOutput } from "./tool-output.js"

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Shell.NotFoundError", {
  id: Shell.ID,
}) {}

// Keep recent exited processes observable in memory. Evicting one past the cap keeps its output file;
// the time-based sweep deletes files, including those left by restarts. A retained shell waits for its call to
// read the result, so it does not count against the cap; the time-based sweep still deletes its output file.
const EXITED_LIMIT = 25
export const RETENTION = Duration.days(7)
export const DIRECTORY = "shell"
const CLEANUP_DELAY = Duration.minutes(2)
const CLEANUP_LIMIT = 5_000
const RECOVERY_TIMEOUT = Duration.millis(1_500)
const RECOVERY_RETRY_DELAY = Duration.millis(500)
const RECOVERY_RETRIES = 2
const RECOVERY_BACKGROUND_DELAY = Duration.seconds(2)
const RECOVERY_BACKGROUND_RETRIES = 4
const RECOVERY_SNAPSHOT_TTL = Duration.seconds(5)
const SPAN_COMMAND_LIMIT = 200
const STOP_GRACE = Duration.seconds(3)

export const StopGrace = Context.Reference<Duration.Input>("@opencode/Shell/StopGrace", {
  defaultValue: () => STOP_GRACE,
})
// Bounds the reads a result needs when the daemon did not report the line count, so stopping a call stays quick.
const COUNT_NEWLINES_LIMIT = 16 * 1024 * 1024

type Info = Shell.Info
export type StopReason = "timeout" | "killed"
/** The tool call that started a command, so a server that took over can settle it. */
export const ToolCall = Schema.Struct({
  sessionID: Schema.String,
  assistantMessageID: Schema.String,
  callID: Schema.String,
})
export type ToolCall = typeof ToolCall.Type

type CreateInput = Shell.CreateInput & {
  shell?: string
  toolCall?: ToolCall
  // A call waits on the command; a restart moves it to the background and drops its timeout deadline.
  waited?: boolean
  // Keep the finished command past the exited cap until `release`, so a call that has not read its result yet
  // (one waiting across a restart, or a suspended Code Mode call) still finds it.
  retain?: boolean
  // Where the working directory lives, and so where the command runs. The Location's own environment when unset.
  environment?: Environment.Interface
}

// What a server needs to take a daemon-run command back after a restart, kept in the daemon's metadata.
const Stored = Schema.Struct({
  id: Shell.ID,
  command: Schema.String,
  shell: Schema.String,
  location: Schema.Struct({ directory: Schema.String, workspaceID: Schema.optionalKey(Schema.String) }),
  metadata: Shell.Metadata,
  toolCall: Schema.optional(ToolCall),
  timeoutDeadline: Schema.optional(Schema.Number),
  stopReason: Schema.optional(Schema.Literals(["timeout", "killed"])),
  retain: Schema.optional(Schema.Boolean),
})
type Stored = typeof Stored.Type
const decodeStored = Schema.decodeUnknownOption(Stored)

type CommandProcess = {
  readonly pid?: number
  readonly startedAt: number
  readonly output: ShellCapture.OutputStore
  readonly hasExited?: () => boolean
  readonly store?: (metadata: Stored) => Effect.Effect<void, { readonly message: string }>
  readonly wait: () => Effect.Effect<
    { readonly exitCode?: number; readonly signal?: string; readonly exitedAt: number; readonly killed?: string },
    { readonly message: string }
  >
  readonly signal: (signal: "SIGTERM" | "SIGKILL") => Effect.Effect<void, { readonly message: string }>
  readonly remove: () => Effect.Effect<void, { readonly message: string }>
}
type Run = {
  info: Info
  process: CommandProcess
  toolCall?: ToolCall
  timeoutDeadline?: number
  stopReason?: StopReason
  retain?: boolean
  killed?: string
  done: Deferred.Deferred<Info, NotFoundError>
  timeoutFiber?: Fiber.Fiber<void>
  stopping?: Fiber.Fiber<void>
  wait?: Fiber.Fiber<void>
}
type RunCreateInput = {
  readonly info: Info
  readonly args: readonly string[]
  readonly env: Readonly<Record<string, string>>
  readonly timeout: number
  readonly toolCall: ToolCall | undefined
  readonly waited: boolean
  readonly retain: boolean | undefined
  readonly outputPath: string
}

/**
 * Location-owned non-interactive shell command process service.
 *
 * Each `create` starts one shell command, captures combined stdout/stderr to a
 * file, and returns an ID. Clients poll `get` for status and `output` for
 * file-backed output by cursor. No session, message, or permission state lives
 * here; callers (e.g. `ShellTool`) own that association and store the shell ID.
 *
 * Local commands run in the process daemon when it is available (`Daemon`), so they outlive a planned server
 * restart: the next server takes them back. Remote workspaces, a working directory in another environment and an
 * unavailable daemon keep spawning them from the server.
 */
export interface Interface {
  readonly create: <E = never, R = never>(
    input: CreateInput,
    before?: (input: ShellCreateBefore) => Effect.Effect<void, E, R>,
  ) => Effect.Effect<Shell.Info, E | AppProcess.AppProcessError, R>
  // Currently running commands only; exited shells are retained for get/output but excluded here.
  readonly list: () => Effect.Effect<Shell.Info[]>
  readonly get: (id: Shell.ID) => Effect.Effect<Shell.Info, NotFoundError>
  // Resolves once the command reaches a terminal status, returning its final Info. Fails with
  // NotFoundError if the command is unknown or is removed before it terminates.
  readonly wait: (id: Shell.ID) => Effect.Effect<Shell.Info, NotFoundError>
  // A known shell's terminal state and bounded tail. Missing capture remains distinct from its exit status.
  // With `wait`, stops waiting for the exit after that long and returns the output so far, still running.
  readonly result: (
    started: Shell.Info,
    options?: { readonly wait?: Duration.Input },
  ) => Effect.Effect<ShellResult.Result>
  // Replaces the running command's timeout from now; zero clears it. Ignored once the command has
  // ended or timed out, even while its process is still being killed or its output captured.
  readonly timeout: (id: Shell.ID, duration: number) => Effect.Effect<Shell.Info, NotFoundError>
  // Stops a running command gracefully (SIGTERM, then SIGKILL after 3 s) without forgetting it: it ends
  // with the given status and stays observable until retention evicts it. Returns at
  // once; `wait` observes the exit. Ignored once the command has ended or is already stopping.
  readonly stop: (id: Shell.ID, reason: StopReason) => Effect.Effect<Shell.Info, NotFoundError>
  // The daemon command a tool call started, while it is known here (including one taken back after a restart).
  readonly byToolCall: (call: ToolCall) => Effect.Effect<Shell.Info | undefined>
  readonly output: (id: Shell.ID, input?: Shell.OutputInput) => Effect.Effect<Shell.Output, NotFoundError>
  readonly remove: (id: Shell.ID) => Effect.Effect<void, NotFoundError>
  // Clears a retained shell, so the exited cap may evict it now that its call has read the result.
  readonly release: (id: Shell.ID) => Effect.Effect<void, NotFoundError>
  /** Waits for any in-flight daemon recovery (including bounded background retries) to settle for this Location. */
  readonly awaitRecovery: Effect.Effect<void>
  /** Runs `effect` until it ends or the server stops, outliving this Location (e.g. a job's completion notice). */
  readonly watch: DaemonInterface["watch"]
  /** Whether the server is handing this daemon-run command over to the next one, which takes it over. */
  readonly handoffPrepared: (id: Shell.ID) => boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Shell") {}

export const cleanup = Effect.fn("Shell.cleanup")(function* (options?: {
  readonly limit?: number
  readonly after?: string
}) {
  const fs = yield* FSUtil.Service
  const global = yield* Global.Service
  const pty = yield* PersistentPty.Service
  const directory = path.join(global.data, DIRECTORY)
  const projects = yield* fs.readDirectoryEntries(directory).pipe(
    Effect.map((entries) => entries.filter((entry) => entry.type === "Directory")),
    Effect.orElseSucceed(() => []),
  )
  const files = yield* Effect.forEach(
    projects,
    (project) =>
      fs.readDirectoryEntries(path.join(directory, project.name)).pipe(
        Effect.map((entries) =>
          entries.flatMap((entry) =>
            entry.type === "File" && ShellCapture.OUTPUT_FILE_PATTERN.test(entry.name)
              ? [{ key: `${entry.name}\0${project.name}`, path: path.join(directory, project.name, entry.name) }]
              : [],
          ),
        ),
        Effect.orElseSucceed(() => []),
      ),
    { concurrency: 8 },
  )
  // Never starts the daemon. A running command keeps its file; a finished one whose file expired is forgotten below.
  const processes = new Map(
    (yield* pty.listPipes().pipe(Effect.orElseSucceed(() => []))).map((process) => [process.outputPath, process]),
  )
  // Output filenames begin with big-endian hex creation timestamps, so sorting by key visits the oldest files first
  // while `after` rotates across sweeps so recently-updated old IDs never starve newer expired files.
  const limit = Math.max(1, options?.limit ?? CLEANUP_LIMIT)
  const candidates = files
    .flat()
    .filter((file) => processes.get(file.path)?.lifecycle.status !== "running")
    .toSorted((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0))
  const after = options?.after
  const start =
    after !== undefined && candidates.length > limit
      ? Math.max(0, candidates.findIndex((file) => file.key > after))
      : 0
  const batch =
    candidates.length <= limit
      ? candidates
      : [
          ...candidates.slice(start, start + limit),
          ...candidates.slice(0, Math.max(0, start + limit - candidates.length)),
        ]
  yield* FileRetention.cleanup(
    fs,
    batch.map((file) => file.path),
    RETENTION,
  )
  const cutoff = Date.now() - Duration.toMillis(RETENTION)
  yield* Effect.forEach(
    processes.values(),
    (process) =>
      Effect.gen(function* () {
        if (process.lifecycle.status === "running") return
        const stale = (process.exitedAt ?? process.startedAt) < cutoff
        if (!stale && (yield* fs.exists(process.outputPath).pipe(Effect.orElseSucceed(() => true)))) return
        yield* pty.terminatePipe(process.id).pipe(Effect.ignore)
      }),
    { concurrency: 8, discard: true },
  )
  return candidates.length > limit ? batch.at(-1)?.key : undefined
})

const cleanupNode = makeGlobalNode({
  name: "shell-output-cleanup",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      // Runtimes without a local execution plane (such as workerd) have no host output directory and must not hold an
      // idle periodic timer open.
      const host = yield* EnvironmentHost.Service
      if (!host.available) return
      let after: string | undefined
      // Defer the initial sweep so large output archives never compete with server startup and Location recovery.
      yield* Effect.sleep(CLEANUP_DELAY).pipe(
        Effect.andThen(
          Effect.gen(function* () {
            after = yield* cleanup({ after })
          }).pipe(Effect.repeat(Schedule.spaced(Duration.hours(1)))),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
    }),
  ),
  deps: [EnvironmentHost.node, FSUtil.node, Global.node, PersistentPty.node],
})

interface Runs<E, Extra = {}> {
  readonly get: (id: Shell.ID) => Run | undefined
  readonly list: () => Run[]
  readonly create: (input: RunCreateInput & Extra) => Effect.Effect<Info, E>
  readonly timeout: (run: Run, duration: number) => Effect.Effect<void>
  readonly stop: (run: Run, reason: StopReason) => Effect.Effect<void>
  readonly remove: (id: Shell.ID) => Effect.Effect<void>
  readonly release: (id: Shell.ID) => Effect.Effect<void, NotFoundError>
}

interface DaemonRuns extends Runs<PersistentPty.UnavailableError | PersistentPty.RequestError> {
  /** Waits for the initial recovery wave and this Location's adoption; background retries may adopt later. */
  readonly recovered: Effect.Effect<void>
  /** Waits for the full recovery wave (including bounded background retries) and this Location's adoption. */
  readonly settled: Effect.Effect<void>
  readonly isRecovering: () => boolean
}

export interface DaemonInterface {
  /**
   * Registers a Location's daemon command pool without blocking on recovery, starting the shared server-wide pipe
   * recovery fiber on first use. Creating a command fails with `UnavailableError` only when the daemon could not be
   * reached or started: spawning instead is safe.
   */
  readonly at: (location: Location.Interface) => Effect.Effect<DaemonRuns>
  /** Runs `effect` until it ends or the server stops, outliving the caller's Location (e.g. a job's completion notice). */
  readonly watch: (effect: Effect.Effect<void, unknown>) => Effect.Effect<void>
  readonly handoffPrepared: () => boolean
}

/** The process daemon's shell commands, owned by the server and grouped by Location. */
export class Daemon extends Context.Service<Daemon, DaemonInterface>()("@opencode/Shell/Daemon") {}

// Unified process lifecycle (timeout, stop escalation, exit, retention eviction, removal) shared by
// persistent daemon runs and Location-scoped spawned runs.
const makeRunPool = <E, Extra = {}>(options: {
  readonly location: Location.Interface
  readonly bus: Bus.Interface
  readonly fork: (effect: Effect.Effect<void>) => Effect.Effect<Fiber.Fiber<void>>
  readonly persistent: boolean
  readonly lost: string
  readonly stopGrace?: Duration.Input
  readonly start: (input: RunCreateInput & Extra & { readonly metadata: Stored }) => Effect.Effect<CommandProcess, E>
}) => {
  const runs = new Map<Shell.ID, Run>()
  const exitOrder: Shell.ID[] = []
  const publishOptions = options.persistent
    ? {
        location: Location.Ref.make({
          directory: options.location.directory,
          workspaceID: options.location.workspaceID,
        }),
      }
    : undefined

  const persisted = (run: Pick<Run, "info" | "toolCall" | "timeoutDeadline" | "stopReason" | "retain">): Stored => ({
    id: run.info.id,
    command: run.info.command,
    shell: run.info.shell,
    location: {
      directory: options.location.directory,
      ...(options.location.workspaceID !== undefined ? { workspaceID: options.location.workspaceID } : {}),
    },
    metadata: run.info.metadata,
    toolCall: run.toolCall,
    timeoutDeadline: run.timeoutDeadline,
    stopReason: run.stopReason,
    ...(run.retain === true ? { retain: true } : {}),
  })

  const store = (run: Run) =>
    run.process
      .store?.(persisted(run))
      .pipe(
        Effect.catch((error) =>
          Effect.logWarning("failed to update shell command metadata", { id: run.info.id, error: error.message }),
        ),
      ) ?? Effect.void

  // Eviction keeps the output file, since the model may still read the path it was given; the age sweep deletes it
  // later. Only an explicit remove deletes it now.
  const forget = Effect.fnUntraced(function* (id: Shell.ID, removeFile = false) {
    const run = runs.get(id)
    const index = exitOrder.indexOf(id)
    if (index !== -1) exitOrder.splice(index, 1)
    if (!run) return
    runs.delete(id)
    if (run.timeoutFiber) yield* Fiber.interrupt(run.timeoutFiber)
    if (run.stopping) yield* Fiber.interrupt(run.stopping)
    // For persistent hosts, stop waiting first so forgetting the process is not mistaken for losing it.
    if (options.persistent && run.wait) yield* Fiber.interrupt(run.wait)
    yield* run.process.remove().pipe(Effect.ignore)
    if (removeFile) yield* run.process.output.removeFile()
    yield* Deferred.fail(run.done, new NotFoundError({ id }))
    if (run.info.status === "running")
      yield* options.bus.publish(Shell.Event.Exited, { id, status: "killed" }, publishOptions)
    yield* options.bus.publish(Shell.Event.Deleted, { id }, publishOptions)
  })

  const remove = (id: Shell.ID) => forget(id, true)

  const evict = Effect.fnUntraced(function* () {
    const evictable = exitOrder.filter((id) => runs.get(id)?.retain !== true)
    if (evictable.length <= EXITED_LIMIT) return
    for (const id of evictable.slice(0, evictable.length - EXITED_LIMIT)) yield* forget(id)
  })

  // A retained shell is only evictable once released, so releasing may take it (or others) past the cap now.
  // Uninterruptible, so the daemon's saved flag always follows memory; an evicted shell has nothing left to save.
  const release = Effect.fnUntraced(function* (id: Shell.ID) {
    const run = runs.get(id)
    if (!run) return yield* new NotFoundError({ id })
    if (run.retain !== true) return
    run.retain = false
    yield* evict()
    if (runs.get(id) === run) yield* store(run)
  }, Effect.uninterruptible)

  const finish = Effect.fnUntraced(function* (
    run: Run,
    outcome: { status: "exited" | StopReason; exit?: number; signal?: string; completed: number },
  ) {
    const id = run.info.id
    if (runs.get(id) !== run) return
    run.info = produce(run.info, (draft) => {
      draft.status = outcome.status
      if (outcome.exit !== undefined) draft.exit = outcome.exit
      if (outcome.signal !== undefined) draft.signal = outcome.signal
      draft.time.completed = outcome.completed
    })
    if (run.timeoutFiber) yield* Fiber.interrupt(run.timeoutFiber)
    run.timeoutFiber = undefined
    // Resolve waiters before retention eviction so an evicted command still reports its terminal Info.
    yield* Deferred.succeed(run.done, run.info)
    yield* options.bus.publish(
      Shell.Event.Exited,
      { id, ...(outcome.exit !== undefined ? { exit: outcome.exit } : {}), status: outcome.status },
      publishOptions,
    )
    exitOrder.push(id)
    yield* evict()
  })

  // Graceful stop: SIGTERM, then SIGKILL after 3 s. Recorded and sent uninterruptibly so interrupting the caller
  // neither cancels it nor waits for the process to die.
  const stop = (run: Run, reason: StopReason) =>
    Effect.gen(function* () {
      if (run.stopReason !== undefined || run.info.status !== "running" || run.process.hasExited?.()) return
      run.stopReason = reason
      run.timeoutDeadline = undefined
      yield* store(run)
      yield* run.process.signal("SIGTERM").pipe(Effect.ignore)
      run.stopping = yield* options.fork(
        Effect.gen(function* () {
          const ended = yield* Deferred.await(run.done).pipe(
            Effect.timeoutOption(options.stopGrace ?? STOP_GRACE),
            Effect.exit,
          )
          if (Exit.isSuccess(ended) && Option.isNone(ended.value))
            yield* run.process.signal("SIGKILL").pipe(Effect.ignore)
        }),
      )
    }).pipe(Effect.uninterruptible)

  const arm = (run: Run, duration: number) =>
    options.fork(Effect.sleep(Duration.millis(duration)).pipe(Effect.andThen(stop(run, "timeout")))).pipe(
      Effect.tap((fiber) =>
        Effect.sync(() => {
          run.timeoutFiber = fiber
        }),
      ),
      Effect.asVoid,
    )

  const timeout = Effect.fnUntraced(function* (run: Run, duration: number) {
    if (run.stopReason !== undefined || run.info.status !== "running" || run.process.hasExited?.()) return
    if (run.timeoutFiber) yield* Fiber.interrupt(run.timeoutFiber)
    run.timeoutFiber = undefined
    run.timeoutDeadline = undefined
    if (duration > 0) {
      run.timeoutDeadline = Date.now() + duration
      yield* arm(run, duration)
    }
    yield* store(run)
  })

  const attach = Effect.fnUntraced(function* (run: Run, duration: number | undefined) {
    run.wait = yield* options.fork(
      run.process.wait().pipe(
        Effect.map((exit) => {
          if (exit.killed !== undefined) run.killed = exit.killed
          return {
            status: run.stopReason ?? ("exited" as const),
            ...(exit.exitCode !== undefined ? { exit: exit.exitCode } : {}),
            ...(exit.signal !== undefined ? { signal: exit.signal } : {}),
            completed: exit.exitedAt,
          }
        }),
        Effect.catch((error) => {
          if (runs.get(run.info.id) !== run) return Effect.succeed(undefined)
          return Effect.logWarning("lost a shell command's process", { id: run.info.id, error: error.message }).pipe(
            Effect.as({ status: "killed" as const, completed: Date.now() }),
            Effect.tap(() =>
              Effect.sync(() => {
                run.killed = options.lost
              }),
            ),
          )
        }),
        Effect.flatMap((outcome) => (outcome ? finish(run, outcome) : Effect.void)),
      ),
    )
    // A stop interrupted by a restart lost its grace period: kill now.
    if (run.stopReason !== undefined) {
      run.stopping = yield* options.fork(run.process.signal("SIGKILL").pipe(Effect.ignore))
      return
    }
    if (duration === undefined) return
    if (duration > 0) return yield* arm(run, duration)
    yield* stop(run, "timeout")
  })

  const create: Runs<E, Extra>["create"] = Effect.fnUntraced(function* (input) {
    const pending = {
      info: input.info,
      toolCall: input.toolCall,
      timeoutDeadline: !input.waited && input.timeout > 0 ? input.info.time.started + input.timeout : undefined,
      retain: input.retain,
      done: Deferred.makeUnsafe<Info, NotFoundError>(),
    }
    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        const created = yield* restore(
          options.start({
            ...input,
            metadata: persisted(pending),
          }),
        )
        const run: Run = {
          ...pending,
          info: produce(input.info, (draft) => {
            if (created.pid !== undefined) draft.pid = created.pid
            draft.time.started = created.startedAt
          }),
          process: created,
        }
        runs.set(run.info.id, run)
        yield* attach(run, input.timeout > 0 ? input.timeout : undefined)
        yield* options.bus.publish(Shell.Event.Created, { info: run.info }, publishOptions)
        return run.info
      }),
    )
  })

  const adopt = Effect.fnUntraced(function* (
    pipes: ReadonlyArray<PersistentPty.PipeInfo>,
    wrap: (pipe: PersistentPty.PipeInfo) => CommandProcess,
    outputDir: string,
  ) {
    const finished: Run[] = []
    for (const pipe of pipes) {
      const stored = Option.getOrUndefined(decodeStored(pipe.metadata))
      if (
        !stored ||
        stored.location.directory !== options.location.directory ||
        stored.location.workspaceID !== options.location.workspaceID ||
        path.dirname(pipe.outputPath) !== outputDir ||
        runs.has(stored.id)
      )
        continue
      const running = pipe.lifecycle.status === "running"
      const exited = pipe.lifecycle.status === "exited" ? pipe.lifecycle : undefined
      const run: Run = {
        info: {
          id: stored.id,
          status: running ? "running" : (stored.stopReason ?? (exited ? "exited" : "killed")),
          command: stored.command,
          cwd: pipe.cwd,
          shell: stored.shell,
          file: pipe.outputPath,
          ...(pipe.pid !== undefined ? { pid: pipe.pid } : {}),
          ...(exited?.exitCode !== undefined ? { exit: exited.exitCode } : {}),
          ...(exited?.signal !== undefined ? { signal: exited.signal } : {}),
          metadata: stored.metadata,
          time: { started: pipe.startedAt, ...(running ? {} : { completed: pipe.exitedAt ?? pipe.startedAt }) },
        },
        process: wrap(pipe),
        toolCall: stored.toolCall,
        timeoutDeadline: stored.timeoutDeadline,
        stopReason: stored.stopReason,
        retain: stored.retain,
        ...(pipe.lifecycle.status === "failed" && !stored.stopReason
          ? { killed: `Command was killed: ${pipe.lifecycle.message}` }
          : {}),
        done: Deferred.makeUnsafe<Info, NotFoundError>(),
      }
      runs.set(stored.id, run)
      if (running) {
        const deadline = stored.timeoutDeadline
        yield* attach(run, deadline === undefined ? undefined : Math.max(0, deadline - Date.now()))
        continue
      }
      yield* Deferred.succeed(run.done, run.info)
      finished.push(run)
    }
    // Pre-restart exited runs completed before any command created on this server, so evict them first.
    exitOrder.unshift(
      ...finished
        .toSorted((a, b) => (a.info.time.completed ?? 0) - (b.info.time.completed ?? 0))
        .map((run) => run.info.id),
    )
    yield* evict()
  })

  const teardown = Effect.gen(function* () {
    const pending = Array.from(runs.values())
    runs.clear()
    exitOrder.length = 0
    for (const run of pending) yield* Deferred.interrupt(run.done)
  })

  return {
    runs: {
      get: (id) => runs.get(id),
      list: () => Array.from(runs.values()),
      create,
      timeout,
      stop,
      remove,
      release,
    } satisfies Runs<E, Extra>,
    adopt,
    teardown,
  }
}

export const daemonNode = makeGlobalNode({
  service: Daemon,
  layer: Layer.effect(
    Daemon,
    Effect.gen(function* () {
      const pty = yield* PersistentPty.Service
      const bus = yield* Bus.Service
      const scope = yield* Effect.scope
      const context = yield* Effect.context()
      const global = yield* Global.Service
      type Flight = {
        readonly initialGate: Deferred.Deferred<void>
        readonly settledGate: Deferred.Deferred<void>
        readonly createdIDs: Set<unknown>
        readonly places: Array<(pipes: ReadonlyArray<PersistentPty.PipeInfo>) => Effect.Effect<void>>
        pipes?: ReadonlyArray<PersistentPty.PipeInfo>
      }
      const places = new Map<string, DaemonRuns>()
      let flight: Flight | undefined
      let snapshot: { readonly pipes?: ReadonlyArray<PersistentPty.PipeInfo>; readonly expiresAt: number } | undefined
      // Fibers run with the server's context in its scope, so a Location closing never interrupts them.
      const fork = (effect: Effect.Effect<void>) =>
        effect.pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.setContext(context))

      const wrapPipe = (info: PersistentPty.PipeInfo): CommandProcess => {
        let lines: number | undefined = info.lifecycle.status === "running" ? undefined : info.outputLines
        let err: string | undefined = info.lifecycle.status === "running" ? undefined : info.outputError
        return {
          pid: info.pid,
          startedAt: info.startedAt,
          output: ShellCapture.createFileStore({
            files: Environment.localFiles,
            storagePath: info.outputPath,
            retry: false,
            newlines: () => lines,
            writeError: () => err,
          }),
          store: (metadata) => pty.setPipeMetadata(info.id, metadata),
          wait: () =>
            pty.waitPipe(info.id).pipe(
              Effect.tap((exit) =>
                Effect.sync(() => {
                  lines = exit.outputLines
                  err = exit.outputError
                }),
              ),
            ),
          signal: (signal) => pty.signalPipe(info.id, signal),
          remove: () => pty.terminatePipe(info.id),
        }
      }

      const adoptAll = (current: Flight, rawPipes: ReadonlyArray<PersistentPty.PipeInfo>) =>
        Effect.gen(function* () {
          const pipes = rawPipes.filter((pipe) => !current.createdIDs.has(pipe.metadata.id))
          const now = yield* Clock.currentTimeMillis
          current.pipes = pipes
          snapshot = { pipes, expiresAt: now + Duration.toMillis(RECOVERY_SNAPSHOT_TTL) }
          if (flight === current) flight = undefined
          for (const startAdopt of current.places) yield* startAdopt(pipes)
          current.places.length = 0
          yield* Deferred.succeed(current.initialGate, undefined)
          yield* Deferred.succeed(current.settledGate, undefined)
        }).pipe(Effect.uninterruptible)

      const isTimedOut = (error: PersistentPty.UnavailableError | PersistentPty.RequestError) =>
        error.timedOut === true
      const listOnce = pty.listPipes({ timeout: RECOVERY_TIMEOUT })

      const recover = (current: Flight) =>
        Effect.gen(function* () {
          const initial = yield* Effect.result(
            listOnce.pipe(
              Effect.retry({
                times: RECOVERY_RETRIES,
                schedule: Schedule.exponential(RECOVERY_RETRY_DELAY, 3),
                while: isTimedOut,
              }),
            ),
          )
          if (Result.isSuccess(initial)) {
            yield* adoptAll(current, initial.success)
            return
          }
          const retryInBackground = isTimedOut(initial.failure)
          yield* Effect.logWarning(
            retryInBackground
              ? "failed to list shell commands to recover; retrying in background"
              : "failed to list shell commands to recover",
            { error: initial.failure.message },
          )
          yield* Deferred.succeed(current.initialGate, undefined)
          if (!retryInBackground) return
          yield* Effect.sleep(RECOVERY_BACKGROUND_DELAY)
          const later = yield* Effect.result(
            listOnce.pipe(
              Effect.retry({
                times: RECOVERY_BACKGROUND_RETRIES - 1,
                schedule: Schedule.exponential(Duration.times(RECOVERY_BACKGROUND_DELAY, 2)),
                while: isTimedOut,
              }),
            ),
          )
          if (Result.isSuccess(later)) {
            yield* adoptAll(current, later.success)
            return
          }
          yield* Effect.logWarning("failed to recover shell commands after background retries", {
            error: later.failure.message,
          })
        }).pipe(
          Effect.ensuring(
            Effect.gen(function* () {
              if (current.pipes === undefined) {
                const now = yield* Clock.currentTimeMillis
                snapshot = { expiresAt: now + Duration.toMillis(RECOVERY_SNAPSHOT_TTL) }
              }
              if (flight === current) flight = undefined
              current.createdIDs.clear()
              current.places.length = 0
              yield* Deferred.succeed(current.initialGate, undefined)
              yield* Deferred.succeed(current.settledGate, undefined)
            }),
          ),
        )

      const at = Effect.fnUntraced(function* (location: Location.Interface) {
        const key = `${location.directory}\0${location.workspaceID ?? ""}`
        const existing = places.get(key)
        if (existing) return existing
        const outputDir = path.join(global.data, DIRECTORY, location.project.id)
        const adopted = Deferred.makeUnsafe<void>()
        const placed = makeRunPool({
          location,
          bus,
          fork,
          persistent: true,
          lost: "Command was killed: the process daemon stopped",
          start: (input) => {
            if (flight) flight.createdIDs.add(input.info.id)
            return pty
              .createPipe({
                program: input.info.shell,
                args: input.args,
                cwd: input.info.cwd,
                env: input.env,
                groupID: location.project.id,
                outputPath: input.outputPath,
                metadata: input.metadata,
              })
              .pipe(Effect.map(wrapPipe))
          },
        })
        const startAdopt = (pipes: ReadonlyArray<PersistentPty.PipeInfo>) =>
          fork(
            placed.adopt(pipes, wrapPipe, outputDir).pipe(
              Effect.ensuring(Deferred.succeed(adopted, undefined)),
              Effect.uninterruptible,
            ),
          ).pipe(Effect.asVoid)
        const now = yield* Clock.currentTimeMillis
        if (snapshot && now < snapshot.expiresAt) {
          if (!snapshot.pipes) {
            const runs: DaemonRuns = {
              ...placed.runs,
              recovered: Effect.void,
              settled: Effect.void,
              isRecovering: () => false,
            }
            places.set(key, runs)
            return runs
          }
          const awaitAdopted = Deferred.await(adopted)
          const runs: DaemonRuns = {
            ...placed.runs,
            recovered: awaitAdopted,
            settled: awaitAdopted,
            isRecovering: () => !Deferred.isDoneUnsafe(adopted),
          }
          places.set(key, runs)
          yield* startAdopt(snapshot.pipes)
          return runs
        }
        snapshot = undefined
        let active = flight
        let startFlight = false
        if (!active) {
          active = {
            initialGate: Deferred.makeUnsafe<void>(),
            settledGate: Deferred.makeUnsafe<void>(),
            createdIDs: new Set(),
            places: [],
          }
          flight = active
          startFlight = true
        }
        const current = active
        const awaitWave = (gate: Deferred.Deferred<void>) =>
          Effect.gen(function* () {
            if (Deferred.isDoneUnsafe(adopted)) return
            yield* Deferred.await(gate)
            if (current.pipes !== undefined) yield* Deferred.await(adopted)
          })
        const runs: DaemonRuns = {
          ...placed.runs,
          recovered: awaitWave(current.initialGate),
          settled: awaitWave(current.settledGate),
          isRecovering: () => !Deferred.isDoneUnsafe(adopted) && (flight === current || current.pipes !== undefined),
        }
        current.places.push(startAdopt)
        places.set(key, runs)
        if (startFlight) yield* fork(recover(current))
        return runs
      }, Effect.uninterruptible)

      return Daemon.of({
        at,
        watch: (effect) =>
          fork(effect.pipe(Effect.catch((error) => Effect.logError("shell watcher failed", { error })))).pipe(
            Effect.asVoid,
          ),
        handoffPrepared: pty.handoffPrepared,
      })
    }),
  ),
  deps: [Bus.node, Global.node, PersistentPty.node],
})

const layer = () =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const location = yield* Location.Service
      const global = yield* Global.Service
      const fs = yield* FSUtil.Service
      const shell = yield* ShellSelect.Service
      const environment = yield* Environment.Service
      const currentWorkingDirectory = yield* Environment.workingDirectoryResolver
      const hooks = yield* PluginHooks.Service
      const environments = yield* SessionEnvironment.Service
      const config = yield* Config.Service
      const envSecrets = yield* EnvSecret.Service
      const flags = yield* Flag.Service
      const daemon = yield* Daemon
      // Command fibers belong to the Location: closing it interrupts them, which releases (kills) their processes.
      const runFork = yield* FiberSet.makeRuntime()
      const outputDir = path.join(global.data, DIRECTORY, location.project.id)
      // Starts single-flight daemon recovery in the background without blocking Location construction; readers await it.
      const daemonRuns = environment.local && PersistentPty.available ? yield* daemon.at(location) : undefined

      // Sweep expired remote output files on spawn, at most hourly per target directory.
      const sweptRemoteDirs = new Map<string, number>()
      const scheduleRemoteSweep = (target: Environment.Interface, storagePath: string) => {
        const dir = target.path.dirname(storagePath)
        const key = `${target.id}\0${dir}`
        const now = Date.now()
        if (now - (sweptRemoteDirs.get(key) ?? -Infinity) < Duration.toMillis(Duration.hours(1))) return
        sweptRemoteDirs.set(key, now)
        const keep = new Set([
          target.path.basename(storagePath),
          ...spawned.runs.list().map((run) => `${run.info.id}.out`),
        ])
        runFork(ShellCapture.sweepRemoteOutputDir(target, dir, keep, RETENTION))
      }

      const stopGrace = yield* StopGrace
      const spawned = makeRunPool<AppProcess.AppProcessError, { readonly target: Environment.Interface }>({
        location,
        bus,
        fork: (effect) => Effect.sync(() => runFork(effect)),
        persistent: false,
        lost: "Command was killed",
        stopGrace,
        start: (input) => spawnProcess(runFork, input, scheduleRemoteSweep),
      })
      yield* Effect.addFinalizer(() => spawned.teardown)

      const locateRun = Effect.fnUntraced(function* (
        id: Shell.ID,
      ): Effect.fn.Return<
        { run: Run; pool: Pick<Runs<never>, "timeout" | "stop" | "remove" | "release"> },
        NotFoundError
      > {
        const local = spawned.runs.get(id)
        if (local) return { run: local, pool: spawned.runs }
        if (daemonRuns) {
          const current = daemonRuns.get(id)
          if (current) return { run: current, pool: daemonRuns }
          yield* daemonRuns.recovered
          const hosted = daemonRuns.get(id)
          if (hosted) return { run: hosted, pool: daemonRuns }
        }
        return yield* new NotFoundError({ id })
      })

      const withRun = <A, E>(
        id: Shell.ID,
        use: (run: Run, pool: Pick<Runs<never>, "timeout" | "stop" | "remove" | "release">) => Effect.Effect<A, E>,
      ) =>
        Effect.gen(function* () {
          const found = yield* locateRun(id)
          yield* annotate(found.run.info)
          return yield* use(found.run, found.pool)
        })

      const get = Effect.fn("Shell.get")((id: Shell.ID) => withRun(id, (run) => Effect.succeed(run.info)))

      const wait = Effect.fn("Shell.wait")((id: Shell.ID) =>
        withRun(id, (run) => Deferred.await(run.done).pipe(Effect.tap(annotate))),
      )

      const output = Effect.fnUntraced(function* (id: Shell.ID, input?: Shell.OutputInput) {
        const run = (yield* locateRun(id)).run
        const cursor = input?.cursor ?? 0
        const limit = input?.limit ?? 65536
        const running = run.info.status === "running"
        const known = run.process.output.knownSize?.()
        if (known !== undefined && cursor >= known) return { output: "", cursor: known, size: known, truncated: false }
        const start = Math.max(0, cursor)
        if (limit <= 0) {
          if (known !== undefined) return { output: "", cursor: start, size: known, truncated: false }
          const sliced = yield* run.process.output.slice(0, 0)
          if (sliced.unreadable) {
            const end = start >= Number.MAX_SAFE_INTEGER ? sliced.size : start
            return { output: "", cursor: end, size: end, truncated: false }
          }
          return {
            output: "",
            cursor: cursor >= sliced.size ? sliced.size : start,
            size: sliced.size,
            truncated: false,
          }
        }
        // A UTF-8 character can straddle either edge by up to three bytes.
        const offset = Math.max(0, start - 3)
        const want = start - offset + limit + 3
        const sliced = yield* run.process.output.slice(
          offset,
          known === undefined ? want : Math.min(want, known - offset),
        )
        if (sliced.unreadable) {
          const end =
            known !== undefined ? Math.min(start, known) : start >= Number.MAX_SAFE_INTEGER ? sliced.size : start
          return { output: "", cursor: end, size: end, truncated: false }
        }
        const size = sliced.size
        if (cursor >= size) return { output: "", cursor: size, size, truncated: false }
        const bytes = sliced.bytes
        const from = start - offset
        const to = Math.min(bytes.length, from + limit)
        const first = splitCharacter(bytes, from, running)?.end ?? from
        const last = splitCharacter(bytes, to, running)
        const end = last && last.start === first && last.end !== undefined ? last.end : (last?.start ?? to)
        const nextCursor = offset + Math.max(first, end)
        if (!(yield* flags.enabled("env_secrets"))) {
          return {
            output: bytes.toString("utf8", first, end),
            cursor: nextCursor,
            size,
            truncated: false,
          }
        }
        const redactor = yield* envSecrets.redactor(location.project.id)
        if (!redactor.active) {
          return {
            output: bytes.toString("utf8", first, end),
            cursor: nextCursor,
            size,
            truncated: false,
          }
        }
        // Hold back trailing bytes up to the longest secret needle while the process is still writing so a
        // half-flushed secret at EOF cannot be returned unredacted before the remaining bytes arrive.
        const overlap = redactor.maxNeedleLength
        const safeByteLimit = running ? Math.max(start, size - overlap) : size
        const safeEnd = Math.min(end, Math.max(first, safeByteLimit - offset))
        const safeCursor = offset + Math.max(first, safeEnd)
        const body = bytes.toString("utf8", first, safeEnd)
        if (body.length === 0) {
          return {
            output: "",
            cursor: start,
            size,
            truncated: false,
          }
        }
        const absStart = offset + first
        const absEnd = offset + safeEnd
        const prefixStart = Math.max(0, absStart - overlap)
        const suffixEnd = Math.min(size, absEnd + overlap)
        const [prefixBytes, suffixBytes] = yield* Effect.all([
          run.process.output.read(prefixStart, absStart - prefixStart),
          run.process.output.read(absEnd, suffixEnd - absEnd),
        ])
        return {
          output: redactor.window(prefixBytes.toString("utf8"), body, suffixBytes.toString("utf8"), {
            emitLeading: false,
          }),
          cursor: safeCursor,
          size,
          truncated: false,
        }
      })

      const result = Effect.fn("Shell.result")(function* (
        started: Shell.Info,
        options?: { readonly wait?: Duration.Input },
      ) {
        yield* annotate(started)
        const info = yield* (
          options?.wait === undefined
            ? wait(started.id)
            : Effect.timeoutOrElse(wait(started.id), {
                duration: options.wait,
                orElse: () => get(started.id),
              })
        ).pipe(
          Effect.catchTag("Shell.NotFoundError", () =>
            Effect.succeed({ ...started, status: "killed" as const, time: { ...started.time, completed: Date.now() } }),
          ),
        )
        yield* annotate(info)
        const capture = yield* Effect.gen(function* () {
          const limits = Config.latest(yield* config.entries(), "tool_output")
          const maxLines = limits?.max_lines ?? ToolOutput.MAX_LINES
          const maxBytes = Math.min(limits?.max_bytes ?? ToolOutput.MAX_BYTES, ShellCapture.MAX_RESULT_BYTES)
          const run = (yield* locateRun(info.id)).run
          const store = run.process.output
          const written = yield* store.size()
          // Output within the byte limit is read once; longer output only at its two ends.
          const all = written <= maxBytes + 3 ? yield* store.read(0, written) : undefined
          // A running command can stop mid-character; the rest of it is still to come, so leave it out.
          const running = run.info.status === "running"
          const size = running
            ? yield* Effect.gen(function* () {
                const ending = all ?? (yield* store.read(Math.max(0, written - 4), Math.min(written, 4)))
                return written - ending.length + (splitCharacter(ending, ending.length, true)?.start ?? ending.length)
              })
            : written
          const whole = all && size <= maxBytes ? all.subarray(0, size) : undefined
          const redactor = (yield* flags.enabled("env_secrets"))
            ? yield* envSecrets.redactor(location.project.id)
            : undefined
          const formatStoppedEarly = () => {
            const outputError = store.error()
            return outputError ? `\n\n[output file ${info.file} stopped early: ${outputError}]` : ""
          }
          const killed = run.killed ? { killed: run.killed } : {}
          if (whole && newlinesIn(whole) + (whole.at(-1) === 10 || whole.length === 0 ? 0 : 1) <= maxLines) {
            const stoppedEarly = formatStoppedEarly()
            const rawText = whole.toString("utf8")
            const text = redactor?.active ? redactor.text(rawText) : rawText
            // One blank line before the notice, whether or not the output ended with a newline.
            const shown = stoppedEarly && text.endsWith("\n") ? text.slice(0, -1) : text
            return { output: shown ? `${shown}${stoppedEarly}` : stoppedEarly.trimStart(), truncated: false, ...killed }
          }
          const newlines = store.newlines() ?? (whole ? newlinesIn(whole) : yield* countNewlines(store, size))
          // Each end is read with up to 3 bytes more, to cut on whole characters and see the line breaks next to the cut.
          const tailFrom = Math.max(0, size - Math.floor(maxBytes / 2) - 3)
          const endsRead = whole
            ? [whole, whole.subarray(tailFrom)]
            : yield* Effect.all(
                [store.read(0, Math.min(size, Math.ceil(maxBytes / 2) + 3)), store.read(tailFrom, size - tailFrom)],
                { concurrency: "unbounded" },
              )
          const head = endsRead[0]!
          const tail = endsRead[1]!
          const stoppedEarly = formatStoppedEarly()
          const ends = keepEnds(head, tail, tailFrom, size, maxBytes, maxLines)
          const total =
            newlines === undefined || (size > 0 && tail.length === 0)
              ? undefined
              : newlines + (tail.at(-1) === 10 ? 0 : 1)
          let startText = ends.start.toString("utf8")
          let endText = ends.end.toString("utf8")
          if (redactor?.active) {
            const overlap = redactor.maxNeedleLength
            const startSuffixLen = Math.min(size - ends.start.length, overlap)
            const endAbsStart = size - ends.end.length
            const endPrefixStart = Math.max(0, endAbsStart - overlap)
            const [startSuffix, endPrefix] = yield* Effect.all(
              [
                startSuffixLen > 0 ? store.read(ends.start.length, startSuffixLen) : Effect.succeed(Buffer.alloc(0)),
                endAbsStart > endPrefixStart
                  ? store.read(endPrefixStart, endAbsStart - endPrefixStart)
                  : Effect.succeed(Buffer.alloc(0)),
              ],
              { concurrency: "unbounded" },
            )
            startText = redactor.window("", startText, startSuffix.toString("utf8"), { emitLeading: true })
            endText = redactor.window(endPrefix.toString("utf8"), endText, "", { emitLeading: true })
          }
          return {
            output:
              [startText, cutNote(ends, total, info.file), endText]
                .filter((part) => part !== "")
                .map((part) => part.replace(/\r?\n$/, ""))
                .join("\n\n") + stoppedEarly,
            truncated: true,
            ...killed,
          }
        }).pipe(Effect.catchTag("Shell.NotFoundError", () => Effect.succeed(undefined)))
        return { info, capture }
      })

      const create = Effect.fn("Shell.create")(function* <E = never, R = never>(
        input: CreateInput,
        before?: (input: ShellCreateBefore) => Effect.Effect<void, E, R>,
      ) {
        const sessionID = input.metadata?.sessionID
        const workingDirectory = yield* currentWorkingDirectory
        const target = input.environment ?? workingDirectory.environment
        const baseEnv = target.local
          ? ((Schema.is(SessionSchema.ID)(sessionID) ? yield* environments.get(sessionID) : undefined) ?? process.env)
          : undefined
        const cwdBase = workingDirectory.environment.id === target.id ? workingDirectory.absolute : location.directory
        const invocation: ShellCreateBefore = {
          command: input.command,
          cwd: input.cwd ?? cwdBase,
          timeout: input.timeout ?? 0,
          shell: target.shell ?? input.shell ?? (yield* shell.resolve({ priority: "config" })),
          env: { ...baseEnv, TERM: "xterm-256color", OPENCODE_TERMINAL: "1" },
        }
        yield* hooks.trigger("shell", "create.before", invocation)
        if (before) yield* before(invocation)
        if (target.local) invocation.cwd = path.resolve(cwdBase, invocation.cwd)

        const id = Shell.ID.ascending()
        const args = ShellSelect.args(invocation.shell, invocation.command)
        const storagePath = target.local
          ? path.join(outputDir, `${id}.out`)
          : yield* ShellCapture.remoteStoragePath(target, invocation.cwd, location.project.id, id)
        // Created per command on local hosts: the directory can be removed while the Location stays open.
        if (target.local) {
          yield* fs
            .ensureDir(outputDir)
            .pipe(Effect.mapError((cause) => new AppProcess.AppProcessError({ command: invocation.command, cause })))
          if (process.platform !== "win32") yield* fs.chmod(outputDir, 0o700).pipe(Effect.ignore)
        }

        // Prefix output paths outside the Location's or session's current environment so `read` resolves them on the
        // environment that actually holds the file.
        const file =
          target.id !== environment.id || target.id !== workingDirectory.environment.id
            ? EnvironmentPath.format(target.id, storagePath)
            : storagePath

        const info: Info = {
          id,
          status: "running",
          command: invocation.command,
          cwd: invocation.cwd,
          shell: invocation.shell,
          file,
          metadata: input.metadata ?? {},
          time: { started: Date.now() },
        }
        yield* annotate(info)

        const baseInput: RunCreateInput = {
          info,
          args,
          env: Object.fromEntries(
            Object.entries(invocation.env).filter((entry): entry is [string, string] => entry[1] !== undefined),
          ),
          timeout: invocation.timeout,
          toolCall: input.toolCall,
          waited: input.waited === true,
          retain: input.retain,
          outputPath: storagePath,
        }

        if (daemonRuns && target.local) {
          return yield* daemonRuns.create(baseInput).pipe(
            Effect.catchTags({
              "PersistentPty.UnavailableError": (error) =>
                Effect.logWarning("process daemon unavailable; spawning shell command instead", {
                  error: error.message,
                }).pipe(Effect.andThen(spawned.runs.create({ ...baseInput, target }))),
              // The daemon may have run it: never run it again here.
              "PersistentPty.RequestError": (cause) =>
                Effect.fail(new AppProcess.AppProcessError({ command: invocation.command, cause })),
            }),
          )
        }

        return yield* spawned.runs.create({ ...baseInput, target })
      })

      return Service.of({
        create,
        list: Effect.fn("Shell.list")(function* () {
          if (daemonRuns) yield* daemonRuns.recovered
          return [...spawned.runs.list(), ...(daemonRuns?.list() ?? [])]
            .filter((run) => run.info.status === "running")
            .map((run) => run.info)
        }),
        get,
        wait,
        result,
        timeout: Effect.fn("Shell.timeout")((id: Shell.ID, duration: number) =>
          withRun(id, (run, pool) => pool.timeout(run, duration).pipe(Effect.as(run.info))),
        ),
        stop: Effect.fn("Shell.stop")((id: Shell.ID, reason: StopReason) =>
          withRun(id, (run, pool) => pool.stop(run, reason).pipe(Effect.as(run.info))),
        ),
        byToolCall: Effect.fn("Shell.byToolCall")(function* (call: ToolCall) {
          if (!daemonRuns) return undefined
          yield* daemonRuns.recovered
          return daemonRuns
            .list()
            .find(
              (run) =>
                run.toolCall?.sessionID === call.sessionID &&
                run.toolCall.assistantMessageID === call.assistantMessageID &&
                run.toolCall.callID === call.callID,
            )?.info
        }),
        output,
        remove: Effect.fn("Shell.remove")((id: Shell.ID) => withRun(id, (_run, pool) => pool.remove(id))),
        release: Effect.fn("Shell.release")((id: Shell.ID) => withRun(id, (_run, pool) => pool.release(id))),
        awaitRecovery: daemonRuns ? daemonRuns.settled : Effect.void,
        watch: daemon.watch,
        handoffPrepared: (id) =>
          daemon.handoffPrepared() &&
          daemonRuns !== undefined &&
          spawned.runs.get(id) === undefined &&
          (daemonRuns.isRecovering() || daemonRuns.get(id) !== undefined),
      })
    }),
  )

type StartedCommand = {
  readonly pid: number
  readonly output: ShellCapture.OutputStore
  readonly exit: Effect.Effect<{ readonly exitCode?: number; readonly signal?: string }, PlatformError.PlatformError>
  readonly afterExit?: Effect.Effect<void>
  readonly kill: (options?: ChildProcess.KillOptions) => Effect.Effect<void, unknown>
  readonly onRemove?: Effect.Effect<void>
}

// Holds the spawn scope open inside the Location's FiberSet until the process exits or is removed.
const manageCommandProcess = (
  runFork: <A, E>(effect: Effect.Effect<A, E>) => Fiber.Fiber<A, E>,
  startedAt: number,
  start: (hasExited: () => boolean) => Effect.Effect<StartedCommand, AppProcess.AppProcessError, Scope.Scope>,
) =>
  Effect.uninterruptibleMask((restore) =>
    Effect.gen(function* () {
      const ready = Deferred.makeUnsafe<CommandProcess, AppProcess.AppProcessError>()
      const release = Deferred.makeUnsafe<void>()
      let exited = false
      const hasExited = () => exited
      const manager = runFork(
        Effect.scoped(
          Effect.gen(function* () {
            const proc = yield* start(hasExited)
            yield* Deferred.succeed(ready, {
              pid: proc.pid,
              startedAt,
              output: proc.output,
              hasExited,
              wait: () =>
                Effect.gen(function* () {
                  const outcome = yield* proc.exit.pipe(
                    Effect.map((res) => ({ ...res, killed: undefined })),
                    Effect.catch((error) => {
                      const cause = error.cause
                      const signal = cause instanceof CrossSpawnSpawner.KilledBySignal ? cause.signal : undefined
                      const killed =
                        signal === undefined ? (cause instanceof Error ? cause.message : String(cause)) : undefined
                      return Effect.succeed({ exitCode: undefined, signal, killed })
                    }),
                  )
                  exited = true
                  const exitedAt = Date.now()
                  if (proc.afterExit) yield* proc.afterExit
                  yield* Deferred.succeed(release, undefined)
                  return { ...outcome, exitedAt }
                }),
              signal: (signal) =>
                Effect.sync(() => void runFork(proc.kill({ killSignal: signal }).pipe(Effect.ignore))),
              remove: () =>
                Effect.gen(function* () {
                  if (proc.onRemove) yield* proc.onRemove
                  if (!exited) runFork(proc.kill({ forceKillAfter: STOP_GRACE }).pipe(Effect.ignore))
                  yield* Deferred.succeed(release, undefined)
                }),
            })
            yield* Deferred.await(release)
          }),
        ),
      )
      manager.addObserver((exit) => {
        if (Exit.isFailure(exit)) Deferred.doneUnsafe(ready, Exit.failCause(exit.cause))
      })
      return yield* restore(Deferred.await(ready)).pipe(Effect.onInterrupt(() => Fiber.interrupt(manager)))
    }),
  )

// Spawns a command on its Environment: a remote target writes the output file itself, while a local, non-daemon spawn
// streams into host disk.
const spawnProcess = (
  runFork: <A, E>(effect: Effect.Effect<A, E>) => Fiber.Fiber<A, E>,
  input: RunCreateInput & { readonly target: Environment.Interface },
  onRemoteOutput: (target: Environment.Interface, storagePath: string) => void,
) => {
  const asProcessError = (cause: unknown) => new AppProcess.AppProcessError({ command: input.info.command, cause })
  return manageCommandProcess(runFork, input.info.time.started, (hasExited) =>
    Effect.gen(function* () {
      if (input.target.local) {
        const handle = yield* input.target.spawner
          .spawn(
            ChildProcess.make(input.info.shell, input.args, {
              cwd: input.info.cwd,
              env: input.env,
              // Local invocations already include the base host/session env (with hook removals applied).
              extendEnv: false,
              stdin: "ignore",
              detached: process.platform !== "win32",
              forceKillAfter: STOP_GRACE,
            }),
          )
          .pipe(Effect.mapError(asProcessError))

        const capture = yield* ShellCapture.createLocalCapture(input.outputPath)
        const outputDone = Latch.makeUnsafe()
        const pumpFiber = yield* handle.all.pipe(
          Stream.runForEach((chunk: Uint8Array) => capture.write(chunk)),
          Effect.catch(() => Effect.void),
          Effect.ensuring(capture.dispose().pipe(Effect.andThen(outputDone.open))),
          Effect.forkScoped({ startImmediately: true }),
        )

        return {
          pid: handle.pid,
          output: capture,
          // Report terminal status only once captured output is complete so readers never see a partial file.
          afterExit: outputDone.await,
          exit: Effect.map(handle.exitCode, (exitCode) => ({ exitCode })),
          kill: handle.kill,
          onRemove: Fiber.interrupt(pumpFiber),
        }
      }

      const fileBacked = yield* input.target
        .spawnToFile({
          command: input.info.shell,
          args: input.args,
          cwd: input.info.cwd,
          env: input.env,
          outputFile: input.outputPath,
          forceKillAfter: STOP_GRACE,
        })
        .pipe(Effect.mapError(asProcessError))
      onRemoteOutput(input.target, input.outputPath)

      let finalBytes: number | undefined
      let finalLines: number | undefined
      let finalError: string | undefined
      return {
        pid: fileBacked.pid,
        output: ShellCapture.createFileStore({
          files: input.target.files,
          storagePath: input.outputPath,
          retry: true,
          knownSize: () => finalBytes,
          hasExited,
          newlines: () => finalLines,
          writeError: () => finalError,
        }),
        exit: fileBacked.exit.pipe(
          Effect.map((exit) => {
            finalBytes = exit.bytes
            finalLines = exit.lines
            finalError = exit.outputError
            return { exitCode: exit.code ?? undefined, signal: exit.signal }
          }),
        ),
        kill: fileBacked.kill,
      }
    }),
  )
}

const countNewlines = Effect.fnUntraced(function* (store: ShellCapture.OutputStore, size: number) {
  if (size === 0) return 0
  if (size > COUNT_NEWLINES_LIMIT) return undefined
  let count = 0
  for (let offset = 0; offset < size; offset += 256 * 1024) {
    const chunk = yield* store.read(offset, Math.min(256 * 1024, size - offset))
    if (chunk.length === 0) return undefined
    for (let index = chunk.indexOf(10); index !== -1; index = chunk.indexOf(10, index + 1)) count++
  }
  return count
})

// Find a character crossing this byte offset. A valid prefix at a live EOF has no end yet.
function splitCharacter(bytes: Buffer, cut: number, running: boolean) {
  for (let start = cut - 1; start >= Math.max(0, cut - 3); start--) {
    const lead = bytes[start]
    if ((lead & 0xc0) === 0x80) continue
    if (lead < 0xc2 || lead > 0xf4) return
    const end = start + (lead < 0xe0 ? 2 : lead < 0xf0 ? 3 : 4)
    if (end <= cut) return
    const char = bytes.subarray(start, end)
    if (end <= bytes.length) return isUtf8(char) ? { start, end } : undefined
    if (running && new TextDecoder().decode(char, { stream: true }) === "") return { start, end: undefined }
    return
  }
}

// Spans carry only the command text, truncated; never env, stdin or output. Shells outlive the turn that started
// them, so the session comes from the shell's own metadata rather than the caller's span annotations.
function annotate(info: Info) {
  const sessionID = info.metadata.sessionID
  const command =
    info.command.length <= SPAN_COMMAND_LIMIT
      ? info.command.toWellFormed()
      : `${info.command.slice(0, SPAN_COMMAND_LIMIT).toWellFormed()}…`
  return Effect.annotateCurrentSpan({
    "opencode.shell.id": info.id,
    "opencode.shell.command": command,
    ...(typeof sessionID === "string" ? { "session.id": sessionID } : {}),
    ...(info.metadata.background === true ? { "opencode.shell.background": true } : {}),
    ...(info.status === "running" ? {} : { "opencode.shell.status": info.status }),
    ...(info.exit === undefined ? {} : { "process.exit.code": info.exit }),
  })
}

function formatSize(bytes: number) {
  const kb = bytes / 1024
  if (kb < 1) return bytes === 1 ? "1 byte" : `${bytes} bytes`
  return kb > 1024 ? `${(kb / 1024).toFixed(1)} MB` : `${Math.round(kb)} KB`
}

// The start and end of an output too long for the limits, each up to half of both. `head` holds its first bytes and
// `tail` its last ones from `tailFrom`.
function keepEnds(head: Buffer, tail: Buffer, tailFrom: number, size: number, maxBytes: number, maxLines: number) {
  const headSize = Math.min(size, Math.ceil(maxBytes / 2))
  const tailStart = Math.max(0, size - Math.floor(maxBytes / 2))
  const start = head.subarray(0, startEnd(head, headSize, Math.ceil(maxLines / 2), headSize === size, tailStart))
  const from = endStart(tail, tailStart - tailFrom, Math.floor(maxLines / 2))
  const end = tail.subarray(from)
  // Whether the end starts inside a line, part of which was cut.
  const endCutsLine = end.length > 0 && tailFrom + from > 0 && tail[from - 1] !== 10
  return { start, end, endCutsLine, cut: Math.max(0, size - start.length - end.length) }
}

// "[lines 1001-2000 of 3000 cut (10 KB); …]", "part of …" when a cut falls inside a line, or only the size when the
// line count is unknown.
function cutNote(ends: ReturnType<typeof keepEnds>, total: number | undefined, file: string) {
  const size = formatSize(ends.cut)
  if (total === undefined) return `[${size} cut; full output saved to ${file}]`
  const first = newlinesIn(ends.start) + 1
  const endLines = newlinesIn(ends.end) + (ends.end.length > 0 && ends.end.at(-1) !== 10 ? 1 : 0)
  const last = total - endLines + (ends.endCutsLine ? 1 : 0)
  const partly = (ends.start.length > 0 && ends.start.at(-1) !== 10) || ends.endCutsLine
  const range = first === last ? `line ${first}` : `lines ${first}-${last}`
  return `[${partly ? "part of " : ""}${range} of ${total} cut (${size}); full output saved to ${file}]`
}

// Where the kept start of an output ends: after its first `count` lines, within `limit` bytes of `bytes`. A longer start
// ends after a line break, or a whole character when that would drop more than half of it. `tailStart` is where the
// kept end can start, so a line break just past the limit can join the start without overlapping it.
function startEnd(bytes: Buffer, limit: number, count: number, whole: boolean, tailStart: number) {
  const bound = Math.min(limit, bytes.length)
  if (bound <= 0) return 0
  let end = 0
  for (let line = 0; line < count; line++) {
    const next = bytes.indexOf(10, end)
    if (next === -1 || next >= bound) {
      if (whole) return bound
      if (bytes[bound] === 10 && bound + 1 < tailStart) return bound + 1
      const lineEnd = bytes.lastIndexOf(10, bound - 1) + 1
      if (lineEnd > bound / 2) return lineEnd
      if (bytes[bound - 1] === 13 && bytes[bound] === 10) return bound - 1
      return splitCharacter(bytes, bound, false)?.start ?? bound
    }
    end = next + 1
  }
  return end
}

// Where the kept end of an output starts, at `from` or later in `bytes`: before its last `count` lines. A longer end
// starts after a line break, or a whole character when that would drop more than half of it.
function endStart(bytes: Buffer, from: number, count: number) {
  const minFrom = Math.min(Math.max(0, from), bytes.length)
  if (count === 0 || minFrom >= bytes.length) return bytes.length
  let start = bytes.length - (bytes.at(-1) === 10 ? 1 : 0)
  for (let line = 0; line < count; line++) {
    const previous = start > 0 ? bytes.lastIndexOf(10, start - 1) : -1
    if (previous < minFrom - 1) {
      if (minFrom === 0 || bytes[minFrom - 1] === 10) return minFrom
      const lineStart = bytes.indexOf(10, minFrom) + 1
      if (lineStart > 0 && lineStart < bytes.length && lineStart - minFrom < (bytes.length - minFrom) / 2)
        return lineStart
      return splitCharacter(bytes, minFrom, false)?.end ?? minFrom
    }
    start = previous
  }
  return start + 1
}

function newlinesIn(bytes: Buffer) {
  let count = 0
  for (let index = bytes.indexOf(10); index !== -1; index = bytes.indexOf(10, index + 1)) count++
  return count
}

export const node = makeLocationNode({
  service: Service,
  layer: layer(),
  deps: [
    Bus.node,
    Location.node,
    Global.node,
    FSUtil.node,
    ShellSelect.node,
    Environment.node,
    PluginHooks.node,
    SessionEnvironment.node,
    Config.node,
    EnvSecret.node,
    Flag.node,
    daemonNode,
    cleanupNode,
  ],
})

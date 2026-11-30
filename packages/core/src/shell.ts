export * as Shell from "./shell.js"

import path from "path"
import { isUtf8 } from "node:buffer"
import {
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
  Schema,
  Schedule,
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
import { TextBoundary } from "@opencode/util/text-boundary"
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
import { ShellCapture } from "./shell/capture.js"
import { ShellResult } from "./shell/result.js"
import { ShellSelect } from "./shell/select.js"
import { ToolOutput } from "./tool-output.js"

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Shell.NotFoundError", {
  id: Shell.ID,
}) {}

// Keep recent exited processes observable in memory, including their file-backed output.
// The process-local cap complements the time-based sweep, which also cleans files left by restarts.
const EXITED_LIMIT = 25
export const RETENTION = Duration.days(7)
export const DIRECTORY = "shell"
const SPAN_COMMAND_LIMIT = 200
const STOP_GRACE = Duration.seconds(3)
// Bounds the reads a result needs when the daemon did not report the line count, so stopping a call stays quick.
const COUNT_NEWLINES_LIMIT = 16 * 1024 * 1024
const LINE_START_SCAN_LIMIT = 1024 * 1024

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
  // with the given status and stays observable, file included, until retention evicts it. Returns at
  // once; `wait` observes the exit. Ignored once the command has ended or is already stopping.
  readonly stop: (id: Shell.ID, reason: StopReason) => Effect.Effect<Shell.Info, NotFoundError>
  // The daemon command a tool call started, while it is known here (including one taken back after a restart).
  readonly byToolCall: (call: ToolCall) => Effect.Effect<Shell.Info | undefined>
  readonly output: (id: Shell.ID, input?: Shell.OutputInput) => Effect.Effect<Shell.Output, NotFoundError>
  readonly remove: (id: Shell.ID) => Effect.Effect<void, NotFoundError>
  /** Runs `effect` until it ends or the server stops, outliving this Location (e.g. a job's completion notice). */
  readonly watch: DaemonInterface["watch"]
  /** Whether the server is handing its daemon commands over to the next one, which takes them over. */
  readonly handoffPrepared: () => boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Shell") {}

export const cleanup = Effect.fn("Shell.cleanup")(function* () {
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
              ? [path.join(directory, project.name, entry.name)]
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
  yield* FileRetention.cleanup(
    fs,
    files.flat().filter((file) => processes.get(file)?.lifecycle.status !== "running"),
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
})

const cleanupNode = makeGlobalNode({
  name: "shell-output-cleanup",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      // Runtimes without a local execution plane (such as workerd) have no host output directory and must not hold an
      // idle periodic timer open.
      const host = yield* EnvironmentHost.Service
      if (!host.available) return
      yield* cleanup().pipe(Effect.repeat(Schedule.spaced(Duration.hours(1))), Effect.forkScoped)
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
}

export interface DaemonInterface {
  /**
   * A Location's daemon commands. The first call for a Location in this server takes its commands back from the daemon.
   * Creating one fails with `UnavailableError` only when the daemon could not be reached or started: spawning instead
   * is safe.
   */
  readonly at: (
    location: Location.Interface,
  ) => Effect.Effect<Runs<PersistentPty.UnavailableError | PersistentPty.RequestError>>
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

  const persisted = (run: Pick<Run, "info" | "toolCall" | "timeoutDeadline" | "stopReason">): Stored => ({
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
  })

  const store = (run: Run) =>
    run.process
      .store?.(persisted(run))
      .pipe(
        Effect.catch((error) =>
          Effect.logWarning("failed to update shell command metadata", { id: run.info.id, error: error.message }),
        ),
      ) ?? Effect.void

  const remove = Effect.fnUntraced(function* (id: Shell.ID) {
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
    yield* run.process.output.removeFile()
    yield* Deferred.fail(run.done, new NotFoundError({ id }))
    if (run.info.status === "running")
      yield* options.bus.publish(Shell.Event.Exited, { id, status: "killed" }, publishOptions)
    yield* options.bus.publish(Shell.Event.Deleted, { id }, publishOptions)
  })

  const evict = Effect.fnUntraced(function* () {
    while (exitOrder.length > EXITED_LIMIT) {
      const oldest = exitOrder[0]
      if (!oldest) break
      yield* remove(oldest)
    }
  })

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
          const ended = yield* Deferred.await(run.done).pipe(Effect.timeoutOption(STOP_GRACE), Effect.exit)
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
    // Materialize a remote output file on foreground-to-background promotion even if the process already exited
    // while its output stream is still draining.
    if (duration === 0) yield* run.process.output.ensureFile()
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
    items: ReadonlyArray<{ readonly pipe: PersistentPty.PipeInfo; readonly process: CommandProcess }>,
    outputDir: string,
  ) {
    const finished: Run[] = []
    for (const item of items) {
      const pipe = item.pipe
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
        process: item.process,
        toolCall: stored.toolCall,
        timeoutDeadline: stored.timeoutDeadline,
        stopReason: stored.stopReason,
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
    exitOrder.push(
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
      const places = new Map<
        string,
        { runs: Runs<PersistentPty.UnavailableError | PersistentPty.RequestError>; recovered: Deferred.Deferred<void> }
      >()
      // Fibers run with the server's context in its scope, so a Location closing never interrupts them.
      const fork = (effect: Effect.Effect<void>) =>
        effect.pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.setContext(context))

      const wrapPipe = (info: PersistentPty.PipeInfo): CommandProcess => {
        let lines: number | undefined = info.lifecycle.status === "running" ? undefined : info.outputLines
        let err: string | undefined = info.lifecycle.status === "running" ? undefined : info.outputError
        return {
          pid: info.pid,
          startedAt: info.startedAt,
          output: {
            size: () => ShellCapture.localFileSize(info.outputPath),
            read: (start, length) => ShellCapture.readLocalRange(info.outputPath, start, length),
            newlines: () => lines,
            lineStarts: () => undefined,
            error: () => err,
            ensureFile: () => Effect.void,
            removeFile: () => ShellCapture.removeLocalFile(info.outputPath),
          },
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

      const at = Effect.fnUntraced(function* (location: Location.Interface) {
        const key = `${location.directory}\0${location.workspaceID ?? ""}`
        const existing = places.get(key)
        if (existing) {
          yield* Deferred.await(existing.recovered)
          return existing.runs
        }
        const placed = makeRunPool({
          location,
          bus,
          fork,
          persistent: true,
          lost: "Command was killed: the process daemon stopped",
          start: (input) =>
            pty
              .createPipe({
                program: input.info.shell,
                args: input.args,
                cwd: input.info.cwd,
                env: input.env,
                groupID: location.project.id,
                outputPath: input.outputPath,
                metadata: input.metadata,
              })
              .pipe(Effect.map(wrapPipe)),
        })
        const entry = { runs: placed.runs, recovered: Deferred.makeUnsafe<void>() }
        places.set(key, entry)
        const outputDir = path.join(global.data, DIRECTORY, location.project.id)
        // Uninterruptible: the entry is shared, so a caller's interrupt must not leave it half recovered.
        yield* pty.listPipes().pipe(
          Effect.catch((error) =>
            Effect.logWarning("failed to list shell commands to recover", { error: error.message }).pipe(Effect.as([])),
          ),
          Effect.flatMap((pipes) =>
            placed.adopt(
              pipes.map((pipe) => ({ pipe, process: wrapPipe(pipe) })),
              outputDir,
            ),
          ),
          Effect.ensuring(Deferred.succeed(entry.recovered, undefined)),
          Effect.uninterruptible,
        )
        return placed.runs
      })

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
      const daemon = yield* Daemon
      // Command fibers belong to the Location: closing it interrupts them, which releases (kills) their processes.
      const runFork = yield* FiberSet.makeRuntime()
      const outputDir = path.join(global.data, DIRECTORY, location.project.id)
      // Take local commands back before returning the service so session restart recovery sees them.
      const daemonRuns = environment.local && PersistentPty.available ? yield* daemon.at(location) : undefined

      // Sweep expired remote spills at most once per target directory in a Location's lifetime, on first spill.
      const sweptRemoteDirs = new Set<string>()
      const scheduleRemoteSweep = (target: Environment.Interface, storagePath: string) => {
        const dir = target.path.dirname(storagePath)
        const key = `${target.id}\0${dir}`
        if (sweptRemoteDirs.has(key)) return
        sweptRemoteDirs.add(key)
        const keep = new Set([
          target.path.basename(storagePath),
          ...spawned.runs.list().map((run) => `${run.info.id}.out`),
        ])
        runFork(ShellCapture.sweepRemoteOutputDir(target, dir, keep, RETENTION))
      }

      const spawned = makeRunPool<AppProcess.AppProcessError, { readonly target: Environment.Interface }>({
        location,
        bus,
        fork: (effect) => Effect.sync(() => runFork(effect)),
        persistent: false,
        lost: "Command was killed",
        start: (input) => spawnProcess(runFork, input, scheduleRemoteSweep),
      })
      yield* Effect.addFinalizer(() => spawned.teardown)

      const locateRun = Effect.fnUntraced(function* (
        id: Shell.ID,
      ): Effect.fn.Return<{ run: Run; pool: Pick<Runs<never>, "timeout" | "stop" | "remove"> }, NotFoundError> {
        const local = spawned.runs.get(id)
        if (local) return { run: local, pool: spawned.runs }
        const hosted = daemonRuns?.get(id)
        if (hosted && daemonRuns) return { run: hosted, pool: daemonRuns }
        return yield* new NotFoundError({ id })
      })

      const withRun = <A, E>(
        id: Shell.ID,
        use: (run: Run, pool: Pick<Runs<never>, "timeout" | "stop" | "remove">) => Effect.Effect<A, E>,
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
        const size = yield* run.process.output.size()
        if (cursor >= size) return { output: "", cursor: size, size, truncated: false }
        const start = Math.max(0, cursor)
        if (limit <= 0) return { output: "", cursor: start, size, truncated: false }
        // A UTF-8 character can straddle either edge by up to three bytes.
        const offset = Math.max(0, start - 3)
        const bytes = yield* run.process.output.read(offset, Math.min(size, start + limit + 3) - offset)
        const from = start - offset
        const to = Math.min(bytes.length, from + limit)
        const first = splitCharacter(bytes, from, running)?.end ?? from
        const last = splitCharacter(bytes, to, running)
        const end = last && last.start === first && last.end !== undefined ? last.end : (last?.start ?? to)
        return {
          output: bytes.toString("utf8", first, end),
          cursor: offset + Math.max(first, end),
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
          const maxBytes = limits?.max_bytes ?? ToolOutput.MAX_BYTES
          const run = (yield* locateRun(info.id)).run
          const store = run.process.output
          const size = yield* store.size()
          const start = Math.max(0, size - maxBytes)
          // Read the byte before the window too, to tell whether the window starts on a line boundary.
          const before = Math.max(0, start - 1)
          const window = yield* store.read(before, size - before)
          const page = TextBoundary.utf8Tail(window, size - start)
          const partial = start > 0 && window[0] !== 10
          const endsWithNewline = page.endsWith("\n")
          const lines = page.split("\n")
          if (endsWithNewline) lines.pop()
          const newlines = store.newlines() ?? (yield* countNewlines(store, size))
          const total = newlines === undefined ? undefined : newlines + (endsWithNewline ? 0 : 1)
          // Ensure the target output file exists whenever the returned notice or caller references info.file.
          if ((partial && lines.length === 1) || start > 0 || lines.length > maxLines || options?.wait !== undefined)
            yield* store.ensureFile()
          const suffix = `full output saved to ${info.file}]`
          const outputError = store.error()
          const stoppedEarly = outputError ? `\n\n[output file ${info.file} stopped early: ${outputError}]` : ""
          const killed = run.killed ? { killed: run.killed } : {}
          if (partial && lines.length === 1) {
            const lineStarts = store.lineStarts() ?? (yield* lineStartsOf(store, size))
            const lineStart = endsWithNewline ? lineStarts[0] : lineStarts[1]
            const end = size - (endsWithNewline ? 1 : 0)
            const lineSize =
              lineStart === undefined
                ? `over ${formatSize(Math.min(end, LINE_START_SCAN_LIMIT))}`
                : formatSize(end - lineStart)
            const line = total === undefined ? "the last line" : `line ${total}`
            return {
              output: `${lines[0]}\n\n[showing the last ${formatSize(Buffer.byteLength(lines[0]))} of ${line} (${lineSize}); ${suffix}${stoppedEarly}`,
              truncated: true,
              ...killed,
            }
          }
          if (start > 0 || lines.length > maxLines) {
            // A window that starts mid-line drops that partial line so the line numbers stay exact.
            const kept = lines.slice(-Math.min(maxLines, lines.length - (partial ? 1 : 0)))
            return {
              output:
                total === undefined
                  ? `${kept.join("\n")}\n\n[showing the last ${kept.length} lines; ${suffix}${stoppedEarly}`
                  : `${kept.join("\n")}\n\n[showing lines ${total - kept.length + 1}-${total} of ${total}; ${suffix}${stoppedEarly}`,
              truncated: true,
              ...killed,
            }
          }
          const shown = stoppedEarly && page.endsWith("\n") ? page.slice(0, -1) : page
          return { output: `${shown || "(no output)"}${stoppedEarly}`, truncated: false, ...killed }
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
        list: Effect.fn("Shell.list")(() =>
          Effect.sync(() =>
            [...spawned.runs.list(), ...(daemonRuns?.list() ?? [])]
              .filter((run) => run.info.status === "running")
              .map((run) => run.info),
          ),
        ),
        get,
        wait,
        result,
        timeout: Effect.fn("Shell.timeout")((id: Shell.ID, duration: number) =>
          withRun(id, (run, pool) => pool.timeout(run, duration).pipe(Effect.as(run.info))),
        ),
        stop: Effect.fn("Shell.stop")((id: Shell.ID, reason: StopReason) =>
          withRun(id, (run, pool) => pool.stop(run, reason).pipe(Effect.as(run.info))),
        ),
        byToolCall: Effect.fn("Shell.byToolCall")((call: ToolCall) =>
          Effect.sync(
            () =>
              daemonRuns
                ?.list()
                .find(
                  (run) =>
                    run.toolCall?.sessionID === call.sessionID &&
                    run.toolCall.assistantMessageID === call.assistantMessageID &&
                    run.toolCall.callID === call.callID,
                )?.info,
          ),
        ),
        output,
        remove: Effect.fn("Shell.remove")((id: Shell.ID) => withRun(id, (_run, pool) => pool.remove(id))),
        watch: daemon.watch,
        handoffPrepared: daemon.handoffPrepared,
      })
    }),
  )

// Spawns a process through an Environment's spawner and adapts it to CommandProcess. The managing fiber holds
// the spawn scope open until the process exits or is removed, and lives in the Location's FiberSet.
const spawnProcess = Effect.fnUntraced(function* (
  runFork: <A, E>(effect: Effect.Effect<A, E>) => Fiber.Fiber<A, E>,
  input: RunCreateInput & { readonly target: Environment.Interface },
  onFirstRemoteSpill: (target: Environment.Interface, storagePath: string) => void,
) {
  return yield* Effect.uninterruptibleMask((restore) =>
    Effect.gen(function* () {
      const ready = Deferred.makeUnsafe<CommandProcess, AppProcess.AppProcessError>()
      const release = Deferred.makeUnsafe<void>()
      const manager = runFork(
        Effect.scoped(
          Effect.gen(function* () {
            const handle = yield* input.target.spawner
              .spawn(
                ChildProcess.make(input.info.shell, input.args, {
                  cwd: input.info.cwd,
                  env: input.env,
                  // Local invocations already include the base host/session env (with hook removals applied);
                  // remote environments carry only overlay variables and extend the target's own env.
                  extendEnv: !input.target.local,
                  stdin: "ignore",
                  detached: process.platform !== "win32",
                  forceKillAfter: STOP_GRACE,
                }),
              )
              .pipe(Effect.mapError((cause) => new AppProcess.AppProcessError({ command: input.info.command, cause })))

            const capture = yield* ShellCapture.createCapture(
              input.target,
              input.outputPath,
              runFork,
              onFirstRemoteSpill,
            )
            if (input.info.metadata.background === true) yield* capture.ensureFile()

            const outputDone = Latch.makeUnsafe()
            const pumpFiber = yield* handle.all.pipe(
              Stream.runForEach((chunk: Uint8Array) => capture.write(chunk)),
              Effect.catch(() => Effect.void),
              Effect.andThen(capture.finish()),
              Effect.ensuring(capture.dispose().pipe(Effect.andThen(outputDone.open))),
              Effect.forkScoped({ startImmediately: true }),
            )

            let exited = false
            yield* Deferred.succeed(ready, {
              pid: handle.pid,
              startedAt: input.info.time.started,
              output: capture,
              hasExited: () => exited,
              wait: () =>
                Effect.gen(function* () {
                  const outcome = yield* handle.exitCode.pipe(
                    Effect.map((exitCode) => ({ exitCode, signal: undefined, killed: undefined })),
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
                  // Report terminal status only once captured output is complete so readers never see a partial file.
                  yield* outputDone.await
                  yield* Deferred.succeed(release, undefined)
                  return { ...outcome, exitedAt }
                }),
              signal: (signal) =>
                Effect.sync(() => void runFork(handle.kill({ killSignal: signal }).pipe(Effect.ignore))),
              remove: () =>
                Effect.gen(function* () {
                  yield* Fiber.interrupt(pumpFiber)
                  if (!exited) runFork(handle.kill({ forceKillAfter: STOP_GRACE }).pipe(Effect.ignore))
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
})

const countNewlines = Effect.fnUntraced(function* (store: ShellCapture.OutputStore, size: number) {
  if (size === 0) return 0
  if (size > COUNT_NEWLINES_LIMIT) return undefined
  let count = 0
  for (let offset = 0; offset < size; offset += 256 * 1024) {
    const chunk = yield* store.read(offset, Math.min(256 * 1024, size - offset))
    if (chunk.length === 0) break
    for (let index = chunk.indexOf(10); index !== -1; index = chunk.indexOf(10, index + 1)) count++
  }
  return count
})

const lineStartsOf = Effect.fnUntraced(function* (store: ShellCapture.OutputStore, size: number) {
  const starts: number[] = []
  let end = size
  const floor = Math.max(0, size - LINE_START_SCAN_LIMIT)
  while (end > floor && starts.length < 2) {
    const from = Math.max(floor, end - 65536)
    const chunk = yield* store.read(from, end - from)
    for (let index = chunk.length - 1; index >= 0 && starts.length < 2; index--)
      if (chunk[index] === 10) starts.push(from + index + 1)
    end = from
  }
  const unknown = floor > 0 ? undefined : 0
  return [starts[1] ?? unknown, starts[0] ?? unknown] as [number | undefined, number | undefined]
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
  return kb > 1024 ? `${(kb / 1024).toFixed(1)} MB` : `${Math.round(kb)} KB`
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
    daemonNode,
    cleanupNode,
  ],
})

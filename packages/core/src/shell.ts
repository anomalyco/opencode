export * as Shell from "./shell.js"

import { rmdir } from "node:fs/promises"
import path from "path"
import {
  Cause,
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
  Schema,
  Schedule,
  Scope,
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
import { LocationLifecycle } from "./location-lifecycle.js"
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

// Keep recent exited processes observable in memory. Evicting one past the cap keeps its output file;
// the time-based sweep deletes files, including those left by restarts. A retained shell waits for its call to
// read the result, so it does not count against the cap; the time-based sweep still deletes its output file.
const EXITED_LIMIT = 25
export const RETENTION = Duration.days(7)
export const DIRECTORY = "shell"
const SPAN_COMMAND_LIMIT = 200
const STOP_GRACE = Duration.seconds(3)
// How long a Location waits before trying to take its daemon commands back after a failed listing.
export const RECOVERY_COOLDOWN = Duration.seconds(1)

export const StopGrace = Context.Reference<Duration.Input>("@opencode/Shell/StopGrace", {
  defaultValue: () => STOP_GRACE,
})
// Bounds the reads a result needs when the daemon did not report the line count, so stopping a call stays quick.
const COUNT_NEWLINES_LIMIT = 16 * 1024 * 1024

// Non-interactive defaults for pipe-backed shell commands so pagers, prompts, ANSI styling, and progress bars
// do not hang or pollute captured output. Interactive PTYs keep their own terminal settings in `pty.ts`.
const NON_INTERACTIVE_ENV = {
  TERM: "dumb",
  NO_COLOR: "1",
  COLORTERM: "",
  PAGER: "cat",
  GIT_PAGER: "cat",
  GH_PAGER: "cat",
  GIT_TERMINAL_PROMPT: "0",
  GIT_EDITOR: "false",
  GIT_SEQUENCE_EDITOR: "false",
  DEBIAN_FRONTEND: "noninteractive",
  CARGO_TERM_PROGRESS_WHEN: "never",
  PIP_NO_INPUT: "1",
  PIP_PROGRESS_BAR: "off",
  OPENCODE_TERMINAL: "1",
} as const

type Info = Shell.Info
export type StopReason = "timeout" | "killed"
export type ResultOptions = {
  readonly wait?: Duration.Input
  // Acts as a floor against config.tool_output.max_bytes (clamped to ShellCapture.MAX_RESULT_BYTES).
  readonly maxBytes?: number
  // null disables line capping.
  readonly maxLines?: number | null
}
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
  hold?: Scope.Closeable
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
  readonly result: (started: Shell.Info, options?: ResultOptions) => Effect.Effect<ShellResult.Result>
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
  /** Runs `effect` until it ends or the server stops, outliving this Location (e.g. a job's completion notice). */
  readonly watch: DaemonInterface["watch"]
  /** Whether the server is handing this daemon-run command over to the next one, which takes it over. */
  readonly handoffPrepared: (id: Shell.ID) => boolean
  /** Whether this Location's daemon commands could not be listed yet and may still be taken back. */
  readonly recoveryPending: () => boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Shell") {}

// Guards local project output directories while a command is creating its file, so `cleanup` cannot `rmdir` a
// directory between `ensureDir` and opening the output file.
const activeOutputDirs = new Map<string, number>()
const removingOutputDirs = new Map<string, Promise<void>>()

const acquireOutputDir = (dir: string) =>
  Effect.sync(() => {
    activeOutputDirs.set(dir, (activeOutputDirs.get(dir) ?? 0) + 1)
  })

const releaseOutputDir = (dir: string) =>
  Effect.sync(() => {
    const next = (activeOutputDirs.get(dir) ?? 1) - 1
    if (next <= 0) {
      activeOutputDirs.delete(dir)
      return
    }
    activeOutputDirs.set(dir, next)
  })

const removeEmptyOutputDir = (dir: string) =>
  Effect.suspend(() => {
    if (activeOutputDirs.has(dir) || removingOutputDirs.has(dir)) return Effect.void
    const pending = rmdir(dir)
      .catch(() => {})
      .finally(() => {
        if (removingOutputDirs.get(dir) === pending) removingOutputDirs.delete(dir)
      })
    removingOutputDirs.set(dir, pending)
    return Effect.promise(() => pending)
  })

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
  yield* Effect.forEach(projects, (project) => removeEmptyOutputDir(path.join(directory, project.name)), {
    concurrency: 8,
    discard: true,
  })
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
  readonly release: (id: Shell.ID) => Effect.Effect<void, NotFoundError>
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
  /** Whether this server has listed and taken back the Location's daemon commands. */
  readonly recovered: (location: Location.Interface) => boolean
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
  readonly retainLocation?: Effect.Effect<void, never, Scope.Scope>
  readonly start: (input: RunCreateInput & Extra & { readonly metadata: Stored }) => Effect.Effect<CommandProcess, E>
}) => {
  const runs = new Map<Shell.ID, Run>()
  const creating = new Set<Shell.ID>()
  const removing = new Set<Shell.ID>()
  // Unacknowledged daemon removals (failed or interrupted) before adoption; cleared once adoption completes.
  const unconfirmed = new Set<Shell.ID>()
  let adopted = !options.persistent
  // Tombstones exist only while a daemon listing and its adoption are in flight, so confirmed removals cannot leak IDs.
  let listing: Set<Shell.ID> | undefined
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

  const releaseHold = (run: Run) =>
    Effect.suspend(() => {
      const hold = run.hold
      if (!hold) return Effect.void
      run.hold = undefined
      return Scope.close(hold, Exit.void)
    })

  // Eviction keeps the output file, since the model may still read the path it was given; the age sweep deletes it
  // later. Only an explicit remove deletes it now.
  const forget = Effect.fnUntraced(function* (id: Shell.ID, removeFile = false) {
    const run = yield* Effect.acquireUseRelease(
      Effect.sync(() => {
        const found = runs.get(id)
        const index = exitOrder.indexOf(id)
        if (index !== -1) exitOrder.splice(index, 1)
        if (!found) return undefined
        runs.delete(id)
        removing.add(id)
        listing?.add(id)
        return found
      }),
      (found) =>
        Effect.gen(function* () {
          if (!found) return { run: undefined as Run | undefined, removed: true }
          yield* releaseHold(found)
          if (found.timeoutFiber) yield* Fiber.interrupt(found.timeoutFiber)
          if (found.stopping) yield* Fiber.interrupt(found.stopping)
          // For persistent hosts, stop waiting first so forgetting the process is not mistaken for losing it.
          if (options.persistent && found.wait) yield* Fiber.interrupt(found.wait)
          const removed = yield* found.process.remove().pipe(
            Effect.as(true),
            Effect.orElseSucceed(() => false),
          )
          return { run: found as Run | undefined, removed }
        }),
      (found, exit) =>
        Effect.sync(() => {
          if (!found) return
          removing.delete(id)
          if (!adopted && !(Exit.isSuccess(exit) && exit.value.removed)) unconfirmed.add(id)
        }),
    ).pipe(Effect.map((result) => result.run))
    if (!run) return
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
    yield* releaseHold(run)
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
    if (options.retainLocation) {
      const hold = yield* Scope.make()
      yield* options.retainLocation.pipe(Scope.provide(hold))
      run.hold = hold
    }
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
        Effect.ensuring(releaseHold(run)),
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
        creating.add(input.info.id)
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
      }).pipe(Effect.ensuring(Effect.sync(() => creating.delete(input.info.id)))),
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
        runs.has(stored.id) ||
        creating.has(stored.id) ||
        removing.has(stored.id) ||
        unconfirmed.has(stored.id) ||
        listing?.has(stored.id)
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
    if (finished.length > 0) {
      // Prepend before sorting so historical commands lose same-millisecond ties to commands finished during cooldown.
      exitOrder.unshift(...finished.map((run) => run.info.id))
      exitOrder.sort((a, b) => (runs.get(a)?.info.time.completed ?? 0) - (runs.get(b)?.info.time.completed ?? 0))
    }
    yield* evict()
    adopted = true
    unconfirmed.clear()
  })

  const withListing = <A, E2, R>(effect: Effect.Effect<A, E2, R>) =>
    Effect.suspend(() => {
      listing = new Set(removing)
      return effect.pipe(
        Effect.ensuring(
          Effect.sync(() => {
            listing = undefined
          }),
        ),
      )
    })

  const teardown = Effect.gen(function* () {
    const pending = Array.from(runs.values())
    runs.clear()
    exitOrder.length = 0
    for (const run of pending) {
      yield* releaseHold(run)
      yield* Deferred.interrupt(run.done)
    }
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
    withListing,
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
      type Place = {
        readonly runs: Runs<PersistentPty.UnavailableError | PersistentPty.RequestError>
        recovery:
          | { readonly state: "pending"; readonly done: Deferred.Deferred<void> }
          | { readonly state: "adopted" }
          | { readonly state: "failed"; readonly at: number }
        readonly recover: () => Effect.Effect<void>
      }
      const places = new Map<string, Place>()
      const placeKey = (location: Location.Interface) => `${location.directory}\0${location.workspaceID ?? ""}`
      const awaitOrRetry = (place: Place) =>
        Effect.gen(function* () {
          while (true) {
            if (place.recovery.state === "adopted") return
            if (place.recovery.state === "pending") return yield* Deferred.await(place.recovery.done)
            const now = yield* Clock.currentTimeMillis
            if (now - place.recovery.at < Duration.toMillis(RECOVERY_COOLDOWN)) return
            yield* place.recover()
          }
        })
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

      const at = Effect.fnUntraced(function* (location: Location.Interface) {
        const key = placeKey(location)
        const existing = places.get(key)
        if (existing) {
          yield* awaitOrRetry(existing)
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
        const outputDir = path.join(global.data, DIRECTORY, location.project.id)
        const entry: Place = {
          runs: placed.runs,
          recovery: { state: "failed", at: Number.NEGATIVE_INFINITY },
          // Uninterruptible: the entry is shared, so a caller's interrupt must not leave it half recovered.
          recover: () =>
            Effect.uninterruptible(
              Effect.gen(function* () {
                if (entry.recovery.state !== "failed") return
                const done = Deferred.makeUnsafe<void>()
                entry.recovery = { state: "pending", done }
                yield* placed
                  .withListing(
                    Effect.gen(function* () {
                      const pipes = yield* pty.listPipes().pipe(
                        Effect.map(Option.some),
                        Effect.catch((error) =>
                          Effect.logWarning("failed to list shell commands to recover", { error: error.message }).pipe(
                            Effect.as(Option.none<PersistentPty.PipeInfo[]>()),
                          ),
                        ),
                      )
                      if (Option.isNone(pipes)) {
                        entry.recovery = { state: "failed", at: yield* Clock.currentTimeMillis }
                        return
                      }
                      yield* placed.adopt(
                        pipes.value.map((pipe) => ({ pipe, process: wrapPipe(pipe) })),
                        outputDir,
                      )
                      entry.recovery = { state: "adopted" }
                    }),
                  )
                  .pipe(
                    Effect.onExit(() =>
                      Effect.gen(function* () {
                        if (entry.recovery.state === "pending")
                          entry.recovery = { state: "failed", at: yield* Clock.currentTimeMillis }
                        yield* Deferred.succeed(done, undefined)
                      }),
                    ),
                  )
              }),
            ),
        }
        places.set(key, entry)
        yield* entry.recover()
        return placed.runs
      })

      return Daemon.of({
        at,
        watch: (effect) =>
          fork(
            effect.pipe(
              Effect.catchCause((cause) =>
                Cause.hasInterruptsOnly(cause) ? Effect.interrupt : Effect.logError("shell watcher failed", { cause }),
              ),
            ),
          ).pipe(Effect.asVoid),
        handoffPrepared: pty.handoffPrepared,
        recovered: (location) => places.get(placeKey(location))?.recovery.state === "adopted",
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
      const lifecycle = yield* LocationLifecycle.Service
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
      // A failed listing is retried on demand once its cooldown passes, so daemon commands stay observable.
      const syncDaemon = Effect.suspend(() =>
        daemonRuns === undefined ? Effect.void : daemon.at(location).pipe(Effect.asVoid),
      )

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
        // Spawned processes die when this Location closes, so keep the idle sweep from evicting it while they run
        // (for example, after the owning session moves to another directory). Daemon runs outlive the Location.
        retainLocation: lifecycle.retain,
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
          const known = daemonRuns.get(id)
          if (known) return { run: known, pool: daemonRuns }
          yield* syncDaemon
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
        const first = ToolOutput.splitCharacter(bytes, from, running)?.end ?? from
        const last = ToolOutput.splitCharacter(bytes, to, running)
        const end = last && last.start === first && last.end !== undefined ? last.end : (last?.start ?? to)
        return {
          output: bytes.toString("utf8", first, end),
          cursor: offset + Math.max(first, end),
          size,
          truncated: false,
        }
      })

      const result = Effect.fn("Shell.result")(function* (started: Shell.Info, options?: ResultOptions) {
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
          const maxLines =
            options?.maxLines === null ? undefined : (options?.maxLines ?? limits?.max_lines ?? ToolOutput.MAX_LINES)
          const configuredBytes = limits?.max_bytes
          const requestedBytes =
            options?.maxBytes !== undefined && configuredBytes !== undefined
              ? Math.max(options.maxBytes, configuredBytes)
              : (options?.maxBytes ?? configuredBytes ?? ToolOutput.MAX_BYTES)
          const maxBytes = Math.min(requestedBytes, ShellCapture.MAX_RESULT_BYTES)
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
                return (
                  written -
                  ending.length +
                  (ToolOutput.splitCharacter(ending, ending.length, true)?.start ?? ending.length)
                )
              })
            : written
          const whole = all && size <= maxBytes ? all.subarray(0, size) : undefined
          const formatStoppedEarly = () => {
            const outputError = store.error()
            return outputError ? `\n\n[output file ${info.file} stopped early: ${outputError}]` : ""
          }
          const killed = run.killed ? { killed: run.killed } : {}
          if (
            whole &&
            (maxLines === undefined ||
              ToolOutput.newlinesIn(whole) + (whole.at(-1) === 10 || whole.length === 0 ? 0 : 1) <= maxLines)
          ) {
            const stoppedEarly = formatStoppedEarly()
            const text = whole.toString("utf8")
            // One blank line before the notice, whether or not the output ended with a newline.
            const shown = stoppedEarly && text.endsWith("\n") ? text.slice(0, -1) : text
            return { output: shown ? `${shown}${stoppedEarly}` : stoppedEarly.trimStart(), truncated: false, ...killed }
          }
          const newlines =
            store.newlines() ?? (whole ? ToolOutput.newlinesIn(whole) : yield* countNewlines(store, size))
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
          const ends = ToolOutput.keepEnds(head, tail, tailFrom, size, maxBytes, maxLines)
          const total =
            newlines === undefined || (size > 0 && tail.length === 0)
              ? undefined
              : newlines + (tail.at(-1) === 10 ? 0 : 1)
          return {
            output:
              [
                ends.start.toString(),
                ToolOutput.cutNote(ends, total, `full output saved to ${info.file}`),
                ends.end.toString(),
              ]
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
          env: { ...(baseEnv ? CrossSpawnSpawner.stripOtelEnv(baseEnv) : undefined), ...NON_INTERACTIVE_ENV },
        }
        yield* hooks.trigger("shell", "create.before", invocation)
        if (before) yield* before(invocation)
        if (target.local) invocation.cwd = path.resolve(cwdBase, invocation.cwd)

        const id = Shell.ID.ascending()
        const args = ShellSelect.args(invocation.shell, invocation.command)
        const storagePath = target.local
          ? path.join(outputDir, `${id}.out`)
          : yield* ShellCapture.remoteStoragePath(target, invocation.cwd, location.project.id, id)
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

        if (!target.local) return yield* spawned.runs.create({ ...baseInput, target })

        return yield* Effect.acquireUseRelease(
          acquireOutputDir(outputDir),
          () =>
            Effect.gen(function* () {
              const removing = removingOutputDirs.get(outputDir)
              if (removing) yield* Effect.promise(() => removing)
              // Created per command on local hosts: the directory can be removed while the Location stays open.
              yield* fs
                .ensureDir(outputDir)
                .pipe(
                  Effect.mapError((cause) => new AppProcess.AppProcessError({ command: invocation.command, cause })),
                )
              if (process.platform !== "win32") yield* fs.chmod(outputDir, 0o700).pipe(Effect.ignore)
              if (daemonRuns) {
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
            }),
          () => releaseOutputDir(outputDir),
        )
      })

      return Service.of({
        create,
        list: Effect.fn("Shell.list")(function* () {
          yield* syncDaemon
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
          yield* syncDaemon
          return daemonRuns
            ?.list()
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
        watch: daemon.watch,
        handoffPrepared: (id) => daemonRuns?.get(id) !== undefined && daemon.handoffPrepared(),
        recoveryPending: () => daemonRuns !== undefined && !daemon.recovered(location),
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

// Spans omit command text unless OTEL_LOG_TOOL_DETAILS is set (truncated); never env, stdin or output. Shells outlive
// the turn that started them, so the session comes from the shell's own metadata, not the caller's span annotations.
function annotate(info: Info) {
  const sessionID = info.metadata.sessionID
  const details = ["1", "true"].includes(process.env.OTEL_LOG_TOOL_DETAILS?.toLowerCase() ?? "")
  const command = details
    ? {
        "opencode.shell.command":
          info.command.length <= SPAN_COMMAND_LIMIT
            ? info.command.toWellFormed()
            : `${info.command.slice(0, SPAN_COMMAND_LIMIT).toWellFormed()}…`,
      }
    : {}
  return Effect.annotateCurrentSpan({
    "opencode.shell.id": info.id,
    ...command,
    ...(typeof sessionID === "string" ? { "session.id": sessionID } : {}),
    ...(info.metadata.background === true ? { "opencode.shell.background": true } : {}),
    ...(info.status === "running" ? {} : { "opencode.shell.status": info.status }),
    ...(info.exit === undefined ? {} : { "process.exit.code": info.exit }),
  })
}

export const node = makeLocationNode({
  service: Service,
  layer: layer(),
  deps: [
    Bus.node,
    Location.node,
    LocationLifecycle.node,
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

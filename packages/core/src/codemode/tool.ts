export * as CodeModeTool from "./tool.js"

import { isDeepStrictEqual } from "node:util"
import { ToolFailure, type ToolDefinition } from "@opencode/ai/effect"
import { CodeMode, Namespace, Tool } from "@opencode/codemode"
import type {
  Content,
  Context as ToolContext,
  Error,
  Info,
  Metadata,
  Namespace as ToolNamespace,
  Result,
} from "@opencode/schema/tool"
import { Identifier } from "@opencode/schema/identifier"
import { TextBoundary } from "@opencode/util/text-boundary"
import {
  CallID,
  durable as durableExecute,
  type Durable as DurableExecute,
  durablePhases,
  Error as ToolError,
  isIdempotent,
} from "@opencode/schema/tool"
import {
  Cause,
  Clock,
  Context,
  Deferred,
  Duration,
  Effect,
  Exit,
  Fiber,
  Option,
  Ref,
  Schema,
  Scope,
  Semaphore,
} from "effect"
import { App } from "../app.js"
import { toSessionError } from "../session/to-session-error.js"
import { definition, normalizedName } from "../tool/runtime.js"
import { Environment } from "../environment/index.js"
import { FileAccess } from "../file-access.js"
import { FileMutation } from "../file-mutation.js"
import { FileWrite } from "../file-write.js"
import { Location } from "../location.js"
import { Permission } from "../permission.js"
import { PositiveInt } from "../schema.js"
import { CodeModeAgents } from "./agents.js"
import { CodeModeApi } from "./api.js"
import { CodeModeBun } from "./bun.js"
import { CodeModeCatalog } from "./catalog.js"
import { CodeModeDiffs } from "./diffs.js"
import { CodeModeExecution } from "./execution.js"
import { CodeModeFetch } from "./fetch.js"
import { CodeModeJob } from "./job.js"
import { ServerHandoff } from "./handoff-signal.js"
import { CodeModeInputBlocks } from "./input-blocks.js"
import { CodeModePath } from "./path.js"
import { CodeModeSnapshots } from "./snapshots.js"

const ExecuteFile = Schema.Struct({
  data: Schema.String,
  mime: Schema.String,
  name: Schema.optionalKey(Schema.String),
})

const ExecuteCall = Schema.Struct({
  tool: Schema.String,
  status: Schema.Literals(["running", "completed", "error"]),
  input: Schema.optionalKey(Schema.Record(Schema.String, Schema.Json)),
})

type ExecuteCall = typeof ExecuteCall.Type

const ExecuteOutput = Schema.Struct({
  output: Schema.String,
  toolCalls: Schema.Array(ExecuteCall),
  error: Schema.optionalKey(Schema.Literal(true)),
  files: Schema.Array(ExecuteFile),
})

type CollectedFiles = {
  readonly index: number
  readonly files: Array<typeof ExecuteFile.Type>
}

type Node<T> = {
  tool?: T
  namespace?: ToolNamespace
  readonly children: Map<string, Node<T>>
}

type ToolNode = Node<Tool.Tool<Run>>

type Tools = {
  [name: string]: Tool.Tool<Run> | Namespace.Namespace<Run> | Tools
}

/**
 * Runs a durable tool's phases through the registry, which applies the same input handling, permission state and
 * plugin hooks as a direct call: `start` begins the work and returns its JSON data, `wait` settles it, and
 * `cancel` stops it on a real abort.
 */
export type Durable = {
  readonly start: (
    name: string,
    tool: Info,
    input: unknown,
    context: ToolContext,
  ) => Effect.Effect<Schema.Json, unknown>
  readonly wait: (name: string, tool: Info, data: Schema.Json, context: ToolContext) => Effect.Effect<Result, unknown>
  readonly cancel: (name: string, tool: Info, data: Schema.Json, context: ToolContext) => Effect.Effect<void, unknown>
}

// What a runtime needs from a durable tool call; each phase gets the call's context from the execute call.
type DurablePhases = {
  readonly start: (name: string, tool: Info, input: unknown, key: string) => Effect.Effect<Schema.Json, unknown>
  readonly wait: (name: string, tool: Info, data: Schema.Json, key: string) => Effect.Effect<unknown, unknown>
  readonly cancel: (name: string, tool: Info, data: Schema.Json) => Effect.Effect<void, unknown>
}

/**
 * What a Code Mode call's `tool.execute.before` produced. A call run again after a suspend reuses it, so the hook
 * fires once and the re-run runs with the tool and input the first run's hook produced.
 */
export type Before = {
  /** On a re-run: the tool the before hook selected and the input it produced. */
  readonly recorded?: { readonly tool: string; readonly input: unknown }
  /** Saves this run's before-hook outcome for a re-run on resume. */
  readonly record: (tool: string, input: unknown) => void
}

// Per-execution parts of a runtime shared by every execution against the same inventory.
class Run extends Context.Service<
  Run,
  {
    readonly executeTool: (
      name: string,
      tool: Info,
      input: unknown,
      context: Tool.ToolContext,
    ) => Effect.Effect<unknown, unknown>
    readonly durable?: DurablePhases
    readonly hooks: CodeMode.Hooks
  }
>()("@opencode/CodeModeTool/Run") {}

/** The `execute` call a script's tool calls run under. */
export const Parent = Context.Reference<CallID | undefined>("@opencode/CodeModeTool/Parent", {
  defaultValue: () => undefined,
})

/**
 * How a request runs Code Mode, decided once by its caller: `full` (`full_codemode`) adds the `path` and `Bun` globals
 * and the `timeout` and `background` inputs, `agents` (`codemode_agents`) adds agent() and llm().
 */
export type Mode = { readonly full: boolean; readonly agents: boolean }

export const plain: Mode = { full: false, agents: false }

/** The program `code` runs, its input blocks taken out and the rest compiled, or why it can't start. */
export function prepare(
  code: string,
):
  | { readonly ok: true; readonly script: CodeMode.Script; readonly inputs: Record<string, string> | undefined }
  | { readonly ok: false; readonly error: CodeMode.Diagnostic } {
  const blocks = CodeModeInputBlocks.parse(code)
  if (!blocks.ok) return blocks
  const compiled = CodeMode.compile(blocks.code)
  if (!compiled.ok) return { ok: false, error: CodeModeInputBlocks.explain(blocks, compiled.error) }
  return { ok: true, script: compiled.value, inputs: blocks.inputs }
}

/** The session's Location and file services, which a run with the experimental `path` and `Bun` globals acts through. */
export type Services = Location.Service | CodeModeBun.Services

/** Those services alone, so a run they are given to keeps its own scope and the rest of its context. */
export const services: Effect.Effect<Context.Context<Services>, never, Services> = Effect.gen(function* () {
  const context = yield* Effect.context<Services>()
  const picked = Context.pick(Location.Service, FileAccess.Service, FileMutation.Service, FileWrite.Service)(context)
  const environment = yield* Effect.serviceOption(Environment.Service)
  return Option.isSome(environment) ? Context.add(picked, Environment.Service, environment.value) : picked
})

/** What `opencode://` fetch acts through: this process's OpenCode API and the session's Location. */
export type Api = CodeModeApi.Service | Location.Service

export type Inventory = {
  readonly tools: ReadonlyMap<string, Info>
  readonly namespaces?: ReadonlyMap<string, ToolNamespace>
  /** Each tool's registered direct definition, by registry ID. */
  readonly definitions?: ReadonlyMap<string, ToolDefinition>
}

/** With the `codemode_agents` flag, the session's agent() and llm(): see `CodeModeAgents`. */
export type Agents = CodeModeAgents.Service

const runExtensions = (mode: Mode) => [
  CodeModeFetch.extension,
  ...(mode.full ? [CodeModePath.extension, CodeModeBun.extension] : []),
  ...(mode.agents ? [CodeModeAgents.extension] : []),
]
const extensions = runExtensions({ full: true, agents: true })

const executionServices = (
  context: ToolContext,
  permission: Permission.Interface,
  mode: Mode,
  services?: Context.Context<Services>,
  api?: Context.Context<Api>,
  agents?: Context.Context<Agents>,
  runID?: string,
) =>
  Effect.map(Effect.abortSignal, (signal) =>
    Context.merge(
      Context.merge((mode.full && services) || Context.empty(), api ?? Context.empty()),
      (mode.agents && agents) || Context.make(CodeModeAgents.Service, CodeModeAgents.unavailable),
    ).pipe(
      Context.add(CodeModeExecution.Service, { ...context, signal, ...(runID === undefined ? {} : { runID }) }),
      Context.add(Permission.Service, permission),
    ),
  )

// Invariant model-facing guidance; the changing tool catalog is delivered through Instructions. With `full_codemode`,
// the runtime also has Bun's file APIs.
const description = (full: boolean) =>
  [
    full
      ? "Run JavaScript in a confined Code Mode runtime to work with files and data, script tool calls and HTTP requests, and compose their results."
      : "Run JavaScript in a confined Code Mode runtime to script tool calls and HTTP requests and compose their results.",
    "Write plain JavaScript and send it exactly as written: no code fence, and no JSON or other wrapper around it.",
    "Each call is a fresh program; nothing carries over from earlier calls.",
    full
      ? "`fetch` is available for HTTP requests, and Bun's file APIs (`Bun.file`, `Bun.write`, `Bun.Glob`) for files, in place of Node's `fs`. Imports and timers are unavailable: there is no `setTimeout` or sleep. All other external access goes through `tools`."
      : "`fetch` is available for HTTP requests. Imports, direct filesystem access, and timers are unavailable: there is no `setTimeout` or sleep. All other external access goes through `tools`.",
    "Inside `execute`, the only callable tools are those explicitly listed in the Code Mode catalog instructions or returned by the `search` function. Ignore tools shown outside the Code Mode catalog. They are not available in the Code Mode runtime.",
    'Call tools through `tools` using only exact paths and signatures from the catalog. Do not infer or normalize tool names; preserve bracket notation such as `tools.<namespace>["tool-name"](input)`.',
    "Prefer an explicit `return`; if omitted, the final top-level expression becomes the result.",
    "Await every call whose completion matters; pending calls are interrupted when execution ends. Run independent calls concurrently with `Promise.allSettled`.",
    ...(full
      ? [
          "A script still running after its timeout (2 minutes by default) moves to the background and keeps running; with `background: true` it starts there. Its result arrives later as a <background-result> message that wakes this session, even after your turn ends. Meanwhile, do other work or end your turn. Don't poll, sleep, or run it again.",
          // Only described with full Code Mode, where scripts can call write, edit and shell.
          "Put multi-line text in an input block and read it as `inputs.<name>`; nothing in it needs escaping. Pick a tag that doesn't appear in the text. To end the text with a newline, leave an empty line before the closing tag.",
          "// @input: readme <<'END'",
          "Run `npm run ${task}` from C:\\work\\app",
          "END",
          'await tools.write({ path: "README.md", content: inputs.readme })',
          "A multi-line command works the same way: `tools.shell({ command: inputs.cmd })`.",
        ]
      : []),
  ].join("\n")

// Mirrors the shell tool's `timeout` and `background`; only with `full_codemode`, where every script runs as a job.
export const FullInput = Schema.Struct({
  ...CodeMode.Input.fields,
  timeout: Schema.optionalKey(PositiveInt).annotate({
    description: `Optional time in milliseconds to wait for the script before moving it to the background (default ${2 * 60 * 1_000}). The script keeps running in the background after that; it is never stopped. With \`background: true\` the call returns immediately instead.`,
  }),
  background: Schema.optionalKey(Schema.Boolean).annotate({
    description:
      "Start the script in the background and return its job ID at once, for work you don't need to wait on.",
  }),
})

type RunServices = Run | CodeModeExecution.Service | Permission.Service | CodeModeAgents.Service

type Settled = { output: typeof ExecuteOutput.Type; content: Array<Content>; metadata: Metadata }

/** An execute call's run in this process, by run ID, from its start until it is waited on, cancelled or suspended. */
type LocalRun = {
  readonly sessionID: string
  /** Whether this run has full Code Mode, the only mode a planned handoff saves. */
  readonly full: boolean
  /** The execute call that started the run, so a job can tell its script was saved. */
  readonly callID: string
  /** The execute call's context, kept for cancelling a snapshot with no run left in this process. */
  readonly context: ToolContext
  /** Absent for code that failed to compile, which has nothing to suspend. */
  readonly program?: CodeMode.Program<RunServices, unknown>
  // Undefined once the run was suspended.
  readonly fiber: Fiber.Fiber<Settled | undefined, Error>
  readonly state: () => RunState
  /** Stops the durable calls a saved state still had running, through the registry. */
  readonly cancelInner: (state: RunState, context: ToolContext) => Effect.Effect<void>
  /** Set while a suspend saves the run; done once the save ended, whether or not it wrote a snapshot. */
  saving?: Deferred.Deferred<void>
  /** Set when a save stopped the run without writing its snapshot. */
  unsaved?: boolean
}

// Runs, saved snapshots and detached waiters are process-global: one server runs per process, so they belong to this
// server alone and die with it.
const runs = new Map<string, LocalRun>()

const forget = (runID: string, run: LocalRun) => {
  if (runs.get(runID) === run) runs.delete(runID)
}

/** What a saved run needs to be cancelled later, after its run has left this process. */
type SavedRun = {
  readonly callID: string
  readonly context: ToolContext
  readonly cancelInner: (state: RunState, context: ToolContext) => Effect.Effect<void>
}

// Runs whose snapshots were written for the next server, by run ID with the call that started each. A wait that resumes
// one, or a cancel, takes it out again.
const savedRuns = new Map<string, SavedRun>()

/** Whether the run an execute call started was saved for the next server. */
export const wasSaved = (callID: string) => Array.from(savedRuns.values()).some((run) => run.callID === callID)

/** Whether the run with this ID was saved for the next server. */
export const savedRun = (runID: string) => savedRuns.has(runID)

const forgetSaved = (runID: string) => void savedRuns.delete(runID)

// No new full script starts until a planned handoff's signal expires, which it might still complete.
let restartingUntil = 0

/** Stops new full Code Mode scripts from starting, so none begins after a handoff's save pass. */
export const blockStarts: Effect.Effect<void> = Clock.currentTimeMillis.pipe(
  Effect.map((now) => {
    restartingUntil = now + Duration.toMillis(ServerHandoff.TTL)
  }),
)

/** Allows script starts again when a handoff failed; the old server keeps serving. */
export const unblockStarts: Effect.Effect<void> = Effect.sync(() => {
  restartingUntil = 0
})

// The data of waits that saw their run suspend: that waiter's cancel must keep the snapshot a later wait resumes.
const detached = new WeakSet<RunData>()

export const RunState = Schema.Struct({
  toolCalls: Schema.Array(ExecuteCall),
  // Each call's row by its key, so a call resumed after a suspend settles the row it had.
  rows: Schema.Record(Schema.String, Schema.Number),
  files: Schema.Array(Schema.Struct({ index: Schema.Number, files: Schema.Array(ExecuteFile) })),
  callIndex: Schema.Number,
  // Each durable call's output-file index, input, name and started work, taken when it starts. A run no process can
  // resume cancels the work whose start returned data.
  durable: Schema.Record(
    Schema.String,
    Schema.Struct({
      index: Schema.Number,
      input: Schema.Json,
      name: Schema.String,
      data: Schema.optionalKey(Schema.Json),
    }),
  ),
  // Each unsettled call's before-hook outcome by its key, so an idempotent call run again on resume fires the hook once.
  before: Schema.Record(Schema.String, Schema.Struct({ callID: CallID, tool: Schema.String, input: Schema.Json })),
  diffs: CodeModeDiffs.State,
})
export type RunState = typeof RunState.Type
const decodeRunState = Schema.decodeUnknownOption(RunState)

const RunData = Schema.Struct({ runID: Schema.String })
type RunData = typeof RunData.Type

/** A snapshot is resumed only by the exact build that saved it. */
const fingerprint = Effect.map(Effect.serviceOption(App.Service), (app) =>
  Option.isSome(app) ? app.value.version : "unknown",
)

const lost = (runID: string) =>
  new ToolError({ message: `Script ${runID} was lost: its saved state is gone or from another OpenCode build.` })

/** A saved run this build can resume. */
export type Resumable = {
  readonly saved: CodeModeSnapshots.Saved
  readonly state: RunState
}

/** Stops the inner durable work a saved run still had in flight. */
export const cancelWork = (input: {
  readonly state: RunState
  readonly context: ToolContext
  readonly tools: ReadonlyMap<string, Info>
  readonly durable: Durable | undefined
}): Effect.Effect<void> => {
  const durable = input.durable
  if (durable === undefined) return Effect.void
  return Effect.forEach(
    Object.values(input.state.durable),
    (call) => {
      const tool = input.tools.get(call.name)
      if (call.data === undefined || tool === undefined) return Effect.void
      return durable
        .cancel(call.name, tool, call.data, { ...input.context, codemode: true })
        .pipe(Effect.provideService(Parent, input.context.id), Effect.ignoreCause)
    },
    { discard: true },
  )
}

/** Interrupts a run still registered in this process, when it belongs to `sessionID`. */
export const cancelLive = (runID: string, sessionID: string): Effect.Effect<void> =>
  Effect.gen(function* () {
    const local = runs.get(runID)
    if (local === undefined || local.sessionID !== sessionID) return
    yield* Fiber.interrupt(local.fiber)
    // A suspend saving the run finishes first, so its snapshot can be removed by the caller.
    if (local.saving !== undefined) yield* Deferred.await(local.saving)
    forget(runID, local)
  })

type CancelWork = (state: RunState, context: ToolContext) => Effect.Effect<void, unknown>

/**
 * Reads and checks the snapshot `runID` may resume: this build's, for this session and run. A snapshot this build
 * can't resume is discarded through `cancel` and removed. Another session's snapshot is left for its own caller.
 * None when there is no snapshot to resume.
 */
export const read = (input: {
  readonly store: CodeModeSnapshots.Interface
  readonly runID: string
  readonly sessionID: string
  readonly version: string
  readonly context: ToolContext
  readonly cancel: CancelWork
}) =>
  Effect.gen(function* () {
    const saved = yield* input.store.read(input.runID)
    if (Option.isNone(saved)) return Option.none<Resumable>()
    const header = saved.value.header
    // Another run's or session's snapshot belongs to its own caller: leave it, and the work it has running, alone.
    if (header.runID !== input.runID || header.sessionID !== input.sessionID) {
      yield* Effect.logDebug("Code Mode snapshot belongs to another run", {
        runID: input.runID,
        sessionID: input.sessionID,
        snapshotRunID: header.runID,
        snapshotSessionID: header.sessionID,
      })
      return Option.none<Resumable>()
    }
    const decoded = decodeRunState(header.state)
    if (Option.isNone(decoded) || header.fingerprint !== input.version) {
      yield* Effect.logDebug("Code Mode snapshot cannot be resumed by this server", {
        runID: input.runID,
        sessionID: input.sessionID,
        snapshotSessionID: header.sessionID,
        snapshotVersion: header.fingerprint,
        version: input.version,
      })
      // The state was decoded from the only read, so discarding it needs no second one.
      if (Option.isSome(decoded)) yield* input.cancel(decoded.value, input.context).pipe(Effect.ignoreCause)
      yield* input.store.remove(input.runID)
      return Option.none<Resumable>()
    }
    return Option.some({ saved: saved.value, state: decoded.value })
  })

/**
 * Saves a running execute call to the snapshot store and ends it here without cancelling its work, so a later `wait`
 * resumes it. Fails, leaving the run running, while it is in a host call that can't be detached. A failed snapshot
 * write (`TooLargeError`/`WriteError`) also stops the run, and reports false: nothing was saved, so its call cancels
 * it like any other unsaved run. False when the run isn't in this process or already ended.
 */
export const suspend: (
  runID: string,
) => Effect.Effect<
  boolean,
  InstanceType<typeof CodeMode.SuspendError> | CodeModeSnapshots.TooLargeError | CodeModeSnapshots.WriteError,
  CodeModeSnapshots.Service
> = Effect.fn("CodeModeTool.suspend")(function* (runID: string) {
  const run = runs.get(runID)
  const program = run?.program
  if (run === undefined || program === undefined || run.saving !== undefined) return false
  const store = yield* CodeModeSnapshots.Service
  const version = yield* fingerprint
  const saving = yield* Deferred.make<void>()
  // Uninterruptible, so a waiter or cancel blocked on `saving` always learns how the save ended.
  const saved = yield* Effect.uninterruptible(
    Effect.gen(function* () {
      // Set before the run stops, so its waiter learns whether it was saved.
      run.saving = saving
      const outcome = yield* program.suspend()
      if (outcome.ok !== "suspended") return false
      const written = yield* Effect.exit(
        store.write(
          runID,
          {
            fingerprint: version,
            runID,
            sessionID: run.sessionID,
            state: Schema.encodeSync(RunState)(run.state()) as Schema.Json,
          },
          CodeMode.toBytes(outcome.state),
        ),
      )
      if (Exit.isFailure(written)) run.unsaved = true
      else savedRuns.set(runID, { callID: run.callID, context: run.context, cancelInner: run.cancelInner })
      forget(runID, run)
      yield* Deferred.succeed(saving, undefined)
      return Exit.isSuccess(written)
    }).pipe(
      // However the save ends, nothing is left blocked on it.
      Effect.ensuring(
        Effect.suspend(() => {
          if (run.saving === saving) run.saving = undefined
          return Deferred.succeed(saving, undefined)
        }),
      ),
    ),
  )
  yield* Fiber.await(run.fiber)
  return saved
})

/**
 * Ends a run here, stops the durable calls a saved state still had running, and removes its snapshot. `caller` is the
 * call cancelling it, if any: a snapshot from another session is left alone. A run saved for the next server is left by
 * its waiter instead.
 */
const cancelRun = (runID: string, caller?: ToolContext) =>
  Effect.gen(function* () {
    const savedBefore = savedRuns.get(runID)
    forgetSaved(runID)
    const local = runs.get(runID)
    if (local !== undefined) {
      yield* Fiber.interrupt(local.fiber)
      // A suspend saving the run finishes first, so the snapshot it writes is seen below.
      if (local.saving !== undefined) yield* Deferred.await(local.saving)
      forget(runID, local)
    }
    // The save may have ended while this waited for it; its record was written before it resolved.
    const record = savedRuns.get(runID) ?? savedBefore
    forgetSaved(runID)
    const store = yield* Effect.serviceOption(CodeModeSnapshots.Service)
    if (Option.isNone(store)) return
    const saved = yield* store.value.read(runID)
    if (Option.isSome(saved)) {
      const header = saved.value.header
      const owner = caller?.sessionID ?? record?.context.sessionID
      // Another run's or session's snapshot belongs to its own caller, so leave it and its work alone.
      if (header.runID !== runID || owner === undefined || header.sessionID !== owner) return
      if (record !== undefined) {
        const state = decodeRunState(header.state)
        if (Option.isSome(state)) yield* record.cancelInner(state.value, record.context)
      }
    }
    yield* store.value.remove(runID)
  })

/** Whether a full Code Mode run is in this process, so a handoff has scripts to save. */
export const hasFullRuns: Effect.Effect<boolean> = Effect.sync(() =>
  Array.from(runs.values()).some((run) => run.full && run.program !== undefined),
)

/** The handoff's save pass gets one attempt per run and stays inside the client's request budget. */
const SUSPEND_BUDGET = Duration.millis(1_500)

/**
 * Suspends every local full Code Mode run for a planned handoff, with one save attempt per run. Returns the runs left
 * unsaved (a call that can't be detached, or a failed write); they are cancelled with their inner work by their
 * callers. Without the snapshot store, or with full Code Mode off, it does nothing.
 */
export const suspendAll: Effect.Effect<ReadonlyArray<string>> = Effect.gen(function* () {
  const store = yield* Effect.serviceOption(CodeModeSnapshots.Service)
  if (Option.isNone(store)) return []
  const candidates = Array.from(runs).filter(([, run]) => run.full && run.program !== undefined)
  const unsaved: Array<string> = []
  const withinBudget = yield* Effect.forEach(
    candidates,
    ([runID, run]) =>
      Effect.gen(function* () {
        const exit = yield* Effect.exit(
          suspend(runID).pipe(Effect.provideService(CodeModeSnapshots.Service, store.value)),
        )
        if (Exit.isFailure(exit)) {
          if (!Cause.hasInterrupts(exit.cause)) unsaved.push(runID)
          return
        }
        // A save that stopped the run without writing it is unsaved; a run that had already ended is not.
        if (exit.value === false && run.unsaved === true) unsaved.push(runID)
      }),
    { concurrency: "unbounded" },
  ).pipe(Effect.timeoutOption(SUSPEND_BUDGET))
  // A save the budget interrupted may still be writing: report whatever is not saved when the pass ends.
  if (Option.isNone(withinBudget)) return candidates.map(([runID]) => runID).filter((runID) => !savedRuns.has(runID))
  return unsaved
})

// Jobs whose scripts were saved wait here for a failed handoff to release them; a successful one leaves them to the
// next server, so they are never settled here.
const parked = new Map<string, Deferred.Deferred<void>>()

/** Parks a saved script's job until a failed handoff releases it to settle cancelled. */
export const parkSaved = (runID: string): Effect.Effect<void> => {
  if (!savedRuns.has(runID)) return Effect.void
  const release = Deferred.makeUnsafe<void>()
  parked.set(runID, release)
  return Deferred.await(release)
}

/** Cancels the runs a failed handoff saved, removing their snapshots so they end interrupted instead of resuming. */
export const cancelSaved: Effect.Effect<void> = Effect.gen(function* () {
  yield* Effect.forEach(Array.from(savedRuns.keys()), (runID) => cancelRun(runID).pipe(Effect.ignoreCause), {
    concurrency: "unbounded",
  })
  const waiting = Array.from(parked.values())
  parked.clear()
  yield* Effect.forEach(waiting, (release) => Deferred.succeed(release, undefined), { discard: true })
})

export const create = (
  inventory: Inventory,
  mode: Mode,
  executeTool: (
    name: string,
    tool: Info,
    input: unknown,
    context: ToolContext & { readonly before?: Before },
  ) => Effect.Effect<Result, Error>,
  permission: Permission.Interface,
  /** The session's services, which full Code Mode's `path` and `Bun` globals act through. */
  services?: Context.Context<Services>,
  /** What `opencode://` fetch sends requests through. Without it, `opencode://` fails as unavailable. */
  api?: Context.Context<Api>,
  /** What runs agent() and llm() with `mode.agents`. */
  agents?: Context.Context<Agents>,
  /** The registry's runner for durable tools; without it, calling one fails. */
  durable?: Durable,
) => {
  // Stops the inner durable work a saved run still had in flight, as its own abort would: through the registry runner,
  // so the tool's cancel runs with the call's ID and span. A failure is dropped, since the run is gone either way.
  const cancelSaved = (state: RunState, context: ToolContext) =>
    cancelWork({ state, context, tools: inventory.tools, durable })

  // Runs a program, or a saved one resumed with its rows, in a fiber of its own that outlives the call that started it.
  const launch = <E>(runID: string, context: ToolContext, run: CodeMode.Program<RunServices, E>, restored?: RunState) =>
    Effect.gen(function* () {
      const callIndex = yield* Ref.make(restored?.callIndex ?? 0)
      const files = yield* Ref.make<Array<CollectedFiles>>(
        restored?.files.map((item) => ({ index: item.index, files: item.files.slice() })) ?? [],
      )
      // Changed only under the lock; each publish and the result take a copy.
      const calls: Array<ExecuteCall> = restored?.toolCalls.slice() ?? []
      const keys = new Map(Object.entries(restored?.rows ?? {}))
      const durableCalls = new Map(Object.entries(restored?.durable ?? {}))
      // Each call's before-hook outcome by key, so a call run again on resume fires the hook once and keeps its input.
      const beforeCalls = new Map(Object.entries(restored?.before ?? {}))
      // Durable calls whose wait settled, until the program takes the result. A suspend drops it, and the resumed
      // run waits again, so a result is recorded only then.
      const settledCalls = new Map<string, { name: string; input: unknown; index: number; result: Result }>()
      const lock = Semaphore.makeUnsafe(1)
      // Each update replaces the last, so send at most one per 100 ms; a trailing one carries the latest rows.
      // A success drops a pending one when the scope closes, since the result carries the final rows.
      const scope = yield* Scope.make()
      const publishedAt = yield* Ref.make(Number.NEGATIVE_INFINITY)
      const trailing = yield* Ref.make(false)
      const publish = Effect.gen(function* () {
        yield* Ref.set(trailing, false)
        yield* Ref.set(publishedAt, yield* Clock.currentTimeMillis)
        const changed = diffs.files()
        yield* context.progress({
          toolCalls: calls.slice(),
          ...(changed.length > 0 ? { files: changed } : {}),
        })
      })
      const record = (update: (items: Array<ExecuteCall>) => void) =>
        lock.withPermit(
          Effect.gen(function* () {
            update(calls)
            if (yield* Ref.get(trailing)) return
            const wait = (yield* Ref.get(publishedAt)) + 100 - (yield* Clock.currentTimeMillis)
            if (wait <= 0) return yield* publish
            yield* Ref.set(trailing, true)
            yield* Effect.sleep(wait).pipe(Effect.andThen(lock.withPermit(publish)), Effect.forkIn(scope))
          }),
        )
      // The files the program changes, shown under the call as it runs and when it ends in the foreground. A failed
      // or stopped one keeps them too, since they really changed.
      const diffs = CodeModeDiffs.make(
        record(() => {}),
        restored?.diffs,
      )
      // Durable phases run as nested calls of the execute call. The registry's runner sets their ID, progress and
      // cancel itself, so only the execute call's context is passed on.
      const durableContext = { ...context, codemode: true }
      const collect = (index: number, executed: Result) => {
        const outputFileParts = outputFiles(resultContent(executed))
        return outputFileParts.length > 0
          ? Ref.update(files, (items) => [...items, { index, files: outputFileParts }])
          : Effect.void
      }
      const settled = Effect.gen(function* () {
        const executed = yield* run.run().pipe(
          // Only a resume fails: the saved state can't be continued in this runtime, so its inner work is stopped.
          Effect.catch((error) =>
            error instanceof CodeMode.SnapshotError
              ? Effect.andThen(
                  restored === undefined ? Effect.void : cancelSaved(restored, context),
                  Effect.fail(lost(runID)),
                )
              : Effect.die(error),
          ),
          Effect.provideService(Run, {
            executeTool: (name, tool, input, callContext) =>
              Effect.gen(function* () {
                const index = yield* Ref.getAndUpdate(callIndex, (index) => index + 1)
                const key = callContext.key
                // A call run again after a suspend reuses its ID and the input its before hook produced.
                const recorded = callContext.again === true ? beforeCalls.get(key) : undefined
                // Its own ID, so plugin hooks and traces can tell the program's calls apart. It has no row, so
                // until the program ends its permission requests show on this call's.
                const id = recorded?.callID ?? CallID.make(`call_${Identifier.ascending()}`)
                yield* permission.nested(id, context.id).pipe(Scope.provide(scope))
                // The program sees the same failure text the model gets for a direct call.
                const call = executeTool(name, tool, input, {
                  ...context,
                  id,
                  codemode: true,
                  // Progress replaces the execute call's own, so an inner tool's updates would hide the call rows.
                  progress: () => Effect.void,
                  // A stop is the execute call's to handle: a nested call never fails it with its own error.
                  cancel: undefined,
                  before: {
                    ...(recorded === undefined ? {} : { recorded: { tool: recorded.tool, input: recorded.input } }),
                    record: (tool, input) => {
                      // Only an idempotent call runs again after a suspend, so only its outcome is worth keeping.
                      if (callContext.idempotent !== true) return
                      const value = jsonValue(input)
                      // A re-run can't restore a value JSON cannot hold, or one the round trip changes such as a Date,
                      // so it fires the hook again instead.
                      if (value === undefined || !isDeepStrictEqual(value, input)) return
                      beforeCalls.set(key, { callID: id, tool, input: value })
                    },
                  },
                }).pipe(
                  Effect.provideService(Parent, context.id),
                  Effect.mapError((error) => new ToolFailure({ message: toSessionError(error).message, error })),
                )
                // The name the program called, so a namespaced tool that happens to be named edit or write records nothing.
                const executed = yield* CodeModeDiffs.around(diffs, name, input, call).pipe(
                  // A suspend keeps the record for the call's re-run; any other end settles it.
                  Effect.onExit(() => {
                    if (callContext.suspending?.() !== true) beforeCalls.delete(key)
                    return Effect.void
                  }),
                )
                yield* collect(index, executed)
                return resultValue(executed)
              }),
            durable:
              durable === undefined
                ? undefined
                : {
                    // The call's output-file index, input and name are taken when it starts, and the data its start
                    // returned is added once it does, so a run that can't be resumed can cancel the work.
                    start: (name, tool, input, key) =>
                      Effect.gen(function* () {
                        const index = yield* Ref.getAndUpdate(callIndex, (index) => index + 1)
                        const call = { index, input: jsonClone(input), name }
                        durableCalls.set(key, call)
                        return yield* durable.start(name, tool, input, durableContext).pipe(
                          Effect.tap((data) => Effect.sync(() => durableCalls.set(key, { ...call, data }))),
                          Effect.tapError(() => Effect.sync(() => durableCalls.delete(key))),
                          Effect.provideService(Parent, context.id),
                          Effect.mapError(
                            (error) => new ToolFailure({ message: toSessionError(error).message, error }),
                          ),
                        )
                      }),
                    wait: (name, tool, data, key) =>
                      Effect.gen(function* () {
                        const started = durableCalls.get(key)
                        const index = started?.index ?? (yield* Ref.getAndUpdate(callIndex, (index) => index + 1))
                        const waited = yield* durable.wait(name, tool, data, durableContext).pipe(
                          Effect.provideService(Parent, context.id),
                          Effect.mapError(
                            (error) => new ToolFailure({ message: toSessionError(error).message, error }),
                          ),
                        )
                        settledCalls.set(key, { name, input: started?.input, index, result: waited })
                        return resultValue(waited)
                      }),
                    cancel: (name, tool, data) =>
                      durable.cancel(name, tool, data, durableContext).pipe(Effect.provideService(Parent, context.id)),
                  },
            hooks: durableHooks(progressHooks(record, keys), (call, result) =>
              Effect.gen(function* () {
                const settled = settledCalls.get(call.key)
                settledCalls.delete(call.key)
                // A suspend interrupts the wait, and the saved run still needs the call's entry and data.
                if (result.status !== "interrupted") durableCalls.delete(call.key)
                if (settled === undefined || result.status !== "success") return
                // The name the program called, so a namespaced tool that happens to be named edit or write records nothing.
                yield* CodeModeDiffs.around(diffs, settled.name, settled.input, Effect.succeed(settled.result))
                yield* collect(settled.index, settled.result)
              }),
            ),
          }),
          // A failed or interrupted call keeps its last progress, so send pending rows before it settles.
          Effect.onError(() =>
            lock.withPermit(Ref.get(trailing).pipe(Effect.flatMap((pending) => (pending ? publish : Effect.void)))),
          ),
          // Readers outlive the fetch call that returned them, up to the end of this program's scope.
          Effect.provide(yield* executionServices(context, permission, mode, services, api, agents, runID)),
          Effect.provideService(CodeModeDiffs.Service, diffs),
        )
        if (executed.ok === "suspended") return undefined
        const toolCalls = calls.slice()
        const collected = (yield* Ref.get(files))
          .toSorted((left, right) => left.index - right.index)
          .flatMap((item) => item.files)
        const output = formatResult(executed, toolCalls)
        const value: typeof ExecuteOutput.Type = {
          output,
          toolCalls,
          files: collected,
          ...(executed.ok ? {} : { error: true }),
        }
        const content: Array<Content> = [
          { type: "text", text: value.output },
          ...value.files.map((file) => ({
            type: "file" as const,
            uri: `data:${file.mime};base64,${file.data}`,
            mime: file.mime,
            ...(file.name === undefined ? {} : { name: file.name }),
          })),
        ]
        const changed = diffs.files()
        const metadata: Metadata = {
          toolCalls: value.toolCalls,
          ...(value.error ? { error: true } : {}),
          ...(changed.length > 0 ? { files: changed } : {}),
        }
        return { output: value, content, metadata }
      }).pipe(Scope.provide(scope), Effect.ensuring(Scope.close(scope, Exit.void)))
      const state = () => ({
        toolCalls: calls.slice(),
        rows: Object.fromEntries(keys),
        files: Ref.getUnsafe(files),
        callIndex: Ref.getUnsafe(callIndex),
        durable: Object.fromEntries(durableCalls),
        before: Object.fromEntries(beforeCalls),
        diffs: diffs.state(),
      })
      // The run stays registered after it ends, until its waiter, a cancel or a suspend takes it.
      const local: LocalRun = {
        sessionID: context.sessionID,
        full: mode.full,
        callID: context.id,
        context,
        program: run,
        fiber: yield* Effect.forkDetach(settled),
        state,
        cancelInner: cancelSaved,
      }
      runs.set(runID, local)
      return local
    })

  const join = (runID: string, local: LocalRun, data: RunData): Effect.Effect<Settled, Error> =>
    Effect.flatMap(Fiber.await(local.fiber), (exit) =>
      Effect.gen(function* () {
        if (Exit.isSuccess(exit) && exit.value === undefined) {
          // A save in progress finishes before its waiter learns whether there is a snapshot to leave.
          if (local.saving !== undefined) yield* Deferred.await(local.saving)
          // Suspended into the store: this waiter ends, and its cancel leaves the snapshot for a later wait. A run
          // whose save failed is unsaved, so a cancel ends it like any other.
          if (savedRuns.has(runID)) detached.add(data)
          return yield* Effect.interrupt
        }
        forget(runID, local)
        return yield* exit as Exit.Exit<Settled, Error>
      }),
    )

  // Settles the run here, or resumes it from its snapshot in this fresh process. A caller that already read and
  // validated the snapshot passes it along, so a resume reads its file once.
  const waitSaved = (data: RunData, context: ToolContext, known?: Resumable): Effect.Effect<Settled, Error> =>
    Effect.gen(function* () {
      const runID = data.runID
      detached.delete(data)
      const local = runs.get(runID)
      if (local !== undefined && local.sessionID === context.sessionID) return yield* join(runID, local, data)
      const store = yield* Effect.serviceOption(CodeModeSnapshots.Service)
      if (Option.isNone(store)) return yield* lost(runID)
      const saved =
        known === undefined
          ? yield* read({
              store: store.value,
              runID,
              sessionID: context.sessionID,
              version: yield* fingerprint,
              context,
              cancel: cancelSaved,
            })
          : Option.some(known)
      if (Option.isNone(saved)) return yield* lost(runID)
      // The read above yields, so another wait for this run may have resumed it first. Join that run instead of
      // launching a second copy of the script.
      const resumed = runs.get(runID)
      if (resumed !== undefined && resumed.sessionID === context.sessionID) return yield* join(runID, resumed, data)
      // Register the resumed run before the snapshot goes, so a restart between the two still finds one of them.
      const launched = yield* launch(
        runID,
        context,
        runtime(inventory).resume(saved.value.saved.bytes, { extensions: runExtensions(mode) }),
        saved.value.state,
      )
      // The snapshot is spent once resumed; a later suspend saves a new one.
      yield* store.value.remove(runID)
      forgetSaved(runID)
      return yield* join(runID, launched, data)
    })

  // Stops a run for real: its fiber here, and the snapshot a later wait would have resumed. A snapshot left here
  // belongs to a run no longer in this process, so the work its calls still had running is stopped as well. A caller
  // that already read and validated the snapshot passes it along, so a discard reads its file once.
  const cancelRun = (data: RunData, context: ToolContext, known?: Option.Option<Resumable>): Effect.Effect<void> =>
    Effect.gen(function* () {
      if (detached.has(data)) {
        detached.delete(data)
        return
      }
      forgetSaved(data.runID)
      yield* cancelLive(data.runID, context.sessionID)
      const store = yield* Effect.serviceOption(CodeModeSnapshots.Service)
      if (Option.isNone(store)) return
      // Another run's or session's snapshot belongs to its own caller, so leave it and its work alone. The build
      // fingerprint isn't checked, since another build may still know the tool: this is best effort.
      const belongs = (saved: CodeModeSnapshots.Saved) =>
        saved.header.runID === data.runID && saved.header.sessionID === context.sessionID
      if (known === undefined) {
        const saved = yield* store.value.read(data.runID)
        if (Option.isSome(saved)) {
          if (!belongs(saved.value)) return
          const state = decodeRunState(saved.value.header.state)
          if (Option.isSome(state)) yield* cancelSaved(state.value, context)
        }
      } else if (Option.isSome(known)) {
        if (!belongs(known.value.saved)) return
        yield* cancelSaved(known.value.state, context)
      }
      yield* store.value.remove(data.runID)
    })

  // Waits on a run whose snapshot the caller already read and validated.
  const resumeSaved = (saved: Resumable, data: RunData, context: ToolContext): Effect.Effect<Settled, Error> =>
    waitSaved(data, context, saved)

  // Start runs the program in this process; wait settles it, or resumes it from its snapshot in a fresh process.
  const phases: DurableExecute<CodeMode.Input, typeof ExecuteOutput, RunData> = durableExecute({
    start: ({ code }: CodeMode.Input, context) =>
      Effect.gen(function* () {
        if (mode.full && (yield* Clock.currentTimeMillis) < restartingUntil)
          return yield* new ToolError({
            message:
              "The server is restarting, so this Code Mode script was not started. Run it again after the restart.",
          })
        // Inside a Code Mode job the run is the job, so a handoff's snapshot is found again by its ID. Another
        // blocking job (a subagent, say) still gets a fresh run ID.
        const runID = (yield* CodeModeJob.RunID) ?? `cmr_${Identifier.ascending()}`
        const program = prepare(code)
        if (!program.ok) {
          const output = formatResult({ ok: false, error: program.error, toolCalls: [] }, [])
          runs.set(runID, {
            sessionID: context.sessionID,
            full: mode.full,
            callID: context.id,
            context,
            cancelInner: cancelSaved,
            fiber: yield* Effect.forkDetach(
              Effect.succeed<Settled>({
                output: { output, toolCalls: [], files: [], error: true as const },
                content: [{ type: "text" as const, text: output }],
                metadata: { toolCalls: [], error: true },
              }),
            ),
            state: () => ({
              toolCalls: [],
              rows: {},
              files: [],
              callIndex: 0,
              durable: {},
              before: {},
              diffs: CodeModeDiffs.make().state(),
            }),
          })
          return { runID }
        }
        yield* launch(
          runID,
          context,
          runtime(inventory).program(program.script, program.inputs && { inputs: program.inputs }, {
            extensions: runExtensions(mode),
            runId: runID,
          }),
        )
        return { runID }
      }),
    wait: waitSaved,
    cancel: cancelRun,
    // Only a snapshot the handoff wrote makes this run the next server's; a blocked call or a failed write is
    // cancelled here with its inner work.
    saved: (data: RunData) => savedRuns.has(data.runID),
  })

  const created = {
    name: "execute",
    description: description(mode.full),
    input: mode.full ? FullInput : CodeMode.Input,
    freeform: { type: "text", field: "code" },
    output: ExecuteOutput,
    // Typed by what wait settles, which the phases' generic result type widens.
    execute: Object.assign(
      (input: CodeMode.Input, context: ToolContext) => phases(input, context) as Effect.Effect<Settled, Error>,
      phases,
    ) as ((input: CodeMode.Input, context: ToolContext) => Effect.Effect<Settled, Error>) &
      DurableExecute<CodeMode.Input, typeof ExecuteOutput, RunData>,
  } satisfies Info
  return Object.assign(created, {
    // Reads the snapshot once and validates it for this build and session, discarding one it cannot resume.
    read: (input: {
      readonly store: CodeModeSnapshots.Interface
      readonly runID: string
      readonly sessionID: string
      readonly version: string
      readonly context: ToolContext
    }) => read({ ...input, cancel: cancelSaved }),
    // Waits on a snapshot the caller already read and validated.
    resume: resumeSaved,
  })
}

// A value as JSON, or undefined when JSON cannot hold it.
function jsonValue(value: unknown): Schema.Json | undefined {
  if (value === undefined) return undefined
  try {
    const text = JSON.stringify(value)
    return text === undefined ? undefined : JSON.parse(text)
  } catch {
    return undefined
  }
}

// A durable call's input is saved with a suspended run, so a value that isn't JSON is saved as null.
export function jsonClone(value: unknown): Schema.Json {
  return jsonValue(value) ?? null
}

// Runs `settle` when a call really ends: psychoscript skips `tool.after` for a call a suspend detached.
function durableHooks(
  hooks: CodeMode.Hooks,
  settle: (call: { readonly key: string }, result: CodeMode.CallResult) => Effect.Effect<void>,
): CodeMode.Hooks {
  const after = hooks["tool.after"]
  return {
    ...hooks,
    "tool.after": (call, result) => Effect.andThen(settle(call, result), after?.(call, result) ?? Effect.void),
  }
}

// Rows appear in start order; the same call object arrives at both hooks, so a call finds its row again.
// A call resumed after a suspend arrives as another object with the same key, and finds its row by the key.
function progressHooks(
  record: (update: (items: Array<ExecuteCall>) => void) => Effect.Effect<unknown>,
  keys: Map<string, number>,
) {
  const rows = new WeakMap<object, number>()
  const shown = { chars: 0 }
  const start = (call: { readonly key: string }, entry: ExecuteCall) =>
    record((items) => {
      const known = keys.get(call.key)
      if (known !== undefined && known < items.length) {
        rows.set(call, known)
        items[known] = { ...items[known], status: "running" }
        return
      }
      rows.set(call, items.length)
      keys.set(call.key, items.length)
      items.push(entry.input ? { ...entry, input: capInput(entry.input, shown) } : entry)
    })
  const settle = (call: { readonly key: string }, result: CodeMode.CallResult) => {
    const index = rows.get(call) ?? keys.get(call.key)
    if (index === undefined) return Effect.void
    return record((items) => {
      if (index >= items.length) return
      items[index] = { ...items[index], status: result.status === "success" ? "completed" : "error" }
    })
  }
  return {
    "tool.before": (call) => {
      const input = displayInput(call.input)
      return start(call, { tool: call.name, status: "running", ...(input ? { input } : {}) })
    },
    "tool.after": settle,
    // Only listed extension functions get a row; anything else stays out of the TUI.
    "extension.before": (call) => {
      switch (call.name) {
        case "fetch":
          return start(call, { tool: call.name, status: "running", input: CodeModeFetch.display(call.args) })
        case "agent":
        case "agent.start":
        case "llm":
          return start(call, {
            tool: call.name,
            status: "running",
            input: CodeModeAgents.display(call.name, call.args),
          })
        default:
          if (call.extension === "bun")
            return start(call, { status: "running", ...CodeModeBun.display(call.name, call.args) })
          return Effect.void
      }
    },
    "extension.after": settle,
  } satisfies CodeMode.Hooks
}

const isPinned = (registration: Info) => {
  const codemode = registration.options?.codemode
  const pinned = typeof codemode === "object" && codemode !== null ? codemode.pinned : undefined
  return (pinned ?? registration.options?.pinned) === true
}

export const catalog = (inventory: Inventory) => {
  const pinned = new Set(Array.from(inventory.tools.values()).filter(isPinned).map(qualifiedName))
  const root: CatalogNode = { children: new Map() }
  for (const namespace of inventory.namespaces?.values() ?? []) getNode(root, namespace.name).namespace = namespace
  for (const tool of runtime(inventory).catalog)
    getNode(root, tool.path).tool = {
      type: "tool",
      name: tool.path.split(".").at(-1) ?? tool.path,
      description: tool.description,
      // Rendered only for the tools the catalog shows.
      get signature() {
        return tool.signature
      },
      pinned: pinned.has(tool.path),
    }
  return {
    tools: renderCatalog(root),
  } satisfies CodeModeCatalog.Inventory
}

type CatalogNode = Node<CodeModeCatalog.Tool>

function renderCatalog(root: CatalogNode): ReadonlyArray<CodeModeCatalog.Tool | CodeModeCatalog.Namespace> {
  return Array.from(root.children)
    .toSorted(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
    .flatMap(([name, node]) => {
      const tools = renderCatalog(node)
      const namespace =
        node.namespace === undefined && tools.length === 0
          ? undefined
          : {
              type: "namespace" as const,
              name,
              ...(node.namespace?.description === undefined ? {} : { description: node.namespace.description }),
              tools,
            }
      if (node.tool === undefined) return namespace === undefined ? [] : [namespace]
      if (namespace === undefined) return [node.tool]
      return [node.tool, namespace]
    })
}

// Inventories are immutable snapshots, so tool definitions, schemas, and the search index are built
// once per inventory and shared by its catalog and every execution.
const runtimes = new WeakMap<Inventory, CodeMode.Runtime<RunServices>>()

function runtime(inventory: Inventory) {
  const cached = runtimes.get(inventory)
  if (cached) return cached
  const created = CodeMode.make({ tools: inventoryTools(inventory), extensions, hooks: runHooks })
  runtimes.set(inventory, created)
  return created
}

/**
 * Runs one program over `inventory` with no model step, binding `bindings` as outer globals.
 */
export const check = (
  inventory: Inventory,
  input: {
    readonly code: string
    readonly mode: Mode
    readonly bindings: Readonly<Record<string, CodeMode.DataValue>>
    readonly limits: CodeMode.ExecutionLimits
    readonly context: ToolContext
    readonly permission: Permission.Interface
    readonly services?: Context.Context<Services>
  },
  executeTool: (name: string, tool: Info, input: unknown) => Effect.Effect<Result, Error>,
  durable?: Durable,
) => {
  const program = prepare(input.code)
  if (!program.ok) return Effect.succeed<CodeMode.Result>({ ok: false, error: program.error, toolCalls: [] })
  // Durable phases run as nested calls of the execute call, failing as a direct call would.
  const context = { ...input.context, codemode: true }
  const phases: DurablePhases | undefined =
    durable === undefined
      ? undefined
      : {
          start: (name, tool, input) =>
            durable.start(name, tool, input, context).pipe(
              Effect.provideService(Parent, context.id),
              Effect.mapError((error) => new ToolFailure({ message: toSessionError(error).message, error })),
            ),
          wait: (name, tool, data) =>
            durable.wait(name, tool, data, context).pipe(
              Effect.provideService(Parent, context.id),
              Effect.mapError((error) => new ToolFailure({ message: toSessionError(error).message, error })),
              Effect.map(resultValue),
            ),
          cancel: (name, tool, data) =>
            durable.cancel(name, tool, data, context).pipe(Effect.provideService(Parent, context.id)),
        }
  return CodeMode.make({
    tools: inventoryTools(inventory),
    extensions,
    hooks: runHooks,
    limits: input.limits,
  })
    .execute(program.script, program.inputs ? { ...input.bindings, inputs: program.inputs } : input.bindings, {
      extensions: runExtensions(input.mode),
    })
    .pipe(
      Effect.provideService(Run, {
        executeTool: (name, tool, input) => executeTool(name, tool, input).pipe(Effect.map(resultValue)),
        durable: phases,
        hooks: {},
      }),
      (program) =>
        Effect.flatMap(executionServices(input.context, input.permission, input.mode, input.services), (services) =>
          Effect.provide(program, services),
        ),
      Effect.scoped,
    )
}

/** Whether a registered tool's Code Mode call may run again after a suspend. */
export const codeModeIdempotent = (tool: Info): boolean => {
  const codemode = tool.options?.codemode
  return (
    isIdempotent(tool.execute) || (typeof codemode === "object" && codemode !== null && codemode.idempotent === true)
  )
}

export function inventoryTools(inventory: Inventory) {
  // A path may carry namespace metadata, a callable tool, child tools, or all three.
  const root: ToolNode = { children: new Map() }
  for (const namespace of inventory.namespaces?.values() ?? []) getNode(root, namespace.name).namespace = namespace
  for (const [name, registration] of inventory.tools) {
    const codemode = registration.options?.codemode
    // Without Code Mode overrides, the Code Mode definition is the direct one.
    const child =
      (typeof codemode === "object" && codemode !== null ? undefined : inventory.definitions?.get(name)) ??
      definition(registration, true)
    const execute = (input: unknown, context: Tool.ToolContext) =>
      Run.use((run) => run.executeTool(name, registration, input, context))
    const idempotent = codeModeIdempotent(registration)
    const durable = durablePhases(registration.execute)
    // Without a registry runner there is nothing to start, settle or cancel the work through.
    const phase = <A>(run: (durable: DurablePhases) => Effect.Effect<A, unknown>) =>
      Run.use((service) =>
        service.durable === undefined
          ? Effect.fail(new globalThis.Error(`Durable tool "${name}" is not available in this runtime.`))
          : run(service.durable),
      )
    getNode(root, qualifiedName(registration)).tool = Tool.make({
      description: child.description,
      input: child.inputSchema,
      freeform: registration.freeform !== undefined,
      // JSON Schema, which Code Mode renders but does not check: Core has validated the result of the tool that ran,
      // and a plugin may have renamed the call to a tool with another output.
      output: child.outputSchema ?? { type: ["string", "null"] },
      // Durable work keeps running across a suspend and reconnects through its JSON data. An idempotent call may be
      // interrupted at a suspend and run again on resume with the same key.
      execute:
        durable !== undefined
          ? Tool.durable({
              start: (input, { key }) => phase((runner) => runner.start(name, registration, input, key)),
              wait: (data, { key }) => phase((runner) => runner.wait(name, registration, data, key)),
              cancel: (data) => phase((runner) => runner.cancel(name, registration, data)),
            })
          : idempotent
            ? Tool.idempotent(execute)
            : execute,
    })
  }
  return renderTools(root)
}

function resultContent(executed: Result) {
  return typeof executed.content === "string"
    ? [{ type: "text" as const, text: executed.content }]
    : (executed.content ?? [])
}

function resultValue(executed: Result) {
  if (executed.output !== undefined) return executed.output
  const text = resultContent(executed)
    .flatMap((part) => (part.type === "text" ? [part.text] : []))
    .join("\n")
  return text === "" ? null : text
}

const runHooks = {
  "tool.before": (call) => Run.use((run) => run.hooks["tool.before"]?.(call) ?? Effect.void),
  "tool.after": (call, result) => Run.use((run) => run.hooks["tool.after"]?.(call, result) ?? Effect.void),
  "extension.before": (call) => Run.use((run) => run.hooks["extension.before"]?.(call) ?? Effect.void),
  "extension.after": (call, result) => Run.use((run) => run.hooks["extension.after"]?.(call, result) ?? Effect.void),
} satisfies CodeMode.Hooks<Run>

function getNode<T>(root: Node<T>, path: string) {
  return path.split(".").reduce((parent, name) => {
    const child: Node<T> = parent.children.get(name) ?? { children: new Map() }
    parent.children.set(name, child)
    return child
  }, root)
}

function renderTools(root: ToolNode) {
  const callables = new Map<string, Tool.Tool<Run>>()
  const tools = renderChildren(root, [], callables)
  for (const [path, tool] of callables) tools[path] = tool
  return tools
}

function renderChildren(node: ToolNode, path: ReadonlyArray<string>, callables: Map<string, Tool.Tool<Run>>): Tools {
  return Object.fromEntries(
    Array.from(node.children).flatMap(([name, child]) => {
      const next = [...path, name]
      // A record cannot hold both a top-level tool and namespace under the same key.
      if (path.length === 0 && child.tool !== undefined && (child.namespace !== undefined || child.children.size > 0)) {
        const tools: Tools = {}
        flattenTools(child, next, tools)
        return Object.entries(tools)
      }
      return [[name, renderEntry(child, next, callables)]]
    }),
  )
}

function renderEntry(
  node: ToolNode,
  path: ReadonlyArray<string>,
  callables: Map<string, Tool.Tool<Run>>,
): Tools[string] {
  const tools = renderChildren(node, path, callables)
  // CodeMode merges this dotted tool path with the nested namespace entry.
  if (node.tool !== undefined && (node.namespace !== undefined || node.children.size > 0))
    callables.set(path.join("."), node.tool)
  if (node.namespace !== undefined)
    return Namespace.make({
      description: node.namespace.description,
      tools,
    })
  if (node.tool === undefined) return tools
  if (node.children.size === 0) return node.tool
  return tools
}

function flattenTools(node: ToolNode, path: ReadonlyArray<string>, tools: Tools) {
  if (node.tool !== undefined) tools[path.join(".")] = node.tool
  for (const [name, child] of node.children) flattenTools(child, [...path, name], tools)
}

/** An inventory tool and its registry ID, by registry ID or by the path a program calls it at (`opencode.session.search`). */
export const find = (inventory: Inventory, name: string) => {
  const registration = inventory.tools.get(name)
  if (registration) return { id: name, registration }
  const entry = Array.from(inventory.tools).find(([, item]) => qualifiedName(item) === name)
  return entry && { id: entry[0], registration: entry[1] }
}

export function qualifiedName(registration: Info) {
  const normalized = normalizedName(registration)
  if (registration.options?.namespace === undefined) return normalized
  return `${registration.options.namespace}.${normalized}`
}

// Tool inputs arrive as parsed JSON, so the JSON value cast is a boundary fact.
function displayInput(input: unknown): Record<string, typeof Schema.Json.Type> | undefined {
  if (input === null || input === undefined) return
  if (typeof input !== "object" || Array.isArray(input)) return { input: input as typeof Schema.Json.Type }
  if (Object.keys(input).length === 0) return
  return input as Record<string, typeof Schema.Json.Type>
}

// Rows are display only, since the tools already got the full input: each string keeps a head, and once one script's
// rows hold the budget, long strings keep a short preview.
const ROW_STRING_CHARS = 16_000
const ROW_BUDGET_CHARS = 1_000_000
const ROW_PREVIEW_CHARS = 200

function capInput(input: Record<string, typeof Schema.Json.Type>, shown: { chars: number }) {
  const cap = (value: typeof Schema.Json.Type): typeof Schema.Json.Type => {
    if (typeof value === "string") {
      const limit = shown.chars < ROW_BUDGET_CHARS ? ROW_STRING_CHARS : ROW_PREVIEW_CHARS
      shown.chars += Math.min(value.length, limit)
      return value.length > limit ? `${value.slice(0, limit)}… [${value.length - limit} more chars]` : value
    }
    if (Array.isArray(value)) return value.map(cap)
    if (value !== null && typeof value === "object")
      return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, cap(item)]))
    return value
  }
  return Object.fromEntries(Object.entries(input).map(([key, value]) => [key, cap(value)]))
}

function formatResult(result: CodeMode.Result, calls: ReadonlyArray<ExecuteCall>) {
  const output = result.ok
    ? formatValue(result.value)
    : [
        result.error.message,
        ...(result.error.suggestions ?? []).filter((hint) => !result.error.message.includes(hint)),
        ...(result.error.kind === "ToolFailure" ? failedCall(calls) : []),
      ]
        .join("\n")
        .trim()
  const warnings =
    result.ok && result.warnings && result.warnings.length > 0
      ? `Warnings:\n${result.warnings.map((item) => `- [${item.kind}] ${item.message}`).join("\n")}`
      : undefined
  const logs = result.logs && result.logs.length > 0 ? `Logs:\n${result.logs.join("\n")}` : undefined
  // A program that only logs returns undefined (sent as null); a "null" line before its logs says nothing.
  const value = result.ok && result.value === null && (warnings || logs) ? undefined : output
  return [value, warnings, logs].filter((part) => part !== undefined && part !== "").join("\n\n")
}

// Which call failed and what already ran, since a script's earlier calls aren't undone. Only when one of several calls
// failed: the row is then the one that stopped the script, and a single call needs no pointing out.
function failedCall(calls: ReadonlyArray<ExecuteCall>) {
  const failed = calls.filter((call) => call.status === "error")
  if (failed.length !== 1 || calls.length < 2) return []
  const [call] = failed
  const input = JSON.stringify(call.input ?? {})
  const completed = calls.filter((call) => call.status === "completed").length
  return [
    "",
    `Failed call: ${call.tool}(${input.length > 300 ? `${TextBoundary.head(input, 300)}…` : input})`,
    ...(completed > 0 ? [`Other calls completed: ${completed}. A failed script doesn't undo them.`] : []),
  ]
}

// Compact JSON: indentation adds tokens on every later step without helping the model. Clients pretty-print it.
function formatValue(value: CodeMode.DataValue) {
  if (typeof value === "string") return value
  return JSON.stringify(value) ?? String(value)
}

function outputFiles(content: ReadonlyArray<Content>): Array<typeof ExecuteFile.Type> {
  return content.flatMap((part) => {
    if (part.type !== "file") return []
    const prefix = `data:${part.mime};base64,`
    if (!part.uri.startsWith(prefix)) return []
    return [
      {
        data: part.uri.slice(prefix.length),
        mime: part.mime,
        ...(part.name === undefined ? {} : { name: part.name }),
      },
    ]
  })
}

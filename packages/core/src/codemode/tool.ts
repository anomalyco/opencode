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
  Result as EffectResult,
  Schema,
  Scope,
  Semaphore,
} from "effect"
import type { SessionSchema } from "../session/schema.js"
import { toSessionError } from "../session/to-session-error.js"
import { QuestionTool } from "../tool/plugin/question.js"
import { definition, normalizedName } from "../tool/runtime.js"
import { Environment } from "../environment/index.js"
import { FileAccess } from "../file-access.js"
import { FileMutation } from "../file-mutation.js"
import { FileWrite } from "../file-write.js"
import type { Flag } from "../flag.js"
import { Form } from "../form.js"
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
import { CodeModeJobRun } from "./job-run.js"
import { ServerHandoff } from "./handoff-signal.js"
import { CodeModeInputBlocks } from "./input-blocks.js"
import { CodeModePropose } from "./propose.js"
import { ProposeMacro } from "./propose-macro.js"
import type { Database } from "../database/database.js"
import { CodeModeRepl } from "./repl.js"
import { CodeModeSh } from "./sh.js"
import { CodeModeSnapshots } from "./snapshots.js"

const ExecuteFile = Schema.Struct({
  data: Schema.String,
  mime: Schema.String,
  name: Schema.optionalKey(Schema.String),
})

const ExecuteCall = Schema.Struct({
  tool: Schema.String,
  status: Schema.Literals(["running", "completed", "error", "interrupted"]),
  input: Schema.optionalKey(Schema.Record(Schema.String, Schema.Json)),
  // The call's own metadata, so the app shows the row as it would the call made directly (an MCP App view, say).
  metadata: Schema.optionalKey(Schema.Record(Schema.String, Schema.Json)),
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
 * `cancel` stops it on a real abort. `grants` are the permission rules an approved propose block gives this one call.
 */
export type Durable = {
  readonly start: (
    name: string,
    tool: Info,
    input: unknown,
    context: ToolContext,
    grants?: Permission.Ruleset,
  ) => Effect.Effect<Schema.Json, Error>
  readonly wait: (
    name: string,
    tool: Info,
    data: Schema.Json,
    context: ToolContext,
    grants?: Permission.Ruleset,
  ) => Effect.Effect<Result, Error>
  readonly cancel: (name: string, tool: Info, data: Schema.Json, context: ToolContext) => Effect.Effect<void, unknown>
}

// What a runtime needs from a durable tool call; each phase gets the call's context from the execute call.
type DurablePhases = {
  readonly start: (
    name: string,
    tool: Info,
    input: unknown,
    call: Tool.ToolContext,
  ) => Effect.Effect<Schema.Json, unknown>
  readonly wait: (
    name: string,
    tool: Info,
    data: Schema.Json,
    call: Tool.ToolContext,
  ) => Effect.Effect<unknown, unknown>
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
    readonly offers: (id: string) => boolean
  }
>()("@opencode/CodeModeTool/Run") {}

/** The `execute` call a script's tool calls run under. */
export const Parent = Context.Reference<CallID | undefined>("@opencode/CodeModeTool/Parent", {
  defaultValue: () => undefined,
})

/** Per-execution override for offered direct tools (e.g. post-hook `input.definitions`). */
export const DirectOffers = Context.Reference<((id: string) => boolean) | undefined>(
  "@opencode/CodeModeTool/DirectOffers",
  { defaultValue: () => undefined },
)

/**
 * How a request runs Code Mode, decided once by its caller: `full` (`full_codemode`) adds the `Bun` global
 * and the `timeout` and `background` inputs, `agents` (`codemode_agents`) adds agent() and llm().
 */
export type Mode = {
  readonly full: boolean
  readonly agents: boolean
  readonly repl?: boolean
  readonly subagent?: boolean
}

export const plain: Mode = { full: false, agents: false }

type Prepared =
  | { readonly ok: true; readonly script: CodeMode.Script; readonly inputs: Record<string, string> | undefined }
  | { readonly ok: false; readonly error: CodeMode.Diagnostic }

/**
 * The program `code` runs, its input blocks taken out and the rest compiled, or why it can't start. `propose` offers
 * `propose(spec, block)`; without it, a call to it is an error.
 */
export function prepare(code: string, options: { readonly propose: boolean } = { propose: false }): Prepared {
  const blocks = CodeModeInputBlocks.parse(code)
  if (!blocks.ok) return blocks
  const expanded = expand(blocks, options.propose)
  if (EffectResult.isFailure(expanded)) return { ok: false, error: expanded.failure }
  return prepareSource(blocks, expanded.success)
}

type Blocks = Extract<CodeModeInputBlocks.Parsed, { ok: true }>

const expand = (blocks: Blocks, enabled: boolean) =>
  ProposeMacro.expand(blocks.code, { enabled }).pipe(
    EffectResult.map((expanded) => expanded.code),
    EffectResult.mapError((error) => CodeModeInputBlocks.explain(blocks, error)),
  )

function prepareSource(blocks: Blocks, code: string): Prepared {
  const compiled = CodeMode.compile(code)
  if (!compiled.ok) return { ok: false, error: CodeModeInputBlocks.explain(blocks, compiled.error) }
  return { ok: true, script: compiled.value, inputs: blocks.inputs }
}

function bindings(
  sessionID: SessionSchema.ID,
  inputs: Record<string, string> | undefined,
  extra?: Readonly<Record<string, CodeMode.DataValue>>,
) {
  return { ...extra, sessionID, ...(inputs && { inputs }) }
}

/** The session's Location and file services, which a run with the experimental `Bun` global acts through. */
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
  readonly registry?: ReadonlyMap<string, Info>
  readonly namespaces?: ReadonlyMap<string, ToolNamespace>
  /** Each tool's registered direct definition, by registry ID. */
  readonly definitions?: ReadonlyMap<string, ToolDefinition>
}

const runExtensions = (mode: Mode) => [
  CodeModeFetch.extension,
  CodeModeSh.extension,
  // Whatever the flag, since a saved run needs the globals it started with.
  CodeModePropose.extension,
  ...(mode.full ? [CodeModeBun.extension] : []),
  ...(mode.agents ? [CodeModeAgents.extension] : []),
]
const extensions = runExtensions({ full: true, agents: true })

// CodeMode.warmup memoizes one process-wide promise on a scratch interpreter, so concurrent callers share it;
// `warmed` skips the Effect/Promise wrapper once that first run finishes.
let warmed = false
const warmup = CodeMode.warmup.pipe(
  Effect.ignoreCause,
  Effect.andThen(
    Effect.sync(() => {
      warmed = true
    }),
  ),
)

const executionServices = (
  context: ToolContext,
  permission: Permission.Interface,
  mode: Mode,
  services?: Context.Context<Services>,
  api?: Context.Context<Api>,
  agents?: CodeModeAgents.Interface,
  runID?: string,
) =>
  Effect.map(Effect.abortSignal, (signal) =>
    Context.add(
      Context.merge(
        (mode.full && services) || Context.empty(),
        api ?? Context.make(CodeModeApi.Service, CodeModeApi.unavailable),
      ),
      CodeModeAgents.Service,
      (mode.agents && agents) || CodeModeAgents.unavailable,
    ).pipe(
      Context.add(CodeModeExecution.Service, { ...context, signal, ...(runID === undefined ? {} : { runID }) }),
      Context.add(Permission.Service, permission),
    ),
  )

export const DEFAULT_TIMEOUT_MS = 2 * 60 * 1_000

/** Formats an `execute` foreground wait in milliseconds for tool copy and background receipts. */
export const formatTimeout = (ms: number) =>
  ms % 60_000 === 0 ? `${ms / 60_000} minute${ms === 60_000 ? "" : "s"}` : `${ms / 1000} seconds`

// Invariant model-facing guidance; the changing tool catalog is delivered through Instructions. With `full_codemode`,
// the runtime also has Bun's file APIs. Without `fetch`, the policy denies every `webfetch`, so HTTP isn't offered.
const description = (full: boolean, repl: boolean, fetch: boolean, propose: boolean) =>
  [
    full
      ? `Run JavaScript in a confined Code Mode runtime to work with files and data, script tool calls${fetch ? " and HTTP requests" : ""}, and compose results.`
      : `Run JavaScript in a confined Code Mode runtime to script tool calls${fetch ? " and HTTP requests" : ""} and compose their results.`,
    "Send plain JavaScript exactly as written: no code fence, JSON or other wrapper.",
    "The `sessionID` global is the calling session's ID.",
    repl
      ? "Persistent REPL: top-level variables, functions and classes persist across calls (redeclarable, no `globalThis` needed).\nReturned values and logs enter conversation context; variables stay in the REPL. Keep intermediate results in variables, process them programmatically, and return only what you need for the next decision. Inspect stored results in subsequent calls instead of repeating work."
      : "Each call is a fresh program; nothing carries over from earlier calls.",
    full
      ? fetch
        ? "Use `fetch` for HTTP requests, and `Bun.file`, `Bun.write`, and `Bun.Glob` instead of Node's `fs`. Imports and timers (`setTimeout`, sleep) aren't available; all other external access goes through `tools`."
        : "HTTP `fetch` is denied by permission policy. Use `Bun.file`, `Bun.write`, and `Bun.Glob` instead of Node's `fs`. Imports and timers (`setTimeout`, sleep) aren't available; all other external access goes through `tools`."
      : fetch
        ? "Use `fetch` for HTTP requests. Imports, direct filesystem access, and timers (`setTimeout`, sleep) aren't available; all other external access goes through `tools`."
        : "HTTP `fetch` is denied by permission policy. Imports, direct filesystem access, and timers (`setTimeout`, sleep) aren't available; all other external access goes through `tools`.",
    'Compose shell commands with the `sh` template tag, which returns a command string (it does not execute; pass it to `tools.shell({ command: sh`gh pr create --title ${title} ${draft ? ["--draft"] : []}` })`). It quotes each value for the shell as one argument, and an array as one argument per element, so don\'t put quotes around `${...}`.',
    ...(propose
      ? [
          "Use `await propose(spec, async (data) => { ... })` to ask the user to review and edit values before running a block of external or consequential tool calls.",
          'Pass `{ title, data, fields?, editable? }` as `spec`. `data` holds scalars, string lists, or lists of flat scalar rows (tables). Every key in `data` is read-only unless named in `editable` (top-level keys, a table key to allow row removal, or `"list.column"` for editable table cells). Optional `fields` entries `{ key, label?, kind?, options?, min?, max?, required?, help?, placeholder? }` customize display and validation (`kind`: `text`, `markdown`, `number`, `integer`, `boolean`, `select`, `multiselect`, `url`, `date`, `date-time`; `options`: `[{ value, label? }]`).',
          "The second argument must be a closed literal arrow function with one parameter: inside it, use only that parameter, JS built-ins, static `tools.<path>(...)` calls (such as `tools.shell({ command: sh`...` })`), and `sh` templates (no outer variables, `this`, `fetch`, `Bun`, `agent`, dynamic tool paths, or code strings). Put every input the block needs in `data`.",
          "Approving runs only that block with permission scoped to its listed tool calls and static `sh` command prefixes (never the rest of the script); rejecting ends the turn.",
        ]
      : []),
    'Inside `execute`, call only tools listed in the Code Mode catalog instructions or returned by `search`, via `tools` with their exact paths and signatures; ignore tools shown outside that catalog, which this runtime lacks. Don\'t infer or normalize names; keep bracket notation like `tools.<namespace>["tool-name"](input)`.',
    "Prefer an explicit `return`; if omitted, the final top-level expression becomes the result.",
    "Await every call whose completion matters; pending calls are interrupted when the script ends. Do as much as you can in one script: independent calls together with `Promise.allSettled`, dependent steps in order.",
    ...(full
      ? [
          `If a script is still running after its timeout (${formatTimeout(DEFAULT_TIMEOUT_MS)} by default), it moves to the background and keeps going; \`background: true\` starts it there. You will be notified when it finishes. Don't poll, sleep, or run it again.`,
          // Only described with full Code Mode, where scripts pass multi-line text to calls.
          `Put any multi-line text (a file body, patch, replacement, or command) in an input block at the top of \`code\` and read it as \`inputs.<name>\`. Nothing inside needs escaping. Pick a tag absent from the text and close with a line of just that tag, not a comment; for a trailing newline, leave an empty line before it.${repl ? " Input blocks only exist for the call that defines them and do not carry over." : ""}`,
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
    description: `Optional time in milliseconds to wait for the script before moving it to the background (default ${DEFAULT_TIMEOUT_MS}). The script keeps running in the background after that; it is never stopped. With \`background: true\` the call returns immediately instead.`,
  }),
  background: Schema.optionalKey(Schema.Boolean).annotate({
    description:
      "Start the script in the background and return its job ID at once, for work you don't need to wait on.",
  }),
})

type RunServices = Run | CodeModeExecution.Service | Permission.Service | CodeModeAgents.Service

type Settled = { output: typeof ExecuteOutput.Type; content: Array<Content>; metadata: Metadata }

/**
 * An execute call's run in this process, by run ID: live from its start until it is waited on, cancelled or
 * suspended, then saved while its snapshot waits for a wait or a failed handoff.
 */
type LiveRun = {
  readonly status: "live"
  readonly sessionID: SessionSchema.ID
  /** Whether this run has full Code Mode, the only mode a planned handoff saves. */
  readonly full: boolean
  /** Cancels this run through the execute call's own path, after it leaves this process. */
  readonly cancel: Effect.Effect<void>
  readonly program: CodeMode.Program<RunServices, unknown>
  readonly repl?: CodeModeRepl.Interface
  // Undefined once the run was suspended.
  readonly fiber: Fiber.Fiber<Settled | undefined, Error>
  readonly state: Effect.Effect<RunState>
  /** Set while a suspend saves the run; done once the save ended, whether or not it wrote a snapshot. */
  saving?: Deferred.Deferred<void>
}

/** A run whose snapshot was written for the next server, kept so a failed handoff can still cancel it. */
type SavedRun = {
  readonly status: "saved"
  readonly sessionID: SessionSchema.ID
  /** Discards it: stops the work its calls still had in flight and removes its snapshot. */
  readonly cancel: Effect.Effect<void>
  /** A job waiting for a failed handoff to release it; see `parkSaved`. */
  release?: Deferred.Deferred<void>
}

type RunEntry = LiveRun | SavedRun

// Runs, their snapshots and detached waiters are process-global: one server runs per process, so they belong to this
// server alone and die with it.
const runs = new Map<string, RunEntry>()

const forget = (runID: string, run: LiveRun) => {
  if (runs.get(runID) === run) runs.delete(runID)
}

/** Whether the run with this ID was saved for the next server. */
export const savedRun = (runID: string) => runs.get(runID)?.status === "saved"

// The data of waits that saw their run suspend: that waiter's cancel must keep the snapshot a later wait resumes.
const detached = new WeakSet<RunData>()

const RunState = Schema.Struct({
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
  // What the user approved in this run and the proposal cards still open. Optional, so a cancel still decodes older states.
  approvals: Schema.optionalKey(Schema.Record(Schema.String, CodeModePropose.Approval)),
  cards: Schema.optionalKey(Schema.Array(Form.ID)),
})
type RunState = typeof RunState.Type
const decodeRunState = Schema.decodeUnknownOption(RunState)

const RunData = Schema.Struct({
  runID: Schema.String,
  // A script that didn't compile has no run to wait on: start returns its error result in the data itself.
  failed: Schema.optionalKey(Schema.String),
})
type RunData = typeof RunData.Type

/**
 * The format of the run state saved beside a snapshot. Bump it on any change to the data a saved run holds: `RunState`
 * and the calls it records, `agent()`'s `AgentData`, any durable tool's start data, what a durable wait or cancel
 * expects to receive, or what the extensions expect on resume. psychoscript pins the program bytes to the engine build
 * that wrote them and refuses another's with a `SnapshotError`, so no OpenCode version check is needed and a run saved
 * before an update resumes after it. It does not pin OpenCode's host data: without a bump, old snapshots resume with
 * stale data. On the update that bumps it, the new build still cancels the old run's in-flight durable work by passing
 * the old saved data to the new cancel (when the old `RunState` still decodes), so cancel must accept the previous
 * shape; its errors are ignored, so the work could be left running.
 */
const RUN_STATE_FORMAT = "run-state/3"

const lost = (runID: string) =>
  new ToolError({
    message: `Script ${runID} was lost: its saved state is gone or can't be resumed by this OpenCode build.`,
  })

/** A saved run this build can resume. */
type Resumable = {
  readonly saved: CodeModeSnapshots.Saved
  readonly state: RunState
}

/** Stops the inner durable work a saved run still had in flight and removes its open proposal cards. */
const cancelWork = (input: {
  readonly state: RunState
  readonly context: ToolContext
  readonly tools: ReadonlyMap<string, Info>
  readonly durable: Durable | undefined
  readonly forms: Form.Interface | undefined
}): Effect.Effect<void> => {
  const forms = input.forms
  const cards =
    forms === undefined
      ? Effect.void
      : Effect.forEach(input.state.cards ?? [], (id) => forms.cancel(id).pipe(Effect.ignore), { discard: true })
  const durable = input.durable
  if (durable === undefined) return cards
  const phases = nestedPhases(durable, { ...input.context, codemode: true })
  const work = Effect.forEach(
    Object.values(input.state.durable),
    (call) => {
      const tool = input.tools.get(call.name)
      if (call.data === undefined || tool === undefined) return Effect.void
      return phases.cancel(call.name, tool, call.data).pipe(Effect.ignoreCause)
    },
    { discard: true },
  )
  return Effect.andThen(cards, work)
}

/**
 * Reads and checks the snapshot `runID` may resume: this build's, for this session and run. A snapshot this build
 * can't resume is discarded through `cancel` and removed. Another session's snapshot is left for its own caller.
 * None when there is no snapshot to resume.
 */
const read = (input: {
  readonly store: CodeModeSnapshots.Interface
  readonly runID: string
  readonly context: ToolContext
  readonly cancel: (state: RunState, context: ToolContext) => Effect.Effect<void, unknown>
}) =>
  Effect.gen(function* () {
    const sessionID = input.context.sessionID
    const saved = yield* input.store.read(input.runID)
    if (Option.isNone(saved)) return Option.none<Resumable>()
    const header = saved.value.header
    // Another run's or session's snapshot belongs to its own caller: leave it, and the work it has running, alone.
    if (header.runID !== input.runID || header.sessionID !== sessionID) {
      yield* Effect.logDebug("Code Mode snapshot belongs to another run", {
        runID: input.runID,
        sessionID,
        snapshotRunID: header.runID,
        snapshotSessionID: header.sessionID,
      })
      return Option.none<Resumable>()
    }
    const decoded = decodeRunState(header.state)
    if (Option.isNone(decoded) || header.fingerprint !== RUN_STATE_FORMAT) {
      yield* Effect.logDebug("Code Mode snapshot cannot be resumed by this server", {
        runID: input.runID,
        sessionID,
        snapshotRunID: header.runID,
        snapshotSessionID: header.sessionID,
        snapshotFormat: header.fingerprint,
        format: RUN_STATE_FORMAT,
      })
      // The state was decoded from the only read, so discarding it needs no second one.
      if (Option.isSome(decoded)) yield* input.cancel(decoded.value, input.context).pipe(Effect.ignoreCause)
      yield* input.store.remove(input.runID)
      return Option.none<Resumable>()
    }
    return Option.some({ saved: saved.value, state: decoded.value })
  })

/**
 * Discards a run: interrupts it here and lets a save it started finish, then stops the work its snapshot's calls
 * still had in flight and removes the snapshot. A snapshot with no run in this process is cancelled through the
 * given tools and runner. Another session's snapshot is left to its own caller.
 */
export const discard = (input: {
  readonly runID: string
  readonly context: ToolContext
  /** The store a snapshot from a previous process is read from; defaults to this context's. */
  readonly store?: CodeModeSnapshots.Interface
  /** The tools a snapshot's calls ran, whose inner work this process stops when it discards the snapshot. */
  readonly tools?: ReadonlyMap<string, Info>
  /** The registry's runner for durable tools, which cancels the saved calls. */
  readonly durable?: Durable
  /** Where the run's proposal cards are, so none stays open without it. */
  readonly forms?: Form.Interface
  /** Scoped REPL service when discarding a REPL run. */
  readonly repl?: CodeModeRepl.Interface
}): Effect.Effect<void> =>
  Effect.gen(function* () {
    const repl = input.repl ?? Option.getOrUndefined(yield* Effect.serviceOption(CodeModeRepl.Service))
    if (repl !== undefined) yield* repl.dropResumed(input.context.sessionID, input.runID)
    const live = runs.get(input.runID)
    if (live?.status === "live") {
      if (live.sessionID !== input.context.sessionID) return
      yield* Fiber.interrupt(live.fiber)
      // A suspend saving the run finishes first, so the snapshot it wrote is the one discarded below.
      if (live.saving !== undefined) yield* Deferred.await(live.saving)
      forget(input.runID, live)
    }
    const saved = runs.get(input.runID)
    if (saved?.status === "saved") {
      if (saved.sessionID !== input.context.sessionID) return
      runs.delete(input.runID)
    }
    const store = input.store ?? Option.getOrUndefined(yield* Effect.serviceOption(CodeModeSnapshots.Service))
    if (store === undefined) return
    const snapshot = yield* store.read(input.runID)
    if (Option.isNone(snapshot)) return
    // Another run's or session's snapshot belongs to its own caller. The run state format isn't checked, since
    // another format may still name the tool: this is best effort.
    if (snapshot.value.header.runID !== input.runID || snapshot.value.header.sessionID !== input.context.sessionID)
      return
    if (repl !== undefined && snapshot.value.header.repl !== false) {
      yield* repl.dropResumed(input.context.sessionID, input.runID, snapshot.value.bytes)
    }
    const state = decodeRunState(snapshot.value.header.state)
    if (Option.isSome(state) && input.tools !== undefined)
      yield* cancelWork({
        state: state.value,
        context: input.context,
        tools: input.tools,
        durable: input.durable,
        forms: input.forms,
      }).pipe(Effect.ignoreCause)
    yield* store.remove(input.runID)
  })

/**
 * Saves a running execute call to the snapshot store and ends it here without cancelling its work, so a later `wait`
 * resumes it. Fails, leaving the run running, while it is in a host call that can't be detached or holds a fetch
 * response whose body is still live. A failed snapshot write (`TooLargeError`/`WriteError`) also stops the run, and
 * reports false: nothing was saved, so its call cancels it like any other unsaved run. False when the run isn't in this
 * process or already ended.
 */
export const suspend: (
  runID: string,
) => Effect.Effect<
  boolean,
  InstanceType<typeof CodeMode.SuspendError> | CodeModeSnapshots.TooLargeError | CodeModeSnapshots.WriteError,
  CodeModeSnapshots.Service
> = Effect.fn("CodeModeTool.suspend")(function* (runID: string) {
  const run = runs.get(runID)
  if (run?.status !== "live" || run.saving !== undefined) return false
  const program = run.program
  const siblingIDs = run.repl?.activeRuns(run.sessionID, runID) ?? []
  const group: Array<readonly [string, LiveRun]> = [[runID, run]]
  for (const id of siblingIDs) {
    if (id === runID) continue
    const sibling = runs.get(id)
    if (sibling?.status === "live" && sibling.saving === undefined) group.push([id, sibling])
  }
  const store = yield* CodeModeSnapshots.Service
  const saving = yield* Deferred.make<void>()
  // Uninterruptible, so a waiter or cancel blocked on `saving` always learns how the save ended.
  const saved = yield* Effect.uninterruptible(
    Effect.gen(function* () {
      // Set on every live sibling sharing this REPL entry before the run stops so join() never discards one early.
      for (const [, entry] of group) entry.saving = saving
      // Fails while the state still reaches a fetch response with a live body, which a resumed run would find lost; the
      // run then ends interrupted at the restart instead.
      const outcome = yield* program.suspend()
      if (outcome.ok !== "suspended") return false
      const bytes = CodeMode.toBytes(outcome.state)
      const suspendedSession = outcome.state.header.session?.suspended === true
      const isReplGroup = group.length > 1 && suspendedSession
      const targets = isReplGroup ? group.filter(([id]) => outcome.state.header.session?.runIds?.includes(id)) : group
      const writtenRuns: Array<readonly [string, LiveRun]> = []
      let failed = false
      for (const [id, entry] of targets) {
        const written = yield* Effect.exit(
          store.write(
            id,
            {
              fingerprint: RUN_STATE_FORMAT,
              runID: id,
              sessionID: entry.sessionID,
              state: Schema.encodeSync(RunState)(yield* entry.state) as Schema.Json,
              repl: suspendedSession,
            },
            bytes,
          ),
        )
        if (Exit.isSuccess(written)) {
          writtenRuns.push([id, entry])
          continue
        }
        failed = true
        break
      }
      if (failed) {
        for (const [id] of writtenRuns) yield* store.remove(id).pipe(Effect.ignoreCause)
        for (const [id, entry] of targets) forget(id, entry)
        yield* Deferred.succeed(saving, undefined)
        return false
      }
      let primarySaved = false
      for (const [id, entry] of writtenRuns) {
        runs.set(id, { status: "saved", sessionID: entry.sessionID, cancel: entry.cancel })
        forget(id, entry)
        if (id === runID) primarySaved = true
      }
      yield* Deferred.succeed(saving, undefined)
      return primarySaved
    }).pipe(
      // However the save ends, nothing is left blocked on it.
      Effect.ensuring(
        Effect.suspend(() => {
          for (const [, entry] of group) if (entry.saving === saving) entry.saving = undefined
          return Deferred.succeed(saving, undefined)
        }),
      ),
    ),
  )
  yield* Fiber.await(run.fiber)
  return saved
})

/** The handoff's save pass gets one attempt per run and stays inside the client's request budget. */
const SUSPEND_BUDGET = Duration.millis(1_500)

/**
 * Suspends every local full Code Mode run for a planned handoff, with one save attempt per run. Returns whether there
 * was a full run to save, which leaves the daemon the rest of the client's request budget; the handoff begins its
 * signal before this, so no new full script starts during the pass. Without the snapshot store, it does nothing.
 */
export const suspendAll: Effect.Effect<boolean> = Effect.gen(function* () {
  const store = yield* Effect.serviceOption(CodeModeSnapshots.Service)
  if (Option.isNone(store)) return false
  const candidates = Array.from(runs).filter(([, run]) => run.status === "live" && run.full)
  yield* Effect.forEach(
    candidates,
    ([runID]) => Effect.exit(suspend(runID).pipe(Effect.provideService(CodeModeSnapshots.Service, store.value))),
    { concurrency: "unbounded" },
  ).pipe(Effect.timeoutOption(SUSPEND_BUDGET))
  return candidates.length > 0
})

/** Parks a saved script's job until a failed handoff releases it to settle cancelled. */
export const parkSaved = (runID: string): Effect.Effect<void> => {
  const saved = runs.get(runID)
  if (saved?.status !== "saved") return Effect.void
  const release = (saved.release ??= Deferred.makeUnsafe<void>())
  return Deferred.await(release)
}

/** Cancels the runs a failed handoff saved, removing their snapshots so they end interrupted instead of resuming. */
export const discardSaved: Effect.Effect<void> = Effect.gen(function* () {
  const saved = Array.from(runs.values()).filter((run): run is SavedRun => run.status === "saved")
  yield* Effect.forEach(saved, (run) => run.cancel.pipe(Effect.ignoreCause), { concurrency: "unbounded" })
  yield* Effect.forEach(
    saved.flatMap((run) => (run.release === undefined ? [] : [run.release])),
    (release) => Deferred.succeed(release, undefined),
    { discard: true },
  )
})

// A nested call runs as the execute call's child. The program sees the same failure text the model gets for a
// direct call.
const nestedCall = <A>(parentID: CallID, effect: Effect.Effect<A, Error>) =>
  effect.pipe(
    Effect.provideService(Parent, parentID),
    Effect.mapError(
      (error) => new ToolFailure({ message: toSessionError(error).message, error, metadata: error.metadata }),
    ),
  )

type Declined = Permission.DeclinedError | Permission.CancelledError | QuestionTool.CancelledError
type Stop = (defect: Declined) => Effect.Effect<never>

const isDeclined = (value: unknown): value is Declined =>
  value instanceof Permission.DeclinedError ||
  value instanceof Permission.CancelledError ||
  value instanceof QuestionTool.CancelledError

// Hands a permission the user declined, or a question they dismissed, to `stop`, which ends the whole execute call: Code
// Mode would turn the defect into an error the program can catch and go on from. A Promise plugin may rethrow it wrapped
// in a Tool.Error.
const stopping = <A, E, R>(effect: Effect.Effect<A, E, R>, stop: Stop) =>
  Effect.catchCause(effect, (cause) => {
    const declined = cause.reasons
      .map((reason) => {
        if (Cause.isDieReason(reason)) return reason.defect
        return Cause.isFailReason(reason) && reason.error instanceof ToolError ? reason.error.error : undefined
      })
      .find(isDeclined)
    return declined === undefined ? Effect.failCause(cause) : stop(declined)
  })

// `Bun` asks through the file services too, which hold a Permission service of their own.
const stoppingServices = (services: Context.Context<Services>, stop: Stop) => {
  const access = Context.getOption(services, FileAccess.Service)
  const write = Context.getOption(services, FileWrite.Service)
  return services.pipe(
    Option.isSome(access)
      ? Context.add(FileAccess.Service, {
          ...access.value,
          authorizeExternal: (...args) => stopping(access.value.authorizeExternal(...args), stop),
          authorizeRead: (...args) => stopping(access.value.authorizeRead(...args), stop),
        })
      : (value) => value,
    Option.isSome(write)
      ? Context.add(FileWrite.Service, {
          ...write.value,
          target: (...args) => stopping(write.value.target(...args), stop),
          authorize: (...args) => stopping(write.value.authorize(...args), stop),
          write: (...args) => stopping(write.value.write(...args), stop),
        })
      : (value) => value,
  )
}

// A durable tool's phases as nested calls of the execute call `context` runs under (already marked `codemode`).
const nestedPhases = (durable: Durable, context: ToolContext) => ({
  start: (name: string, tool: Info, input: unknown, grants?: Permission.Ruleset) =>
    nestedCall(context.id, durable.start(name, tool, input, context, grants)),
  wait: (name: string, tool: Info, data: Schema.Json, grants?: Permission.Ruleset) =>
    nestedCall(context.id, durable.wait(name, tool, data, context, grants)),
  cancel: (name: string, tool: Info, data: Schema.Json) =>
    durable.cancel(name, tool, data, context).pipe(Effect.provideService(Parent, context.id)),
})

export const create = (options: {
  readonly inventory: Inventory
  readonly mode: Mode
  readonly executeTool: (
    name: string,
    tool: Info,
    input: unknown,
    context: ToolContext & { readonly before?: Before },
  ) => Effect.Effect<Result, Error>
  readonly permission: Permission.Interface
  /** The session's services, which full Code Mode's `Bun` global acts through. */
  readonly services?: Context.Context<Services>
  /** What `opencode://` fetch sends requests through. Without it, `opencode://` fails as unavailable. */
  readonly api?: Context.Context<Api>
  /** What runs agent() and llm() with `mode.agents`. */
  readonly agents?: CodeModeAgents.Interface
  /** The registry's runner for durable tools; without it, calling one fails. */
  readonly durable?: Durable
  /** The process's handoff signal: while a handoff is in flight, no new full script starts. */
  readonly handoff?: ServerHandoff.Interface
  /** What `propose(spec, block)` shows its card through; without it, a script can't propose. */
  readonly propose?: { readonly forms: Form.Interface; readonly flags: Flag.Interface; readonly describe?: boolean }
  /** Database for persisting session REPL state when `mode.repl` is enabled. */
  readonly db?: Database.Interface["db"]
  /** Scoped REPL service when `mode.repl` is enabled. */
  readonly repl?: CodeModeRepl.Interface
  readonly offers?: (id: string) => boolean
  /** Whether the description offers HTTP `fetch`; false when the policy denies every `webfetch`. Defaults to true. */
  readonly fetch?: boolean
}) => {
  const locationInfo =
    (options.services && Option.getOrUndefined(Context.getOption(options.services, Location.Service))) ??
    (options.api && Option.getOrUndefined(Context.getOption(options.api, Location.Service)))
  const location = locationInfo
    ? { directory: locationInfo.directory, workspaceID: locationInfo.workspaceID }
    : undefined
  const cancelTools = options.inventory.registry ?? options.inventory.tools
  // Stops the inner durable work a saved run still had in flight, as its own abort would: through the registry runner,
  // so the tool's cancel runs with the call's ID and span. A failure is dropped, since the run is gone either way.
  const cancelSaved = (state: RunState, context: ToolContext) =>
    cancelWork({
      state,
      context,
      tools: cancelTools,
      durable: options.durable,
      forms: options.propose?.forms,
    })

  // Runs a program, or a saved one resumed with its rows, in a fiber of its own that outlives the call that started it.
  const launch = <E>(
    runID: string,
    context: ToolContext,
    run: CodeMode.Program<RunServices, E>,
    restored?: RunState,
    hasInputs = true,
  ) =>
    Effect.gen(function* () {
      const offers = (yield* DirectOffers) ?? options.offers ?? (() => false)
      const callIndex = yield* Ref.make(restored?.callIndex ?? 0)
      const nextIndex = Ref.getAndUpdate(callIndex, (index) => index + 1)
      const files = yield* Ref.make<Array<CollectedFiles>>(
        restored?.files.map((item) => ({ index: item.index, files: item.files.slice() })) ?? [],
      )
      // Changed only under the lock; each publish and the result take a copy.
      const calls: Array<ExecuteCall> = restored?.toolCalls.slice() ?? []
      const keys = new Map(Object.entries(restored?.rows ?? {}))
      // How much of the rows' budget their inputs and views have used.
      const shown = { chars: 0 }
      const durableCalls = new Map(Object.entries(restored?.durable ?? {}))
      // Each call's before-hook outcome by key, so a call run again on resume fires the hook once and keeps its input.
      const beforeCalls = new Map(Object.entries(restored?.before ?? {}))
      // Durable calls whose wait settled, until the program takes the result. A suspend drops it, and the resumed
      // run waits again, so a result is recorded only then.
      const settledCalls = new Map<string, { name: string; input: unknown; index: number; result: Result }>()
      const approvals = CodeModePropose.makeApprovals(restored?.approvals)
      const cards = new Set(restored?.cards)
      // Settles the whole call when the user declines something, past any `catch` in the program.
      const stopped = yield* Deferred.make<never>()
      const stop: Stop = (defect) => Deferred.die(stopped, defect).pipe(Effect.andThen(Effect.never))
      // Extensions such as `fetch` ask for the execute call itself.
      const permission: Permission.Interface = {
        ...options.permission,
        assert: (...args) => stopping(options.permission.assert(...args), stop),
        assertEditable: (...args) => stopping(options.permission.assertEditable(...args), stop),
      }
      const services = options.services && stoppingServices(options.services, stop)
      // The rules a propose block's call runs with. A call outside a block has none.
      const admit = (tool: Info, call: Tool.ToolContext): Effect.Effect<Permission.Ruleset, Error> => {
        if (call.scope === undefined) return Effect.succeed([])
        // A call run again after a suspend was counted the first time.
        if (call.again === true) return Effect.succeed(approvals.rules(call.scope))
        return Effect.fromResult(approvals.admit(call.scope, qualifiedName(tool))).pipe(
          Effect.mapError((message) => new ToolFailure({ message })),
        )
      }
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
      const phases =
        options.durable === undefined ? undefined : nestedPhases(options.durable, { ...context, codemode: true })
      const collect = (index: number, executed: Result) => {
        const outputFileParts = outputFiles(resultContent(executed))
        return outputFileParts.length > 0
          ? Ref.update(files, (items) => [...items, { index, files: outputFileParts }])
          : Effect.void
      }
      const recordMetadata = (key: string, input: unknown, reported: Metadata | undefined) => {
        const metadata = rowMetadata(reported)
        if (metadata === undefined) return Effect.void
        return record((items) => {
          const row = keys.get(key)
          if (row === undefined || row >= items.length) return
          // What the metadata drives, such as an MCP App view, reads the call's own input rather than the row's capped
          // copy. Both count toward the rows' budget, since every update resends them; past it, the row keeps only the
          // note the model must see.
          const args = displayInput(input)
          const size = JSON.stringify(metadata).length + JSON.stringify(args ?? {}).length
          if (shown.chars + size > ROW_BUDGET_CHARS) {
            if (typeof metadata.note === "string") items[row] = { ...items[row], metadata: { note: metadata.note } }
            return
          }
          shown.chars += size
          const entry = { ...items[row], metadata }
          items[row] = args === undefined ? entry : { ...entry, input: args }
        })
      }
      const settled = Effect.gen(function* () {
        yield* Effect.addFinalizer(() => Effect.sync(approvals.revoke))
        const running = run.run().pipe(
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
            offers,
            executeTool: (name, tool, input, callContext) =>
              Effect.gen(function* () {
                const grants = yield* admit(tool, callContext)
                const index = yield* nextIndex
                const key = callContext.key
                // A call run again after a suspend reuses its ID and the input its before hook produced. Arguments the
                // user edited at its approval are not kept, so it asks again with that input.
                const recorded = callContext.again === true ? beforeCalls.get(key) : undefined
                // Its own ID, so plugin hooks and traces can tell the program's calls apart. It has no row, so
                // until the program ends its permission requests show on this call's.
                const id = recorded?.callID ?? CallID.make(`call_${Identifier.ascending()}`)
                yield* options.permission.nested(id, context.id).pipe(Scope.provide(scope))
                const executing = nestedCall(
                  context.id,
                  options.executeTool(name, tool, input, {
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
                        // A re-run can't restore a value JSON cannot hold, or one the round trip changes such as a
                        // Date, so it fires the hook again instead.
                        if (value === undefined || !isDeepStrictEqual(value, input)) return
                        beforeCalls.set(key, { callID: id, tool, input: value })
                      },
                    },
                  }),
                ).pipe(Effect.tapError((error) => recordMetadata(key, input, error.metadata)))
                // The rules end with this call, so nothing running beside it or after it gets them.
                const call = stopping(
                  options.permission
                    .scopedGrants({ messageID: context.messageID, id }, grants)
                    .pipe(Effect.andThen(executing), Effect.scoped),
                  stop,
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
                yield* recordMetadata(key, input, executed.metadata)
                return resultValue(executed)
              }),
            durable:
              phases === undefined
                ? undefined
                : {
                    // The call's output-file index, input and name are taken when it starts, and the data its start
                    // returned is added once it does, so a run that can't be resumed can cancel the work.
                    start: (name, tool, input, callContext) =>
                      Effect.gen(function* () {
                        const grants = yield* admit(tool, callContext)
                        const key = callContext.key
                        const index = yield* nextIndex
                        const call = { index, input: jsonClone(input), name }
                        durableCalls.set(key, call)
                        return yield* stopping(phases.start(name, tool, input, grants), stop).pipe(
                          Effect.tap((data) => Effect.sync(() => durableCalls.set(key, { ...call, data }))),
                          Effect.tapError((error) => {
                            durableCalls.delete(key)
                            return recordMetadata(key, call.input, error.metadata)
                          }),
                        )
                      }),
                    wait: (name, tool, data, callContext) =>
                      Effect.gen(function* () {
                        const key = callContext.key
                        const started = durableCalls.get(key)
                        const index = started?.index ?? (yield* nextIndex)
                        const grants = callContext.scope === undefined ? [] : approvals.rules(callContext.scope)
                        const waited = yield* stopping(phases.wait(name, tool, data, grants), stop).pipe(
                          Effect.tapError((error) => recordMetadata(key, started?.input, error.metadata)),
                        )
                        settledCalls.set(key, { name, input: started?.input, index, result: waited })
                        return resultValue(waited)
                      }),
                    cancel: phases.cancel,
                  },
            hooks: progressHooks(record, keys, shown, (call, result) =>
              Effect.gen(function* () {
                const settled = settledCalls.get(call.key)
                settledCalls.delete(call.key)
                // A suspend interrupts the wait, and the saved run still needs the call's entry and data.
                if (result.status !== "interrupted") durableCalls.delete(call.key)
                if (settled === undefined || result.status !== "success") return
                // The name the program called, so a namespaced tool that happens to be named edit or write records nothing.
                yield* CodeModeDiffs.around(diffs, settled.name, settled.input, Effect.succeed(settled.result))
                yield* collect(settled.index, settled.result)
                yield* recordMetadata(call.key, settled.input, settled.result.metadata)
              }),
            ),
          }),
          // A failed or interrupted call keeps its last progress, so send pending rows before it settles.
          Effect.onError(() =>
            lock.withPermit(Ref.get(trailing).pipe(Effect.flatMap((pending) => (pending ? publish : Effect.void)))),
          ),
          // Readers outlive the fetch call that returned them, up to the end of this program's scope.
          Effect.provide(
            yield* executionServices(context, permission, options.mode, services, options.api, options.agents, runID),
          ),
          Effect.provideService(CodeModeDiffs.Service, diffs),
          Effect.provideService(
            CodeModePropose.Current,
            options.propose && {
              ...options.propose,
              approvals,
              cards,
              stop,
              resolve: (path) => {
                const found =
                  find(options.inventory, path) ??
                  (offers(path.replaceAll(".", "_")) ? findUnlisted(options.inventory, path) : undefined)
                return (
                  found && {
                    path: qualifiedName(found.registration),
                    action: found.registration.options?.permission ?? found.id,
                  }
                )
              },
            },
          ),
        )
        const executed = yield* Effect.raceFirst(running, Deferred.await(stopped))
        if (executed.ok === "suspended") return undefined
        const toolCalls = calls.slice()
        const collected = (yield* Ref.get(files))
          .toSorted((left, right) => left.index - right.index)
          .flatMap((item) => item.files)
        const value: typeof ExecuteOutput.Type = {
          output: approvals.redact(formatResult(executed, toolCalls, hasInputs, approvals.notes())),
          // A call's metadata is for the app, which reads it from the execute call's metadata.
          toolCalls: toolCalls.map(({ metadata: _, ...call }) => call),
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
          toolCalls,
          ...(value.error ? { error: true } : {}),
          ...(changed.length > 0 ? { files: changed } : {}),
        }
        return { output: value, content, metadata }
      }).pipe(Scope.provide(scope), Effect.ensuring(Scope.close(scope, Exit.void)))
      const state = Effect.sync(() => ({
        toolCalls: calls.slice(),
        rows: Object.fromEntries(keys),
        files: Ref.getUnsafe(files),
        callIndex: Ref.getUnsafe(callIndex),
        durable: Object.fromEntries(durableCalls),
        before: Object.fromEntries(beforeCalls),
        diffs: diffs.state(),
        approvals: approvals.state(),
        cards: Array.from(cards),
      }))
      // The run stays registered after it ends, until its waiter, a cancel or a suspend takes it.
      const local: LiveRun = {
        status: "live",
        sessionID: context.sessionID,
        full: options.mode.full,
        cancel: discard({
          runID,
          context,
          tools: cancelTools,
          durable: options.durable,
          forms: options.propose?.forms,
          repl: options.repl,
        }),
        program: run,
        repl: options.repl,
        fiber: yield* Effect.forkDetach(settled),
        state,
      }
      runs.set(runID, local)
      return local
    })

  const join = (runID: string, local: LiveRun, data: RunData): Effect.Effect<Settled, Error> =>
    Effect.flatMap(Fiber.await(local.fiber), (exit) =>
      Effect.gen(function* () {
        if (Exit.isSuccess(exit) && exit.value === undefined) {
          // A save in progress finishes before its waiter learns whether there is a snapshot to leave.
          if (local.saving !== undefined) yield* Deferred.await(local.saving)
          // Suspended into the store: this waiter ends, and its cancel leaves the snapshot for a later wait. A run
          // whose save failed is unsaved, so a cancel ends it like any other.
          if (savedRun(runID)) detached.add(data)
          return yield* Effect.interrupt
        }
        forget(runID, local)
        return yield* exit as Exit.Exit<Settled, Error>
      }).pipe(Effect.uninterruptible),
    )

  // Settles the run here, or resumes it from its snapshot in this fresh process. A caller that already read and
  // validated the snapshot passes it along, so a resume reads its file once.
  const waitSaved = (data: RunData, context: ToolContext, known?: Resumable): Effect.Effect<Settled, Error> =>
    Effect.gen(function* () {
      const runID = data.runID
      // A script that didn't compile has no run to wait on: start returned its error result in the data itself.
      if (data.failed !== undefined)
        return {
          output: { output: data.failed, toolCalls: [], files: [], error: true as const },
          content: [{ type: "text" as const, text: data.failed }],
          metadata: { toolCalls: [], error: true },
        }
      detached.delete(data)
      const local = runs.get(runID)
      if (local?.status === "live" && local.sessionID === context.sessionID) return yield* join(runID, local, data)
      const store = yield* Effect.serviceOption(CodeModeSnapshots.Service)
      if (Option.isNone(store)) return yield* lost(runID)
      const saved =
        known === undefined
          ? yield* read({ store: store.value, runID, context, cancel: cancelSaved })
          : Option.some(known)
      if (Option.isNone(saved)) return yield* lost(runID)
      if (!warmed) yield* warmup
      // The read and warmup above yield, so another wait for this run may have resumed it first. Join that run instead
      // of launching a second copy of the script.
      const resumed = runs.get(runID)
      if (resumed?.status === "live" && resumed.sessionID === context.sessionID)
        return yield* join(runID, resumed, data)
      // Register the resumed run before the snapshot goes, so a restart between the two still finds one of them. It
      // takes the saved entry's place, which is spent along with its snapshot.
      const selected = runExtensions(options.mode)
      const bytes = saved.value.saved.bytes
      const launched = yield* launch(
        runID,
        context,
        options.repl !== undefined && (saved.value.saved.header.repl ?? CodeModeRepl.isSuspendedSession(bytes))
          ? options.repl.resume({
              db: options.db,
              sessionID: context.sessionID,
              messageID: context.messageID,
              runID,
              runtime: runtime(options.inventory),
              extensions: selected,
              modeKey: CodeModeRepl.modeKey(options.mode.agents),
              location,
              subagent: options.mode.subagent,
              state: bytes,
            })
          : runtime(options.inventory).resume(bytes, { extensions: selected }),
        saved.value.state,
      )
      // The snapshot is spent once resumed; a later suspend saves a new one.
      yield* store.value.remove(runID)
      return yield* join(runID, launched, data)
    })

  // Stops this run: a script that didn't compile has nothing to stop, and a wait that saw its run suspend keeps
  // the snapshot a later wait resumes.
  const cancelRun = (data: RunData, context: ToolContext) =>
    data.failed !== undefined || detached.delete(data)
      ? Effect.void
      : discard({
          runID: data.runID,
          context,
          tools: cancelTools,
          durable: options.durable,
          forms: options.propose?.forms,
          repl: options.repl,
        })

  // Start runs the program in this process; wait settles it, or resumes it from its snapshot in a fresh process.
  const phases: DurableExecute<CodeMode.Input, typeof ExecuteOutput, RunData> = durableExecute({
    start: ({ code }: CodeMode.Input, context) =>
      Effect.gen(function* () {
        if (options.mode.full && options.handoff?.active() === true)
          return yield* new ToolError({ message: ServerHandoff.REFUSED })
        // Inside a Code Mode job the run is the job, so a handoff's snapshot is found again by its ID. Another
        // blocking job (a subagent, say) still gets a fresh run ID.
        const runID = (yield* CodeModeJobRun.RunID) ?? `cmr_${Identifier.ascending()}`
        const blocks = CodeModeInputBlocks.parse(code)
        if (!blocks.ok) return { runID, failed: formatResult({ ok: false, error: blocks.error, toolCalls: [] }, []) }
        const expanded = expand(
          blocks,
          options.propose !== undefined && (yield* options.propose.flags.enabled("propose")),
        )
        if (EffectResult.isFailure(expanded))
          return { runID, failed: formatResult({ ok: false, error: expanded.failure, toolCalls: [] }, []) }
        if (options.mode.full && options.mode.repl === true && options.repl !== undefined) {
          if (!warmed) yield* warmup
          yield* launch(
            runID,
            context,
            options.repl.program({
              db: options.db,
              sessionID: context.sessionID,
              messageID: context.messageID,
              runID,
              runtime: runtime(options.inventory),
              extensions: runExtensions(options.mode),
              modeKey: CodeModeRepl.modeKey(options.mode.agents),
              location,
              subagent: options.mode.subagent,
              code: expanded.success,
              bindings: bindings(context.sessionID, blocks.inputs),
              onParseError: (error) => CodeModeInputBlocks.explain(blocks, error),
            }),
            undefined,
            blocks.inputs !== undefined,
          )
          return { runID }
        }
        const program = prepareSource(blocks, expanded.success)
        if (!program.ok) return { runID, failed: formatResult({ ok: false, error: program.error, toolCalls: [] }, []) }
        if (!warmed) yield* warmup
        yield* launch(
          runID,
          context,
          runtime(options.inventory).program(program.script, bindings(context.sessionID, program.inputs), {
            extensions: runExtensions(options.mode),
            runId: runID,
          }),
          undefined,
          program.inputs !== undefined,
        )
        return { runID }
      }),
    wait: waitSaved,
    cancel: cancelRun,
  })

  const created = {
    name: "execute",
    description: description(
      options.mode.full,
      options.mode.full && options.mode.repl === true,
      options.fetch ?? true,
      options.propose?.describe === true,
    ),
    input: options.mode.full ? FullInput : CodeMode.Input,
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
    /**
     * Reads and checks a run's snapshot for this build and session before a job waits on it, so a missing or foreign
     * snapshot is known now rather than after the job starts. The inner Effect is that wait; it fails having
     * discarded the run when it can't resume.
     */
    resume: (input: {
      readonly store: CodeModeSnapshots.Interface
      readonly runID: string
      readonly context: ToolContext
    }): Effect.Effect<Option.Option<Effect.Effect<Settled, Error>>> =>
      Effect.gen(function* () {
        const saved = yield* read({
          store: input.store,
          runID: input.runID,
          context: input.context,
          cancel: cancelSaved,
        })
        if (Option.isNone(saved)) return Option.none<Effect.Effect<Settled, Error>>()
        return Option.some(
          Effect.suspend(() => {
            // One data object for the wait and its cancel, so a second planned handoff that suspended this run keeps
            // the new snapshot instead of cancelling it.
            const data: RunData = { runID: input.runID }
            return waitSaved(data, input.context, saved.value).pipe(
              // A wait that fails or is interrupted stops the run, except a planned handoff's suspend.
              Effect.onExit((exit) =>
                Exit.isSuccess(exit)
                  ? Effect.void
                  : Effect.ignoreCause(Effect.suspend(() => cancelRun(data, input.context))),
              ),
            )
          }),
        )
      }),
  })
}

/** A value as JSON, or undefined when JSON cannot hold it. */
export function jsonValue(value: unknown): Schema.Json | undefined {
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

// Rows appear in start order; the same call object arrives at both hooks, so a call finds its row again.
// A call resumed after a suspend arrives as another object with the same key, and finds its row by the key.
function progressHooks(
  record: (update: (items: Array<ExecuteCall>) => void) => Effect.Effect<unknown>,
  keys: Map<string, number>,
  shown: { chars: number },
  // psychoscript skips `tool.after` for a call a suspend detached, so a durable call settles from here.
  settled: (call: { readonly key: string }, result: CodeMode.CallResult) => Effect.Effect<void>,
) {
  const start = (call: { readonly key: string }, entry: ExecuteCall) =>
    record((items) => {
      const known = keys.get(call.key)
      if (known !== undefined && known < items.length) {
        items[known] = { ...items[known], status: "running" }
        return
      }
      keys.set(call.key, items.length)
      items.push(entry.input ? { ...entry, input: capInput(entry.input, shown) } : entry)
    })
  const settle = (call: { readonly key: string }, result: CodeMode.CallResult) => {
    const index = keys.get(call.key)
    if (index === undefined) return Effect.void
    const status = result.status === "success" ? "completed" : result.status === "interrupted" ? "interrupted" : "error"
    return record((items) => {
      if (index >= items.length) return
      items[index] = { ...items[index], status }
    })
  }
  return {
    "tool.before": (call) => {
      const input = displayInput(call.input)
      return start(call, { tool: call.name, status: "running", ...(input ? { input } : {}) })
    },
    "tool.after": (call, result) => Effect.andThen(settled(call, result), settle(call, result)),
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

// A registration's `codemode` option when it holds Code Mode overrides rather than a plain switch.
const codemodeOverrides = (tool: Info) => {
  const codemode = tool.options?.codemode
  return typeof codemode === "object" && codemode !== null ? codemode : undefined
}

const isPinned = (registration: Info) =>
  (codemodeOverrides(registration)?.pinned ?? registration.options?.pinned) === true

export const catalog = (inventory: Inventory) => {
  const pinned = new Set(Array.from(inventory.tools.values()).filter(isPinned).map(qualifiedName))
  const registered = new Map(Array.from(inventory.tools.values(), (tool, index) => [qualifiedName(tool), index]))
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
      order: registered.get(tool.path) ?? registered.size,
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

function unlisted(inventory: Inventory): ((path: string) => CodeMode.Unlisted<Run> | undefined) | undefined {
  if (inventory.registry === undefined) return undefined
  const cache = new Map<string, CodeMode.Unlisted<Run>>()
  return (path) => {
    const found = findUnlisted(inventory, path)
    if (found === undefined) return undefined
    const id = found.id
    let entry = cache.get(id)
    if (entry === undefined) {
      entry = {
        tool: adaptTool(inventory, id, found.registration),
        offered: Run.use((run) => Effect.succeed(run.offers(id))),
      }
      cache.set(id, entry)
    }
    return entry
  }
}

/** A registered tool the catalog leaves out, by the path a program may still call it at when the request offers it. */
function findUnlisted(inventory: Inventory, path: string) {
  const id = path.replaceAll(".", "_")
  const registration = inventory.registry?.get(id)
  if (!registration || inventory.tools.has(id)) return undefined
  if (path !== id && path !== qualifiedName(registration)) return undefined
  return { id, registration }
}

function runtime(inventory: Inventory) {
  const cached = runtimes.get(inventory)
  if (cached) return cached
  const created = CodeMode.make({
    tools: inventoryTools(inventory),
    unlisted: unlisted(inventory),
    extensions,
    hooks: runHooks,
  })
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
  const nested = durable === undefined ? undefined : nestedPhases(durable, context)
  // Nobody approves a propose block here, so no call may claim to be made by one.
  const unscoped = <A, E>(call: Tool.ToolContext, effect: Effect.Effect<A, E>) =>
    call.scope === undefined
      ? effect
      : Effect.fail(
          new ToolFailure({ message: "Call tools through `tools`: there is no approved propose block here." }),
        )
  const phases: DurablePhases | undefined = nested && {
    start: (name, tool, input, call) => unscoped(call, nested.start(name, tool, input)),
    wait: (name, tool, data) => nested.wait(name, tool, data).pipe(Effect.map(resultValue)),
    cancel: nested.cancel,
  }
  return CodeMode.make({
    tools: inventoryTools(inventory),
    extensions,
    hooks: runHooks,
    limits: input.limits,
  })
    .execute(program.script, bindings(context.sessionID, program.inputs, input.bindings), {
      extensions: runExtensions(input.mode),
    })
    .pipe(
      (program) => (warmed ? program : Effect.andThen(warmup, program)),
      Effect.provideService(Run, {
        executeTool: (name, tool, input, call) =>
          unscoped(call, executeTool(name, tool, input).pipe(Effect.map(resultValue))),
        durable: phases,
        hooks: {},
        offers: () => false,
      }),
      (program) =>
        Effect.flatMap(executionServices(input.context, input.permission, input.mode, input.services), (services) =>
          Effect.provide(program, services),
        ),
      Effect.scoped,
    )
}

/** Whether a registered tool's Code Mode call may run again after a suspend. */
export const codeModeIdempotent = (tool: Info): boolean =>
  isIdempotent(tool.execute) || codemodeOverrides(tool)?.idempotent === true

function adaptTool(inventory: Inventory, name: string, registration: Info): Tool.Tool<Run> {
  // Without Code Mode overrides, the Code Mode definition is the direct one.
  const child =
    (codemodeOverrides(registration) === undefined ? inventory.definitions?.get(name) : undefined) ??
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
  return Tool.make({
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
            start: (input, call) => phase((runner) => runner.start(name, registration, input, call)),
            wait: (data, call) => phase((runner) => runner.wait(name, registration, data, call)),
            cancel: (data) => phase((runner) => runner.cancel(name, registration, data)),
          })
        : idempotent
          ? Tool.idempotent(execute)
          : execute,
  })
}

export function inventoryTools(inventory: Inventory) {
  // A path may carry namespace metadata, a callable tool, child tools, or all three.
  const root: ToolNode = { children: new Map() }
  for (const namespace of inventory.namespaces?.values() ?? []) getNode(root, namespace.name).namespace = namespace
  for (const [name, registration] of inventory.tools) {
    getNode(root, qualifiedName(registration)).tool = adaptTool(inventory, name, registration)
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
  const id = name.replaceAll(".", "_")
  const candidate = inventory.tools.get(id)
  if (candidate && qualifiedName(candidate) === name) return { id, registration: candidate }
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

// A call's metadata as its row keeps it. Edits leave out their diffs, which the execute call lists in its own `files`.
function rowMetadata(metadata: Metadata | undefined) {
  const { files: _, ...rest } = metadata ?? {}
  if (Object.keys(rest).length === 0) return
  // An object stays one through the JSON round trip, so the cast is a boundary fact.
  return jsonValue(rest) as Record<string, typeof Schema.Json.Type> | undefined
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

const MISSING_INPUTS_HINT = [
  "No // @input: block was defined in this call; input blocks do not carry over between calls. Define it at the top of `code`:",
  "// @input: name <<'END'",
  "...",
  "END",
].join("\n")

function formatResult(
  result: CodeMode.Result,
  calls: ReadonlyArray<ExecuteCall>,
  hasInputs = true,
  edits: ReadonlyArray<string> = [],
) {
  const output = result.ok
    ? formatValue(result.value)
    : [
        result.error.message,
        ...(result.error.suggestions ?? []).filter((hint) => !result.error.message.includes(hint)),
        ...(!hasInputs &&
        result.error.kind === "ExecutionFailure" &&
        result.error.message.split("\n", 1)[0] === "ReferenceError: Unknown identifier 'inputs'."
          ? [MISSING_INPUTS_HINT]
          : []),
        ...(result.error.kind === "ToolFailure" ? failedCall(calls) : []),
        ...ranCalls(calls),
      ]
        .join("\n")
        .trim()
  const warnings =
    result.ok && result.warnings && result.warnings.length > 0
      ? `Warnings:\n${result.warnings.map((item) => `- [${item.kind}] ${item.message}`).join("\n")}`
      : undefined
  const logs = result.logs && result.logs.length > 0 ? `Logs:\n${result.logs.join("\n")}` : undefined
  const notes = formatNotes(calls, edits)
  // A program that only logs returns undefined (sent as null); a "null" line before its logs says nothing.
  const value = result.ok && result.value === null && (warnings || logs || notes) ? undefined : output
  return [value, warnings, logs, notes].filter((part) => part !== undefined && part !== "").join("\n\n")
}

// What the model must know about its calls and proposals even when the script drops it, such as values the user edited.
function formatNotes(calls: ReadonlyArray<ExecuteCall>, edits: ReadonlyArray<string>) {
  const notes = new Set([
    ...edits.map((edit) => `- ${edit}`),
    ...calls.flatMap((call) =>
      typeof call.metadata?.note === "string" ? [`- ${callLine(call, 150)}: ${call.metadata.note}`] : [],
    ),
  ])
  return notes.size > 0 ? `Notes:\n${Array.from(notes).join("\n")}` : undefined
}

// Which call failed, only when one of several calls failed: the row is then the one that stopped the script, and a
// single call needs no pointing out.
function failedCall(calls: ReadonlyArray<ExecuteCall>) {
  const failed = calls.filter((call) => call.status === "error")
  if (failed.length !== 1 || calls.length < 2) return []
  return ["", `Failed call: ${callLine(failed[0], 300)}`]
}

const RAN_CALLS_SHOWN = 10

// What already ran, whatever stopped the script, since a failed script's earlier calls aren't undone and rerunning it
// would repeat them. The latest calls are closest to the failure, so those are the ones listed.
function ranCalls(calls: ReadonlyArray<ExecuteCall>) {
  const ran = calls.filter((call) => call.status === "completed" || call.status === "interrupted")
  if (ran.length === 0) return []
  return [
    "",
    "The following tool calls already ran before the script failed:",
    ...(ran.length > RAN_CALLS_SHOWN ? [`- … ${ran.length - RAN_CALLS_SHOWN} earlier calls`] : []),
    ...ran
      .slice(-RAN_CALLS_SHOWN)
      .map(
        (call) =>
          `- ${callLine(call, 150)}${call.status === "interrupted" ? " (interrupted; it may have partly run)" : ""}`,
      ),
  ]
}

function callLine(call: ExecuteCall, limit: number) {
  const input = JSON.stringify(call.input ?? {})
  return `${call.tool}(${input.length > limit ? `${TextBoundary.head(input, limit)}…` : input})`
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

export * as CodeModeAgents from "./agents.js"

import { Extension, Host } from "@opencode/codemode"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { isRecord } from "@opencode/util/record"
import {
  Context,
  Effect,
  JsonSchema,
  Layer,
  Option,
  Ref,
  Result,
  Schema,
  SchemaIssue,
  SchemaRepresentation,
  Scope,
} from "effect"
import { Instructions } from "../instructions/index.js"
import { CodeModeExecution } from "./execution.js"

/** Key stored in a child session's metadata when started by Code Mode's `agent()` or `agent.start()`. */
export const METADATA_KEY = "codemodeAgent"

/** The tool an `agent()` child with a schema returns its result through. Only those children see it. */
export const OUTPUT_TOOL = "structured_output"

export interface SessionMarker {
  readonly childID: string
  /**
   * `"agent"` for a child of a durable `agent()` call, which a restart keeps when the script waiting on it resumes;
   * `"worker"` for an `agent.start()` handle. Absent on markers written before durable `agent()`, which behave as
   * workers.
   */
  readonly kind?: "agent" | "worker"
  /** The Code Mode run that started this `agent()` child, so only that wait keeps it after a restart. */
  readonly runID?: string
  readonly structured: boolean
  readonly schema?: JsonSchema.JsonSchema
  readonly wrapped?: boolean
  readonly closed?: boolean
}

/** Reads the marker written on a child session created by `agent()` or `agent.start()`, ignoring inherited parent markers. */
export function sessionMarker(
  sessionID: string,
  metadata: Readonly<Record<string, unknown>> | undefined,
): SessionMarker | undefined {
  const entry = metadata?.[METADATA_KEY]
  if (!isRecord(entry) || entry.childID !== sessionID || typeof entry.structured !== "boolean") return undefined
  return {
    childID: entry.childID,
    structured: entry.structured,
    ...(entry.kind === "agent" || entry.kind === "worker" ? { kind: entry.kind } : {}),
    ...(typeof entry.runID === "string" ? { runID: entry.runID } : {}),
    ...(isRecord(entry.schema) ? { schema: entry.schema as JsonSchema.JsonSchema } : {}),
    ...(typeof entry.wrapped === "boolean" ? { wrapped: entry.wrapped } : {}),
    ...(typeof entry.closed === "boolean" ? { closed: entry.closed } : {}),
  }
}

// Process-local registries for live worker handles in this process and sessions currently being torn down.
// Durable read-only state is keyed strictly on `marker.closed === true` so historical children and live workers
// owned by another process sharing the database are never falsely rejected as closed.
const openWorkers = new Set<string>()
const stoppingCounts = new Map<string, number>()

export function openWorker(sessionID: string) {
  openWorkers.add(sessionID)
}

export function releaseWorker(sessionID: string) {
  openWorkers.delete(sessionID)
}

export function isOpenWorker(sessionID: string) {
  return openWorkers.has(sessionID)
}

/** True when this worker session has been durably marked closed. */
export function isClosedWorker(sessionID: string, metadata: Readonly<Record<string, unknown>> | undefined): boolean {
  return sessionMarker(sessionID, metadata)?.closed === true
}

/** A session's metadata with its Code Mode marker closed, keeping whatever else the metadata carries. */
export function closedMetadata(sessionID: string, metadata: Readonly<Record<string, unknown>> | undefined) {
  return { ...(metadata ?? {}), [METADATA_KEY]: { childID: sessionID, structured: false, closed: true } }
}

/**
 * Whether a session is an `agent.start()` worker (or a legacy child marker), from the marker a restart persisted. At
 * boot no worker is open yet, so a notice for one must not be sent with `resume: true` on the strength of the
 * in-process handles. A durable `agent()` child is an ordinary session whose own scripts deliver their notices.
 */
export function isWorkerSession(session: {
  readonly id: string
  readonly parentID?: string
  readonly metadata?: Readonly<Record<string, unknown>>
}): boolean {
  const marker = sessionMarker(session.id, session.metadata)
  return session.parentID !== undefined && marker !== undefined && marker.kind !== "agent"
}

export function markStopping(sessionID: string) {
  stoppingCounts.set(sessionID, (stoppingCounts.get(sessionID) ?? 0) + 1)
}

export function unmarkStopping(sessionID: string) {
  const count = stoppingCounts.get(sessionID) ?? 0
  if (count <= 1) {
    stoppingCounts.delete(sessionID)
    return
  }
  stoppingCounts.set(sessionID, count - 1)
}

export function isStopping(sessionID: string) {
  return (stoppingCounts.get(sessionID) ?? 0) > 0
}

/** A schema a script passed, ready to send to a model and to check its answer against. */
export interface Output {
  /** Sent to the model. Its root is always an object; another root is wrapped as `{ value }`. */
  readonly json: JsonSchema.JsonSchema
  /** True when `json` wraps the script's schema in `{ value }`, so the answer is unwrapped before the script gets it. */
  readonly wrapped: boolean
  readonly codec: Schema.Codec<unknown>
}

export interface AgentInput {
  readonly prompt: string
  readonly agent?: string
  readonly model?: string
  readonly label?: string
  readonly output?: Output
  /** Extra attempts after a failure that is not a usage or rate limit. */
  readonly retries?: number
}

/** What a durable agent() call keeps across a suspend: the child session its wait reconnects to. */
export type AgentData = {
  readonly childSessionID: string
}

/** Wraps each LLM turn a worker runs with rate-limit circuit breaking and retries. */
export type TurnGate = <A>(effect: Effect.Effect<A, CallError>, retries?: number) => Effect.Effect<A, CallError>

export interface StartInput {
  readonly agent?: string
  readonly model?: string
  readonly label?: string
  readonly gate?: TurnGate
  readonly onStart?: (worker: Worker) => Effect.Effect<void>
}

export interface AskInput {
  readonly message: string
  readonly output?: Output
  readonly retries?: number
}

export interface WorkerJob {
  readonly id: string
  readonly kind: "shell" | "codemode"
  readonly title: string
  readonly command?: string
  readonly status: "running"
  readonly startedAt: number
}

export interface Worker {
  readonly id: string
  readonly ask: (input: AskInput) => Effect.Effect<unknown, CallError>
  readonly jobs: () => Effect.Effect<ReadonlyArray<WorkerJob>, CallError>
  readonly stop: () => Effect.Effect<void, CallError>
  readonly close: () => Effect.Effect<void>
}

export interface LlmInput {
  readonly prompt: string
  readonly model?: string
  readonly system?: string
  readonly output?: Output
}

/** One request of an `llm.batch()` call: the ID its result comes back with, and its prompt. */
export interface BatchItem {
  readonly id: string
  readonly prompt: string
}

export interface BatchInput {
  readonly items: ReadonlyArray<BatchItem>
  readonly model?: string
  readonly system?: string
  readonly output?: Output
  readonly maxTokens: number
}

/** What a durable `llm.batch()` call keeps across a suspend: the provider batch its wait reconnects to. */
export type BatchData = {
  readonly providerID: string
  readonly batchID: string
}

/** One `llm.batch()` result, in the order its items came: the answer (checked against the schema), or why not. */
export type BatchResult =
  | { readonly id: string; readonly value: unknown }
  | { readonly id: string; readonly error: string }

/** A failed agent() or llm() call. `limit` marks a usage, quota or rate limit, which stops the run starting more. */
export class CallError extends Schema.TaggedError<CallError>()("CodeModeAgents.CallError", {
  message: Schema.String,
  limit: Schema.Boolean,
}) {}

type Execution = CodeModeExecution.Service["Service"]

/** What runs agent(), agent.start() and llm() for a session; the codemode-agents plugin provides it. */
export interface Implementation {
  /**
   * A durable call: `start` creates the child session, `wait` reconnects to it for the result (again after a
   * resume), and `cancel` only runs when the run is aborted for real, never when it is suspended.
   */
  readonly agent: {
    readonly start: (input: AgentInput, execution: Execution) => Effect.Effect<AgentData, CallError>
    readonly wait: (data: AgentData, input: AgentInput, execution: Execution) => Effect.Effect<unknown, CallError>
    readonly cancel: (data: AgentData, execution: Execution) => Effect.Effect<void>
  }
  readonly start: (input: StartInput, execution: Execution) => Effect.Effect<Worker, CallError>
  readonly llm: (input: LlmInput, execution: Execution) => Effect.Effect<unknown, CallError>
  /**
   * `llm.batch()`: a durable call like `agent`, whose `start` submits a provider batch and `wait` reads its results.
   * Absent while the `codemode_batch` flag is off.
   */
  readonly batch?: {
    readonly start: (input: BatchInput, execution: Execution) => Effect.Effect<BatchData, CallError>
    readonly wait: (
      data: BatchData,
      input: BatchInput,
      execution: Execution,
    ) => Effect.Effect<ReadonlyArray<BatchResult>, CallError>
    readonly cancel: (data: BatchData, execution: Execution) => Effect.Effect<void>
  }
}

export interface Interface {
  /** Installs the implementation for this Location until the scope closes. */
  readonly register: (implementation: Implementation) => Effect.Effect<void, never, Scope.Scope>
  readonly current: Effect.Effect<Implementation | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/CodeModeAgents") {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const current = yield* Ref.make<Implementation | undefined>(undefined)
    return Service.of({
      register: (implementation) =>
        Effect.acquireRelease(Ref.set(current, implementation), () =>
          Ref.update(current, (value) => (value === implementation ? undefined : value)),
        ).pipe(Effect.asVoid),
      current: Ref.get(current),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [] })

/** For runs without the `agents` extension, whose environment still names this service. */
export const unavailable = Service.of({ register: () => Effect.void, current: Effect.succeed(undefined) })

// prettier-ignore
const guide = `## agent(), agent.start() and llm() in Code Mode

Scripts you run with \`execute\` also have these globals:
- \`await agent(prompt, { schema?, agent?, model?, label?, retries? })\` starts a subagent (default \`"general"\`, use \`"explore"\` for read-only work) in its own child session, waits for it, returns its final text or a value checked against \`schema\` (a JSON Schema object), and stops anything it left running.
- \`await agent.start({ agent?, model?, label? })\` starts a reusable worker handle (\`id\`, \`await ask(message, { schema?, retries? })\`, \`await jobs()\`, \`await stop()\`, \`await close()\`). Handles close automatically when \`execute\` returns — put multi-turn \`w.ask()\` calls in the same \`execute\` script; closed workers stay readable in history, not promptable.
- \`await llm(prompt, { schema?, system?, model?, label?, retries? })\` makes one fast model call with no tools and no history (defaults to the model's low variant). Use it whenever the script already has the text to classify, extract, summarize or verify.

For speed, put scouting, per-item pipelining (\`Promise.all(items.map(async (item) => { const a = await ...; const b = a.flagged ? await ... : null; return ... }))\`), and writing final files in ONE \`execute\` call instead of bouncing intermediate results back to the main session between turns. Read small shared files once in the script and include them in prompts instead of having every worker re-read them. \`model\` is \`"providerID/modelID"\` or \`"providerID/modelID#variant"\` (for example a \`#low\` variant for mechanical stages); omit it to inherit. Look ids and variants up with \`tools.opencode.models\`. After any usage/rate limit, no more calls start.

Each \`agent()\` or \`agent.start()\` worker is a full subagent run. Start agents only when the user asks for parallel agents, multi-agent work or a workflow; otherwise describe what a script would do and ask. Load the \`codemode-agents\` skill only if you need advanced multi-stage patterns.`

// prettier-ignore
const llmOnlyGuide = `## llm() in Code Mode

Scripts you run with \`execute\` also have this global:
- \`await llm(prompt, { schema?, system?, model?, label?, retries? })\` makes one fast model call with no tools and no history (defaults to the model's low variant; pass \`model: "providerID/modelID#variant"\` to pick another, see \`tools.opencode.models\`). Use it whenever the script already has the text to classify, extract, summarize or verify. After any usage/rate limit, no more calls start.`

// prettier-ignore
const batchGuide = `

\`await llm.batch(items, { schema?, system?, model?, maxTokens? })\` sends many \`llm()\` prompts as one provider batch at about half the price, for classifying, extracting or summarizing a large list when nobody waits for the answers. \`items\` are prompt strings or \`{ id, prompt }\`; it resolves to \`[{ id, value } | { id, error }]\` in the same order, once the whole batch ends: usually minutes, up to 24 hours. It runs only on models whose provider has a batch API (OpenCode Console's models today) and fails otherwise. Each answer gets at most \`maxTokens\` output tokens (default 4096). Providers keep a batch's requests and results for up to about 30 days.`

const instructionsKey = Instructions.Key.make("core/codemode-agents")
const instructionsCodec = Schema.toCodecJson(Schema.String)

/** The short guide to agent(), agent.start() and llm(), sent while the session's Code Mode has them. */
export const instructions = (enabled: boolean, canSpawnAgents = true, batch = false): Instructions.List =>
  Instructions.make({
    key: instructionsKey,
    codec: instructionsCodec,
    read: Effect.succeed(
      !enabled ? Instructions.removed : `${canSpawnAgents ? guide : llmOnlyGuide}${batch ? batchGuide : ""}`,
    ),
    render: {
      initial: (text) => text,
      changed: (previous, current) =>
        current.startsWith(llmOnlyGuide) && previous.startsWith("## agent()")
          ? `agent() and agent.start() are no longer available in Code Mode scripts; llm() still is.\n\n${current}`
          : current,
      removed: () => "agent(), agent.start() and llm() are no longer available in Code Mode scripts.",
    },
  })

/** The script's `agent` (including `agent.start`) and `llm` globals. */
export const extension = Extension.make({
  name: "agents",
  globals: {
    agent: Host.durableFn({
      start: (args) =>
        Effect.gen(function* () {
          const input = yield* parseAgent(args)
          const run = yield* runState
          const stopped = stoppedError(run)
          if (stopped !== undefined) return yield* Effect.fail(stopped)
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          return yield* implementation.agent.start(input, execution).pipe(recordLimit(run), toError)
        }),
      wait: (data, call) =>
        Effect.gen(function* () {
          const input = yield* parseAgent(call.args)
          const run = yield* runState
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          return yield* implementation.agent.wait(data, input, execution).pipe(recordLimit(run), toError)
        }),
      cancel: (data) =>
        Effect.gen(function* () {
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          yield* implementation.agent.cancel(data, execution)
        }),
      properties: {
        start: Host.fn(
          (args) =>
            Effect.gen(function* () {
              const parsed = yield* Effect.fromResult(parseOptionsResult(StartOptions, "agent.start", args[0]))
              const run = yield* runState
              const implementation = yield* requireImplementation
              const execution = yield* CodeModeExecution.Service
              const stopped = stoppedError(run)
              if (stopped !== undefined) return yield* Effect.fail(stopped)
              const scope = Option.getOrUndefined(yield* Effect.serviceOption(Scope.Scope))
              let registered = false
              const register =
                scope === undefined
                  ? undefined
                  : (created: Worker) => {
                      if (registered) return Effect.void
                      registered = true
                      return Scope.addFinalizer(scope, Effect.suspend(() => created.close()).pipe(Effect.ignoreCause))
                    }
              // Pass `register` so implementations attach cleanup inside their own uninterruptible creation region,
              // with a fallback registration here for implementations that do not invoke onStart.
              const worker = yield* Effect.uninterruptibleMask((restore) =>
                Effect.gen(function* () {
                  const created = yield* restore(
                    implementation
                      .start(
                        {
                          ...(parsed?.agent === undefined ? {} : { agent: parsed.agent }),
                          ...(parsed?.model === undefined ? {} : { model: parsed.model }),
                          ...(parsed?.label === undefined ? {} : { label: parsed.label }),
                          gate: (effect, retries = 0) => gateCall(run, "agent", retries, effect),
                          ...(register === undefined ? {} : { onStart: register }),
                        },
                        execution,
                      )
                      .pipe(recordLimit(run), toError),
                  )
                  if (register !== undefined) yield* register(created)
                  return created
                }),
              )
              return makeHandle(run, worker)
            }),
          { type: "async" },
        ),
      },
    }),
    llm: Host.fn(
      (args) =>
        Effect.gen(function* () {
          const input = yield* Effect.fromResult(parseInputResult(LlmOptions, "llm", args[0], args[1]))
          const output = yield* Effect.fromResult(parseOutputResult("llm", input.options?.schema))
          const run = yield* runState
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          const call = Effect.suspend(() =>
            implementation.llm(
              {
                prompt: input.prompt,
                ...(input.options?.model === undefined ? {} : { model: input.options.model }),
                ...(input.options?.system === undefined ? {} : { system: input.options.system }),
                ...(output === undefined ? {} : { output }),
              },
              execution,
            ),
          )
          return yield* runCall(run, "llm", input.options?.retries ?? 0, call)
        }),
      {
        type: "async",
        idempotent: true,
        properties: {
          batch: Host.durableFn({
            start: (args) =>
              Effect.gen(function* () {
                const input = yield* parseBatch(args)
                const run = yield* runState
                if (run.stopped !== undefined)
                  return yield* Effect.fail(
                    new Error(`llm.batch() was not started: an earlier call hit a limit (${run.stopped}).`),
                  )
                const batch = yield* requireBatch
                const execution = yield* CodeModeExecution.Service
                return yield* batch.start(input, execution).pipe(recordLimit(run), toError)
              }),
            wait: (data, call) =>
              Effect.gen(function* () {
                const input = yield* parseBatch(call.args)
                const run = yield* runState
                const batch = yield* requireBatch
                const execution = yield* CodeModeExecution.Service
                return yield* batch.wait(data, input, execution).pipe(recordLimit(run), toError)
              }),
            cancel: (data) =>
              Effect.gen(function* () {
                const batch = yield* requireBatch
                const execution = yield* CodeModeExecution.Service
                yield* batch.cancel(data, execution)
              }),
          }),
        },
      },
    ),
  },
})

/** A row for the execute call's progress, like fetch's: which global ran, and with what. */
export const display = (name: string, args: ReadonlyArray<unknown>) => {
  if (name === "agent.start") {
    const options = isRecord(args[0]) ? args[0] : {}
    return {
      ...(typeof options.label === "string" ? { label: options.label } : {}),
      ...(typeof options.agent === "string" ? { agent: options.agent } : {}),
      ...(typeof options.model === "string" ? { model: options.model } : {}),
    }
  }
  if (name === "llm.batch") {
    const options = isRecord(args[1]) ? args[1] : {}
    return {
      ...(Array.isArray(args[0]) ? { items: args[0].length } : {}),
      ...(typeof options.label === "string" ? { label: options.label } : {}),
      ...(typeof options.model === "string" ? { model: options.model } : {}),
      ...(options.schema !== undefined ? { schema: true } : {}),
    }
  }
  const prompt = typeof args[0] === "string" ? args[0] : ""
  const options = isRecord(args[1]) ? args[1] : {}
  return {
    prompt: prompt.length > 200 ? `${prompt.slice(0, 199)}…` : prompt,
    ...(typeof options.label === "string" ? { label: options.label } : {}),
    ...(name === "agent" && typeof options.agent === "string" ? { agent: options.agent } : {}),
    ...(typeof options.model === "string" ? { model: options.model } : {}),
    ...(options.schema !== undefined ? { schema: true } : {}),
  }
}

/**
 * Normalizes a JSON Schema from a script: wraps a non-object root as `{ value }` and checks that it is a JSON Schema
 * this runtime can validate against. Fails with a message for the script otherwise.
 */
export function compile(json: JsonSchema.JsonSchema, wrapped: boolean): Result.Result<Output, string> {
  // Patterns guide the model but are not enforced: a regex written by one model and run on another's output could
  // block the server.
  const codec = Result.try(() =>
    Schema.make<Schema.Codec<unknown>>(
      SchemaRepresentation.fromJsonSchemaDocument(JsonSchema.fromSchemaDraft2020_12(json), { patterns: "ignore" }).ast,
    ),
  )
  if (Result.isFailure(codec))
    return Result.fail(`schema is not a JSON Schema this runtime can validate against: ${String(codec.failure)}`)
  return Result.succeed({ json, wrapped, codec: codec.success })
}

export function output(schema: unknown): Result.Result<Output, string> {
  if (!isRecord(schema)) return Result.fail("schema must be a JSON Schema object.")
  // A script's JSON Schema is a boundary value: the codec below is what checks that it is usable.
  const json = schema as JsonSchema.JsonSchema
  if (json.type === "object") return compile(json, false)
  // Refs such as `#/$defs/item` resolve against the root, so definitions and root-only keywords move up to the wrapper.
  const { $schema, $id, $defs, definitions, ...value } = json
  return compile(
    {
      ...($schema === undefined ? {} : { $schema }),
      ...($id === undefined ? {} : { $id }),
      type: "object",
      properties: { value },
      required: ["value"],
      additionalProperties: false,
      ...($defs === undefined ? {} : { $defs }),
      ...(definitions === undefined ? {} : { definitions }),
    },
    true,
  )
}

/** Checks a model's answer against `output`; the failure lists what to fix, for the model to try again. */
export function check(output: Output, value: unknown): Result.Result<unknown, string> {
  const decoded = Schema.decodeUnknownResult(output.codec)(value, { errors: "all" })
  if (Result.isSuccess(decoded))
    return Result.succeed(output.wrapped && isRecord(decoded.success) ? decoded.success.value : decoded.success)
  const issues = formatter(decoded.failure.issue).issues
  const lines = issues.slice(0, 8).map((issue) => `- ${path(output, issue.path) || "root"}: ${issue.message}`)
  if (issues.length > 8) lines.push(`- ...and ${issues.length - 8} more`)
  return Result.fail(lines.join("\n"))
}

const formatter = SchemaIssue.makeFormatterStandardSchemaV1()

const path = (output: Output, segments: ReadonlyArray<PropertyKey | { readonly key: PropertyKey }> | undefined) =>
  (segments ?? [])
    .map((segment) => (typeof segment === "object" ? segment.key : segment))
    .slice(output.wrapped ? 1 : 0)
    .reduce<string>(
      (text, key) =>
        typeof key === "number" ? `${text}[${key}]` : text === "" ? String(key) : `${text}.${String(key)}`,
      "",
    )

type RunState = {
  stopped: string | undefined
}

// Keyed by the execution's context object, which each execute call makes anew, so stops are per script run.
const runs = new WeakMap<object, RunState>()

const runState = Effect.map(CodeModeExecution.Service, (execution) => {
  const existing = runs.get(execution)
  if (existing) return existing
  const created: RunState = { stopped: undefined }
  runs.set(execution, created)
  return created
})

const requireImplementation = Effect.gen(function* () {
  const service = yield* Service
  const implementation = yield* service.current
  if (implementation) return implementation
  return yield* Effect.fail(new Error("agent() and llm() are not available in this session."))
})

const requireBatch = Effect.gen(function* () {
  const implementation = yield* requireImplementation
  if (implementation.batch) return implementation.batch
  return yield* Effect.fail(new Error("llm.batch() is not available in this session."))
})

/** The error a call fails with once an earlier call hit a usage or rate limit. */
const stoppedError = (run: RunState) =>
  run.stopped === undefined
    ? undefined
    : new Error(`agent() was not started: an earlier call hit a limit (${run.stopped}).`)

const recordLimit =
  (run: RunState) =>
  <A>(effect: Effect.Effect<A, CallError>) =>
    effect.pipe(
      Effect.tapError((error) =>
        Effect.sync(() => {
          if (error.limit) run.stopped ??= error.message
        }),
      ),
    )

const toError = <A>(effect: Effect.Effect<A, CallError>) =>
  effect.pipe(Effect.mapError((error) => new Error(error.message)))

// Runs the call unless the run already hit a limit, and retries failures that are not limits. A usage or rate limit
// stops the run from starting more calls of either kind: they would fail the same way.
const gateCall = <A>(run: RunState, kind: "agent" | "llm", retries: number, call: Effect.Effect<A, CallError>) =>
  Effect.gen(function* () {
    if (run.stopped !== undefined)
      return yield* new CallError({
        message: `${kind}() was not started: an earlier call hit a limit (${run.stopped}).`,
        limit: true,
      })
    const attempt = Effect.suspend(() =>
      run.stopped === undefined
        ? call
        : Effect.fail(new CallError({ message: `an earlier call hit a limit (${run.stopped})`, limit: true })),
    )
    return yield* attempt.pipe(Effect.retry({ times: retries, while: (error) => !error.limit }), recordLimit(run))
  })

const runCall = (run: RunState, kind: "agent" | "llm", retries: number, call: Effect.Effect<unknown, CallError>) =>
  gateCall(run, kind, retries, call).pipe(toError)

// A handle's own asynchronous method: returning an Effect inside Effect.succeed hands the script a Promise rather
// than blocking the VM synchronously (matching CodeModeBun's BunFile methods).
const later =
  <Args extends ReadonlyArray<unknown>, A, E, R>(run: (...args: Args) => Effect.Effect<A, E, R>) =>
  (...args: Args) =>
    Effect.succeed(run(...args))

const makeHandle = (run: RunState, worker: Worker) => ({
  id: worker.id,
  // Call worker.ask synchronously inside later() so the ask registers in JS call order before any following ask()/stop()/close().
  ask: later((message: unknown, options?: unknown) => {
    const parsed = parseInputResult(AskOptions, "handle.ask", message, options)
    if (Result.isFailure(parsed)) return Effect.fail(parsed.failure)
    const parsedOutput = parseOutputResult("handle.ask", parsed.success.options?.schema)
    if (Result.isFailure(parsedOutput)) return Effect.fail(parsedOutput.failure)
    const stopped = stoppedError(run)
    if (stopped !== undefined) return Effect.fail(stopped)
    const retries = parsed.success.options?.retries
    return worker
      .ask({
        message: parsed.success.prompt,
        ...(parsedOutput.success === undefined ? {} : { output: parsedOutput.success }),
        ...(retries === undefined ? {} : { retries }),
      })
      .pipe(recordLimit(run), toError)
  }),
  jobs: later(() => worker.jobs().pipe(toError)),
  stop: later(() => worker.stop().pipe(toError)),
  close: later(() => worker.close()),
})

const Retries = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 3 }))

const StartOptions = Schema.Struct({
  agent: Schema.optional(Schema.String),
  model: Schema.optional(Schema.String),
  label: Schema.optional(Schema.String),
})

const AskOptions = Schema.Struct({
  schema: Schema.optional(Schema.Unknown),
  retries: Schema.optional(Retries),
})

const AgentOptions = Schema.Struct({ ...StartOptions.fields, ...AskOptions.fields })

const LlmOptions = Schema.Struct({
  model: Schema.optional(Schema.String),
  system: Schema.optional(Schema.String),
  label: Schema.optional(Schema.String),
  schema: Schema.optional(Schema.Unknown),
  retries: Schema.optional(Retries),
})

const BatchOptions = Schema.Struct({
  model: Schema.optional(Schema.String),
  system: Schema.optional(Schema.String),
  label: Schema.optional(Schema.String),
  schema: Schema.optional(Schema.Unknown),
  maxTokens: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 128_000 }))),
})

/** Output tokens each `llm.batch()` answer gets without `maxTokens`: room to think, and a bounded balance hold. */
export const BATCH_MAX_TOKENS = 4096

/** The longest ID a provider batch takes for a request, the Console Batch API's `custom_id`. */
const BATCH_ID_LENGTH = 64

/** `llm.batch(items, options?)`'s arguments, the same for its start and its resumed wait. */
export const batchInput = (items: unknown, options: unknown): Result.Result<BatchInput, TypeError> => {
  if (!Array.isArray(items) || items.length === 0)
    return Result.fail(
      new TypeError("llm.batch(items, options?) needs a non-empty array of prompts or { id, prompt }."),
    )
  const parsed: Array<BatchItem> = []
  const seen = new Set<string>()
  for (const [index, item] of items.entries()) {
    const id = typeof item === "string" ? String(index) : isRecord(item) ? item.id : undefined
    const prompt = typeof item === "string" ? item : isRecord(item) ? item.prompt : undefined
    if (typeof prompt !== "string" || prompt.trim() === "")
      return Result.fail(new TypeError(`llm.batch(): items[${index}] needs a non-empty prompt.`))
    if (typeof id !== "string" || id === "" || id.length > BATCH_ID_LENGTH)
      return Result.fail(
        new TypeError(`llm.batch(): items[${index}].id must be a string of 1 to ${BATCH_ID_LENGTH} characters.`),
      )
    if (seen.has(id)) return Result.fail(new TypeError(`llm.batch(): items[${index}].id ${id} appears more than once.`))
    seen.add(id)
    parsed.push({ id, prompt })
  }
  return Result.flatMap(parseOptionsResult(BatchOptions, "llm.batch", options), (parsedOptions) =>
    Result.map(parseOutputResult("llm.batch", parsedOptions?.schema), (output) => ({
      items: parsed,
      ...(parsedOptions?.model === undefined ? {} : { model: parsedOptions.model }),
      ...(parsedOptions?.system === undefined ? {} : { system: parsedOptions.system }),
      ...(output === undefined ? {} : { output }),
      maxTokens: parsedOptions?.maxTokens ?? BATCH_MAX_TOKENS,
    })),
  )
}

const parseBatch = (args: ReadonlyArray<unknown>) => Effect.fromResult(batchInput(args[0], args[1]))

const parseOptionsResult = <
  S extends typeof AgentOptions | typeof LlmOptions | typeof StartOptions | typeof AskOptions | typeof BatchOptions,
>(
  options: S,
  name: string,
  value: unknown,
): Result.Result<S["Type"] | undefined, TypeError> => {
  if (value === undefined) return Result.succeed(undefined)
  const decoded = Schema.decodeUnknownResult(options)(value, { errors: "all", onExcessProperty: "error" })
  if (Result.isSuccess(decoded)) return Result.succeed(decoded.success as S["Type"])
  const keys = Object.keys(options.fields).join(", ")
  return Result.fail(
    new TypeError(`${name}() options are invalid (valid options: ${keys}): ${decoded.failure.message}`),
  )
}

const parseInputResult = <S extends typeof AgentOptions | typeof LlmOptions | typeof AskOptions>(
  options: S,
  name: string,
  prompt: unknown,
  value: unknown,
): Result.Result<{ readonly prompt: string; readonly options: S["Type"] | undefined }, TypeError> => {
  if (typeof prompt !== "string" || prompt.trim() === "")
    return Result.fail(new TypeError(`${name}(prompt, options?) needs a non-empty prompt string.`))
  return Result.map(parseOptionsResult(options, name, value), (parsed) => ({ prompt, options: parsed }))
}

const parseOutputResult = (name: string, schema: unknown): Result.Result<Output | undefined, TypeError> => {
  if (schema === undefined) return Result.succeed(undefined)
  const result = output(schema)
  if (Result.isSuccess(result)) return Result.succeed(result.success)
  return Result.fail(new TypeError(`${name}(): ${result.failure}`))
}

// The arguments cross to start and wait alike, so a resumed wait rebuilds the same input from call.args.
const parseAgent = (args: ReadonlyArray<unknown>) =>
  Effect.gen(function* () {
    const input = yield* Effect.fromResult(parseInputResult(AgentOptions, "agent", args[0], args[1]))
    const output = yield* Effect.fromResult(parseOutputResult("agent", input.options?.schema))
    return {
      prompt: input.prompt,
      ...(input.options?.agent === undefined ? {} : { agent: input.options.agent }),
      ...(input.options?.model === undefined ? {} : { model: input.options.model }),
      ...(input.options?.label === undefined ? {} : { label: input.options.label }),
      ...(output === undefined ? {} : { output }),
      retries: input.options?.retries ?? 0,
    } satisfies AgentInput
  })

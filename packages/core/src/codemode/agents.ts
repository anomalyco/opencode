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
import type { Agent } from "../agent.js"
import { PermissionPolicy } from "../permission/policy.js"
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

/** Snapshots the worker sessions this process holds open handles for. */
export function openWorkerIDs(): ReadonlySet<string> {
  return new Set(openWorkers)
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

/**
 * What a durable agent() call keeps across a suspend: the child session its wait reconnects to.
 * Saved in Code Mode snapshots: any change must bump `RUN_STATE_FORMAT` (codemode/tool.ts).
 */
export type AgentData = {
  readonly childSessionID: string
}

/** Wraps each LLM turn a worker runs with rate-limit circuit breaking and retries. */
export type TurnGate = <A>(effect: Effect.Effect<A, CallError>, retries?: number) => Effect.Effect<A, CallError>

export interface StartInput {
  readonly agent?: string
  readonly model?: string
  readonly label?: string
  readonly gate: TurnGate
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
}

export interface Interface {
  /** Installs the implementation for this Location until the scope closes. */
  readonly register: (implementation: Implementation) => Effect.Effect<void, never, Scope.Scope>
  readonly current: Effect.Effect<Implementation | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/CodeModeAgents") {}

const layer = Layer.effect(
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

export function available(agents: readonly Agent.Info[], policy: PermissionPolicy.Policy) {
  return agents
    .filter(
      (agent) =>
        agent.mode !== "primary" &&
        !agent.hidden &&
        PermissionPolicy.evaluate(policy, "subagent", agent.id).effect !== "deny",
    )
    .map((agent) => agent.id)
    .sort()
}

export const roles = (ids: readonly string[]) =>
  ids.length ? `Available subagents: ${ids.join(", ")}` : "No subagents are available."

// prettier-ignore
const guide = (ids: readonly string[]) => `## agent(), agent.start() and llm() in Code Mode

Inside \`execute\`, these globals accept an optional options object. Unknown keys are errors.
- \`await agent(prompt, { schema?, agent?, model?, label?, retries? })\` runs one child with tools and no parent history, waits for it, and returns its final text or a value checked against \`schema\` (a JSON Schema object). The child is a full subagent run; \`agent()\` stops anything it left running when the call ends.
- \`const w = await agent.start({ agent?, model?, label? })\` starts a reusable worker that keeps its history for this script. \`await w.ask(message, { schema?, retries? })\` runs one turn and returns its reply, or a value checked against \`schema\`. \`w.id\` is its transcript ID. \`await w.jobs()\` lists its running background jobs as \`{ id, kind: "shell" | "codemode", title, command?, status: "running", startedAt }\`. \`await w.stop()\` interrupts active and queued work but leaves the handle open; \`await w.close()\` disposes of it.
- \`await llm(prompt, { schema?, system?, model?, label?, retries? })\` makes one stateless model call with no tools or history. Without \`schema\` it returns text; with \`schema\` it returns the checked value, so do not parse it. Use it to classify, extract, summarize or judge text the script already has.

\`agent\` is the subagent role. ${roles(ids)} ${ids.includes("general") ? 'The default is "general".' : ids.length ? "Specify a role explicitly." : "Use llm() for tool-free calls."} \`model\` is \`"providerID/modelID"\` or \`"providerID/modelID#variant"\`; omit it to inherit, and find ids and variants with \`tools.opencode.models\`. \`label\` titles the call's progress row and any child session, not the prompt. \`system\` is an instruction separate from \`prompt\`. \`retries\` allows 0–3 extra attempts on failure. Use it instead of a manual retry loop. After any usage or rate limit, no more calls start. Read a small shared file once and include it in worker prompts instead of having each worker read it.

In these examples, set \`role\` to an available subagent ID. Reuse one worker when later turns need earlier context:
\`\`\`js
const w = await agent.start({ agent: role, label: "docs" })
try {
  const names = await w.ask("Find documented features", {
    schema: { type: "array", items: { type: "string" } },
  })
  if (!names.length) return []
  return await w.ask(\`Explain \${names[0]}\`, { retries: 2 })
} finally {
  await w.close()
}
\`\`\`

A worker belongs to the script that started it. It closes when that script ends, including failure or interruption; a script that moves to the background keeps its workers until it finishes. Closed workers stay readable in history but cannot be prompted, so do not keep a handle for a later script.

Independent calls run together when started before awaiting. When some may fail, keep each item's identity and skip its dependent work on rejection:
\`\`\`js
const settled = await Promise.allSettled(items.map((item) => agent(\`Review \${item.id}\`, { agent: role, label: item.id })))
return settled.map((r, i) => r.status === "fulfilled" ? { item: items[i], reply: r.value } : { failed: items[i].id })
\`\`\`
If a later required step fails, return the requested failure value or propagate it rather than an earlier answer. Await every call whose result or cleanup matters. The \`codemode-agents\` skill has advanced fan-out, verification and reuse patterns.`

// prettier-ignore
const llmOnlyGuide = `## llm() in Code Mode

Scripts you run with \`execute\` also have this global:
- \`await llm(prompt, { schema?, system?, model?, label?, retries? })\` makes one model call with no tools or history. Without \`schema\` it returns text; with \`schema\` it returns the value checked against that JSON Schema, so do not parse it. \`system\` is an instruction separate from \`prompt\`. Without a \`#variant\`, \`llm()\` prefers the model's \`low\` variant, then \`minimal\`, then \`none\`, when available; pass \`model: "providerID/modelID#variant"\` to choose another, using \`tools.opencode.models\` for ids and variants. \`label\` titles the call in progress. \`retries\` allows 0–3 extra attempts on failure. Use it for text the script already has. After any usage or rate limit, no more calls start.`

const instructionsKey = Instructions.Key.make("core/codemode-agents")
const instructionsCodec = Schema.toCodecJson(Schema.String)

/** The short guide to agent(), agent.start() and llm(), sent while the session's Code Mode has them. */
export const instructions = (enabled: boolean, canSpawnAgents = true, ids: readonly string[] = []): Instructions.List =>
  Instructions.make({
    key: instructionsKey,
    codec: instructionsCodec,
    read: Effect.succeed(!enabled ? Instructions.removed : canSpawnAgents ? guide(ids) : llmOnlyGuide),
    render: {
      initial: (text) => text,
      changed: (previous, current) =>
        current === llmOnlyGuide && previous.startsWith("## agent()")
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
      { type: "async", idempotent: true },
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

const notStarted = (kind: "agent" | "llm", stopped: string) =>
  `${kind}() was not started: an earlier call hit a limit (${stopped}).`

/** The error a call fails with once an earlier call hit a usage or rate limit. */
const stoppedError = (run: RunState) =>
  run.stopped === undefined ? undefined : new Error(notStarted("agent", run.stopped))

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
    if (run.stopped !== undefined) return yield* new CallError({ message: notStarted(kind, run.stopped), limit: true })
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

const parseOptionsResult = <
  S extends typeof AgentOptions | typeof LlmOptions | typeof StartOptions | typeof AskOptions,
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

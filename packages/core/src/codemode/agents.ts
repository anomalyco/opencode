export * as CodeModeAgents from "./agents.js"

import { Extension, Host } from "@opencode/codemode"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { isRecord } from "@opencode/util/record"
import {
  Context,
  Effect,
  JsonSchema,
  Layer,
  Ref,
  Result,
  Schema,
  SchemaIssue,
  SchemaRepresentation,
  Scope,
} from "effect"
import { Instructions } from "../instructions/index.js"
import { CodeModeExecution } from "./execution.js"

/** Key stored in a child session's metadata when started by Code Mode's `agent()`. */
export const METADATA_KEY = "codemodeAgent"

/** The tool an `agent()` child with a schema returns its result through. Only those children see it. */
export const OUTPUT_TOOL = "structured_output"

export interface SessionMarker {
  readonly childID: string
  readonly structured: boolean
  readonly schema?: JsonSchema.JsonSchema
  readonly wrapped?: boolean
  readonly tools?: boolean
}

/** Reads the marker written on a child session created by `agent()`, ignoring inherited parent markers. */
export function sessionMarker(
  sessionID: string,
  metadata: Readonly<Record<string, unknown>> | undefined,
): SessionMarker | undefined {
  const entry = metadata?.[METADATA_KEY]
  if (!isRecord(entry) || entry.childID !== sessionID || typeof entry.structured !== "boolean") return undefined
  return {
    childID: entry.childID,
    structured: entry.structured,
    ...(isRecord(entry.schema) ? { schema: entry.schema as JsonSchema.JsonSchema } : {}),
    ...(typeof entry.wrapped === "boolean" ? { wrapped: entry.wrapped } : {}),
    ...(typeof entry.tools === "boolean" ? { tools: entry.tools } : {}),
  }
}

/** A schema a script passed, ready to send to a model and to check its answer against. */
export interface Output {
  /** Sent to the model. Its root is always an object; another root is wrapped as `{ value }`. */
  readonly json: JsonSchema.JsonSchema
  /** True when `json` wraps the script's schema in `{ value }`, so the answer is unwrapped before the script gets it. */
  readonly wrapped: boolean
  readonly codec: Schema.Codec<unknown>
}

export const EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"] as const
export type Effort = (typeof EFFORTS)[number]

export interface AgentInput {
  readonly prompt: string
  readonly agent?: string
  readonly model?: string
  readonly effort?: Effort
  readonly label?: string
  readonly output?: Output
  /** Extra attempts after a failure that is not a usage or rate limit. */
  readonly retries?: number
}

/** What a durable agent() call keeps across a suspend: the child session its wait reconnects to. */
export type AgentData = {
  readonly childSessionID: string
}

export interface LlmInput {
  readonly prompt: string
  readonly model?: string
  readonly effort?: Effort
  readonly system?: string
  readonly output?: Output
}

/** A failed agent() or llm() call. `limit` marks a usage, quota or rate limit, which stops the run starting more. */
export class CallError extends Schema.TaggedError<CallError>()("CodeModeAgents.CallError", {
  message: Schema.String,
  limit: Schema.Boolean,
}) {}

type Execution = CodeModeExecution.Service["Service"]

/** What runs agent() and llm() for a session; the codemode-agents plugin provides it. */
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
  readonly llm: (input: LlmInput, execution: Execution) => Effect.Effect<unknown, CallError>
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
const guide = `## agent() and llm() in Code Mode

Scripts you run with \`execute\` also have these globals:
- \`await agent(prompt, { schema?, agent?, model?, effort?, label?, retries? })\` starts a subagent (default \`"general"\`, use \`"explore"\` for read-only work) in its own child session, waits for it, and returns its final text — or a value checked against \`schema\` (a JSON Schema object).
- \`await llm(prompt, { schema?, system?, model?, effort?, label?, retries? })\` makes one fast model call with no tools and no history (defaults to low reasoning effort). Use it whenever the script already has the text to classify, extract, summarize or verify.

For speed, put scouting, per-item pipelining (\`Promise.all(items.map(async (item) => { const a = await ...; const b = a.flagged ? await ... : null; return ... }))\`), and writing final files in ONE \`execute\` call instead of bouncing intermediate results back to the main session between turns. Read small shared files once in the script and include them in prompts instead of having every worker re-read them. Pass \`effort: "low"\` to \`agent()\` for mechanical stages; omit or pass \`"high"\` for harder reasoning. After any usage/rate limit, no more calls start.

Each \`agent()\` is a full subagent run. Start agents only when the user asks for parallel agents, multi-agent work or a workflow; otherwise describe what a script would do and ask. Load the \`codemode-agents\` skill only if you need advanced multi-stage patterns.`

const instructionsKey = Instructions.Key.make("core/codemode-agents")
const instructionsCodec = Schema.toCodecJson(Schema.String)

/** The short guide to agent() and llm(), sent while the session's Code Mode has them. */
export const instructions = (enabled: boolean): Instructions.List =>
  Instructions.make({
    key: instructionsKey,
    codec: instructionsCodec,
    read: Effect.succeed(enabled ? guide : Instructions.removed),
    render: {
      initial: (text) => text,
      changed: (previous, current) => (previous === current ? undefined : current),
      removed: () => "agent() and llm() are no longer available in Code Mode scripts.",
    },
  })

/** The script's `agent` and `llm` globals. Both accept a plain JSON Schema in `options.schema`. */
export const extension = Extension.make({
  name: "agents",
  globals: {
    agent: Host.durableFn({
      start: (args) =>
        Effect.gen(function* () {
          const input = yield* parseAgent(args)
          const run = yield* runState
          if (run.stopped !== undefined)
            return yield* Effect.fail(
              new Error(`agent() was not started: an earlier call hit a limit (${run.stopped}).`),
            )
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          return yield* implementation.agent.start(input, execution).pipe(
            Effect.tapError((error) => recordLimit(run, error)),
            Effect.mapError((error) => new Error(error.message)),
          )
        }),
      wait: (data, call) =>
        Effect.gen(function* () {
          const input = yield* parseAgent(call.args)
          const run = yield* runState
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          return yield* implementation.agent.wait(data, input, execution).pipe(
            Effect.tapError((error) => recordLimit(run, error)),
            Effect.mapError((error) => new Error(error.message)),
          )
        }),
      cancel: (data) =>
        Effect.gen(function* () {
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          yield* implementation.agent.cancel(data, execution)
        }),
    }),
    llm: Host.fn(
      (args) =>
        Effect.gen(function* () {
          const input = yield* parseInput(LlmOptions, "llm", args[0], args[1])
          const output = yield* parseOutput("llm", input.options?.schema)
          const run = yield* runState
          const implementation = yield* requireImplementation
          const execution = yield* CodeModeExecution.Service
          const call = implementation.llm(
            {
              prompt: input.prompt,
              ...(input.options?.model === undefined ? {} : { model: input.options.model }),
              ...(input.options?.effort === undefined ? {} : { effort: input.options.effort }),
              ...(input.options?.system === undefined ? {} : { system: input.options.system }),
              ...(output === undefined ? {} : { output }),
            },
            execution,
          )
          return yield* runCall(run, "llm", input.options?.retries ?? 0, call)
        }),
      { type: "async", idempotent: true },
    ),
  },
})

/** A row for the execute call's progress, like fetch's: which global ran, and with what. */
export const display = (name: string, args: ReadonlyArray<unknown>) => {
  const prompt = typeof args[0] === "string" ? args[0] : ""
  const options = isRecord(args[1]) ? args[1] : {}
  return {
    prompt: prompt.length > 200 ? `${prompt.slice(0, 199)}…` : prompt,
    ...(typeof options.label === "string" ? { label: options.label } : {}),
    ...(name === "agent" && typeof options.agent === "string" ? { agent: options.agent } : {}),
    ...(typeof options.model === "string" ? { model: options.model } : {}),
    ...(typeof options.effort === "string" ? { effort: options.effort } : {}),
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
  const wrapped = json.type !== "object"
  const root: JsonSchema.JsonSchema = wrapped
    ? { type: "object", properties: { value: json }, required: ["value"], additionalProperties: false }
    : json
  return compile(root, wrapped)
}

/** Returns the unwrapped user schema for prompt-JSON mode (so non-object roots aren't wrapped in `{ value }`). */
export function rawSchema(output: Output): JsonSchema.JsonSchema {
  if (!output.wrapped) return output.json
  const properties = output.json.properties
  if (isRecord(properties) && isRecord(properties.value)) return properties.value as JsonSchema.JsonSchema
  return output.json
}

/**
 * Checks a JSON value extracted from text against `output`.
 * When `unwrapped` is true (prompt-JSON mode), non-object roots are expected directly rather than inside `{ value }`.
 * When `unwrapped` is false (text fallback from tool mode), accepts either `{ value }` or the unwrapped value.
 */
export function checkValue(output: Output, value: unknown, unwrapped: boolean): Result.Result<unknown, string> {
  if (unwrapped) return check(output, output.wrapped ? { value } : value)
  const direct = check(output, value)
  if (Result.isSuccess(direct) || !output.wrapped) return direct
  const fallback = check(output, { value })
  if (Result.isSuccess(fallback)) return fallback
  return isRecord(value) && "value" in value ? direct : fallback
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

const recordLimit = (run: RunState, error: CallError) =>
  Effect.sync(() => {
    if (error.limit) run.stopped ??= error.message
  })

// Runs the call unless the run already hit a limit, and retries failures that are not limits. A usage or rate limit
// stops the run from starting more calls of either kind: they would fail the same way.
const runCall = (run: RunState, kind: "agent" | "llm", retries: number, call: Effect.Effect<unknown, CallError>) =>
  Effect.gen(function* () {
    if (run.stopped !== undefined)
      return yield* Effect.fail(new Error(`${kind}() was not started: an earlier call hit a limit (${run.stopped}).`))
    const attempt = Effect.suspend(() =>
      run.stopped === undefined
        ? call
        : Effect.fail(new CallError({ message: `an earlier call hit a limit (${run.stopped})`, limit: true })),
    )
    return yield* attempt.pipe(
      Effect.retry({ times: retries, while: (error) => !error.limit }),
      Effect.tapError((error) => recordLimit(run, error)),
      Effect.mapError((error) => new Error(error.message)),
    )
  })

const Retries = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 3 }))
const EffortSchema = Schema.Literals(EFFORTS)

const AgentOptions = Schema.Struct({
  agent: Schema.optional(Schema.String),
  model: Schema.optional(Schema.String),
  effort: Schema.optional(EffortSchema),
  label: Schema.optional(Schema.String),
  schema: Schema.optional(Schema.Unknown),
  retries: Schema.optional(Retries),
})

const LlmOptions = Schema.Struct({
  model: Schema.optional(Schema.String),
  effort: Schema.optional(EffortSchema),
  system: Schema.optional(Schema.String),
  label: Schema.optional(Schema.String),
  schema: Schema.optional(Schema.Unknown),
  retries: Schema.optional(Retries),
})

const parseInput = <S extends typeof AgentOptions | typeof LlmOptions>(
  options: S,
  name: string,
  prompt: unknown,
  value: unknown,
) => {
  if (typeof prompt !== "string" || prompt.trim() === "")
    return Effect.fail(new TypeError(`${name}(prompt, options?) needs a non-empty prompt string.`))
  if (value === undefined) return Effect.succeed({ prompt, options: undefined })
  const decoded = Schema.decodeUnknownResult(options)(value, { errors: "all", onExcessProperty: "error" })
  if (Result.isSuccess(decoded)) return Effect.succeed({ prompt, options: decoded.success as S["Type"] })
  const keys = Object.keys(options.fields).join(", ")
  return Effect.fail(
    new TypeError(`${name}() options are invalid (valid options: ${keys}): ${decoded.failure.message}`),
  )
}

const parseOutput = (name: string, schema: unknown) => {
  if (schema === undefined) return Effect.succeed(undefined)
  const result = output(schema)
  if (Result.isSuccess(result)) return Effect.succeed(result.success)
  return Effect.fail(new TypeError(`${name}(): ${result.failure}`))
}

// The arguments cross to start and wait alike, so a resumed wait rebuilds the same input from call.args.
const parseAgent = (args: ReadonlyArray<unknown>) =>
  Effect.gen(function* () {
    const input = yield* parseInput(AgentOptions, "agent", args[0], args[1])
    const output = yield* parseOutput("agent", input.options?.schema)
    return {
      prompt: input.prompt,
      ...(input.options?.agent === undefined ? {} : { agent: input.options.agent }),
      ...(input.options?.model === undefined ? {} : { model: input.options.model }),
      ...(input.options?.effort === undefined ? {} : { effort: input.options.effort }),
      ...(input.options?.label === undefined ? {} : { label: input.options.label }),
      ...(output === undefined ? {} : { output }),
      retries: input.options?.retries ?? 0,
    } satisfies AgentInput
  })

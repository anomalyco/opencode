import { Cause, Context, Effect, Exit, Schema } from "effect"
import { diagnostic } from "./diagnostic.js"
import type { Extension } from "./extension.js"
import { scanProgram, scanTools } from "./scan.js"
import { hooked, type Services, type ToolDescription, ToolRuntime } from "./tool-runtime.js"
import type { Tools } from "./tools.js"
import {
  formatLocation,
  fromBytes,
  globalNames,
  Host,
  // Code Mode exports its own Runtime type.
  Runtime as Language,
  type Snapshot,
  SnapshotError,
  type SnapshotHeader,
  toBytes,
} from "psychoscript/effect"

export const SuspendError: typeof Language.SuspendError = Language.SuspendError
export type SuspendError = Language.SuspendError
export { formatLocation, fromBytes, scanProgram, scanTools, SnapshotError, toBytes }
export type { Snapshot, SnapshotHeader }

/** A program parsed and compiled by `compile`, which `execute` and `program` run as they would its source. */
export type Script = Language.Script

const compiler = Language.make()

/** Compiles a program without running it, or gives the `Diagnostic` a run of it would fail with first. */
export const compile = (
  code: string,
): { readonly ok: true; readonly value: Script } | { readonly ok: false; readonly error: Diagnostic } => {
  const compiled = compiler.compile(code)
  return compiled.ok ? compiled : { ok: false, error: diagnostic(compiled.error) }
}

/** A tool call admitted during an execution. */
export type {
  CallResult,
  ExtensionInvocation,
  Hooks,
  ToolCall,
  ToolDescription,
  ToolInvocation,
} from "./tool-runtime.js"
/** Signature-construction helpers for host-owned catalog instructions. */
export { searchSignature, toolExpression } from "./tool-runtime.js"

/** Resource budgets enforced independently during each CodeMode program execution. */
export type ExecutionLimits = {
  /**
   * Wall-clock milliseconds before interruption. Result delivery waits for tool cleanup.
   * No default: absent means no timeout.
   */
  readonly timeoutMs?: number
  /** Maximum number of tool calls admitted by the runtime. No default: absent means unlimited. */
  readonly maxToolCalls?: number
  /**
   * Maximum UTF-8 bytes retained from the result and logs. Warnings have a separate equal budget;
   * truncation notices and host formatting are additional.
   */
  readonly maxOutputBytes?: number
}

export type ResolvedExecutionLimits = {
  readonly timeoutMs: number | undefined
  readonly maxToolCalls: number | undefined
  readonly maxOutputBytes: number | undefined
}

/** Options for one run of a runtime's program: `Runtime.execute`, `Runtime.program`, and `Runtime.resume`. */
export type RunOptions = {
  /**
   * Which of the runtime's extensions this run gets as globals; all of them by default. Each must be one the runtime
   * was made with, so its services are already part of the runtime's environment. A resumed run needs the ones it
   * started with.
   */
  readonly extensions?: ReadonlyArray<Extension>
}

/** Options for `Runtime.program`. */
export type ProgramOptions = RunOptions & {
  /** Names this run's host calls (`<runId>:<callId>`); a random UUID by default. */
  readonly runId?: string
}

/** How `program.suspend` saves a run's state. */
export type SuspendOptions = {
  /** The most bytes a saved state may take; a larger one fails the suspend, and the run goes on. */
  readonly maxBytes?: number
}

/** Configuration shared by `CodeMode.make` and `CodeMode.execute`. */
export type Options<Provided extends Record<string, unknown> = {}, Extensions extends ReadonlyArray<Extension> = []> = {
  /** Explicit tools exposed to the program as `tools`. */
  tools?: Provided & Tools<Services<Provided>>
  /** Hooks around every tool and extension call the program makes; see `Hooks`. */
  hooks?: ToolRuntime.Hooks<Environment<Provided, Extensions>>
  /** Host functions and values exposed as globals, also importable by Node module name; see `Extension.make`. */
  extensions?: Extensions
  /** Resource limits enforced on each execution. Time counts active time only, across every resume of a run. */
  limits?: ExecutionLimits
}

/** The Effect environment an execution needs: what the tools and the extensions' Effect globals require. */
export type Environment<Provided extends Record<string, unknown>, Extensions extends ReadonlyArray<Extension>> =
  | Services<Provided>
  | Extension.Services<Extensions[number]>

/** Options for one CodeMode execution. */
export type ExecuteOptions<
  Provided extends Record<string, unknown> = {},
  Extensions extends ReadonlyArray<Extension> = [],
> = Options<Provided, Extensions> & {
  /** Source for one program in the supported JavaScript subset. */
  code: string
  /** Read-only JSON values bound in the program's outer global scope (shadowable by top-level declarations). */
  bindings?: Readonly<Record<string, DataValue>>
}

/** A JSON value that can cross the confined interpreter boundary. */
export type DataValue = Schema.Json

/** Schema for a host tool input containing CodeMode source. */
export const Input = Schema.Struct({ code: Schema.String })
export type Input = typeof Input.Type

export const DiagnosticKind = Schema.Literals([
  "ParseError",
  "UnsupportedSyntax",
  "UnknownTool",
  "InvalidToolInput",
  "InvalidToolOutput",
  "InvalidDataValue",
  "ToolCallLimitExceeded",
  "TimeoutExceeded",
  "ToolFailure",
  "ExecutionFailure",
  "Truncated",
])
/** Stable categories produced by program, schema, tool, limit, and truncation diagnostics. */
export type DiagnosticKind = typeof DiagnosticKind.Type

export const Diagnostic = Schema.Struct({
  kind: DiagnosticKind,
  message: Schema.String,
  location: Schema.optionalKey(Schema.Struct({ line: Schema.Number, column: Schema.Number })),
  suggestions: Schema.optionalKey(Schema.Array(Schema.String)),
})
/** A normalized program diagnostic safe to return across an agent tool boundary. */
export type Diagnostic = typeof Diagnostic.Type

const ToolCallSchema = Schema.Struct({ name: Schema.String })
export const Success = Schema.Struct({
  ok: Schema.Literal(true),
  value: Schema.Json,
  warnings: Schema.optionalKey(Schema.Array(Diagnostic)),
  logs: Schema.optionalKey(Schema.Array(Schema.String)),
  truncated: Schema.optionalKey(Schema.Boolean),
  toolCalls: Schema.Array(ToolCallSchema),
})
/** Successful execution after the result has crossed the plain-data boundary. */
export type Success = typeof Success.Type

export const Failure = Schema.Struct({
  ok: Schema.Literal(false),
  error: Diagnostic,
  logs: Schema.optionalKey(Schema.Array(Schema.String)),
  truncated: Schema.optionalKey(Schema.Boolean),
  toolCalls: Schema.Array(ToolCallSchema),
})
/** Failed execution with calls admitted before the diagnostic was produced. */
export type Failure = typeof Failure.Type

/** Schema for the structured success or diagnostic returned by CodeMode execution. */
export const Result = Schema.Union([Success, Failure])
/** Result of executing a CodeMode program. Program failures are data, not Effect failures. */
export type Result = typeof Result.Type

/** A run stopped by `program.suspend`: its whole state, to resume with `Runtime.resume`. */
export type Suspended = {
  readonly ok: "suspended"
  readonly state: Snapshot
}

/** How a run of a program ended: its result, or its saved state once suspended. */
export type Outcome = Result | Suspended

/** Reusable confined runtime over explicit tools and extensions. */
export type Runtime<R = never> = {
  readonly catalog: ReadonlyArray<ToolDescription>
  readonly execute: (
    code: string | Script,
    bindings?: Readonly<Record<string, DataValue>>,
    options?: RunOptions,
  ) => Effect.Effect<Result, never, R>
  /** A program ready to run once; nothing runs until `program.run()`. */
  readonly program: (
    code: string | Script,
    bindings?: Readonly<Record<string, DataValue>>,
    options?: ProgramOptions,
  ) => Program<R>
  /**
   * A suspended run (its `state`, or that state as bytes) as a program to continue in this runtime, which must be the
   * same build with the same extensions. The state is checked when it runs: `run()` fails with a `SnapshotError` when
   * it can't be resumed here.
   */
  readonly resume: (state: Snapshot | Uint8Array, options?: RunOptions) => Program<R, SnapshotError>
}

/**
 * One run of a program. `run()` runs it in the current fiber until it ends or is suspended, and owns its host
 * calls: interrupting `run()` interrupts them. A program runs once: running it again is a defect.
 */
export type Program<R = never, E = never> = {
  readonly run: () => Effect.Effect<Outcome, E, R>
  /**
   * Saves the run's state and stops it, at once, from another fiber: `run()` then returns the same `Suspended`, and so
   * does this. It fails with a `SuspendError`, leaving the run running, while a host call (tool, `search`, `fetch`, or
   * extension call) is in progress, or when the state can't be saved or is over `options.maxBytes`. A run that already
   * ended gives its result. Before `run()` starts, this waits for it to start.
   */
  readonly suspend: (options?: SuspendOptions) => Effect.Effect<Outcome, SuspendError>
}

const resolveExecutionLimits = (limits?: ExecutionLimits): ResolvedExecutionLimits => ({
  timeoutMs: validateLimit("timeoutMs", limits?.timeoutMs, 1),
  maxToolCalls: validateLimit("maxToolCalls", limits?.maxToolCalls, 0),
  maxOutputBytes: validateLimit("maxOutputBytes", limits?.maxOutputBytes, 0),
})

const validateLimit = (name: string, value: number | undefined, minimum: number) => {
  if (value !== undefined && (!Number.isSafeInteger(value) || value < minimum)) {
    throw new RangeError(`${name} must be a safe integer greater than or equal to ${minimum}.`)
  }
  return value
}

/** Executes one Effect-native CodeMode program without constructing a reusable runtime. */
export const execute = <
  const Provided extends Record<string, unknown>,
  const Extensions extends ReadonlyArray<Extension> = [],
>(
  options: ExecuteOptions<Provided, Extensions>,
): Effect.Effect<Result, never, Environment<Provided, Extensions>> =>
  make(options).execute(options.code, options.bindings)

/** Creates an Effect-native runtime over explicit, schema-described tools and extensions. */
export function make<
  const Provided extends Record<string, unknown> = {},
  const Extensions extends ReadonlyArray<Extension> = [],
>(options: Options<Provided, Extensions> = {}): Runtime<Environment<Provided, Extensions>> {
  type R = Environment<Provided, Extensions>
  const prepared = ToolRuntime.prepare<R>((options.tools ?? {}) as Tools<Services<Provided>>)
  const limits = resolveExecutionLimits(options.limits)
  const hooks = options.hooks ?? {}
  const extensions: ReadonlyArray<Extension> = options.extensions ?? []
  const bound = new Set([...globalNames, "tools", "search"])
  for (const extension of extensions) {
    for (const name of Object.keys(extension.globals)) {
      if (bound.has(name)) throw new TypeError(`Extension "${extension.name}" global "${name}" is already defined.`)
      bound.add(name)
    }
  }
  // One language runtime for each set of the runtime's extensions a run picks, made when first picked.
  const runtimes = new Map<string, Language.Runtime<R>>()
  const runtimeFor = (selected: ReadonlyArray<Extension> = extensions) => {
    for (const extension of selected) {
      if (!extensions.includes(extension)) {
        throw new TypeError(`Extension "${extension.name}" isn't one this runtime was made with.`)
      }
    }
    // In the runtime's order, so the same extensions picked in any order give the same globals, and resume alike.
    const picked = extensions.filter((extension) => selected.includes(extension))
    const key = picked.map((extension) => extensions.indexOf(extension)).join(",")
    const known = runtimes.get(key)
    if (known !== undefined) return known
    // The tools' and extensions' environment, which the language runtime can't infer through them.
    const made = Language.make({
      globals: (run) => ({
        ...ToolRuntime.globals(prepared, hooks, run, limits.maxToolCalls),
        ...Object.fromEntries(
          picked.flatMap((extension) =>
            Object.entries(extension.globals).map(([name, value]) => [
              name,
              extensionValue(extension, name, value, hooks),
            ]),
          ),
        ),
      }),
      // A later extension's module name wins over an earlier one's.
      modules: Object.assign({}, ...picked.map((extension) => extension.modules ?? {})),
      limits: { timeoutMs: limits.timeoutMs, maxOutputBytes: limits.maxOutputBytes },
      // Arguments cross as JSON would carry them: functions are left out and promises are awaited.
      translate: { functions: "drop", promises: "await" },
    }) as unknown as Language.Runtime<R>
    runtimes.set(key, made)
    return made
  }
  const program: Runtime<R>["program"] = (code, bindings, programOptions) =>
    reported(runtimeFor(programOptions?.extensions).program(code, { bindings, runId: programOptions?.runId }))
  return {
    get catalog() {
      return prepared.catalog
    },
    execute: (code, bindings, runOptions) =>
      Effect.suspend(() =>
        Effect.map(program(code, bindings, runOptions).run(), (ended): Result => {
          if (ended.ok !== "suspended") return ended
          return {
            ok: false,
            error: { kind: "ExecutionFailure", message: "The program suspended, which isn't supported here." },
            toolCalls: ToolRuntime.toolCalls(ended.state.header.metadata),
          }
        }),
      ),
    program,
    resume: (state, runOptions) => reported(runtimeFor(runOptions?.extensions).resume(state)),
  }
}

/**
 * An extension's global as host functions: each function, at any depth of a global object, fires the extension hooks
 * around its calls. A host function keeps its own options, so a `Host.fn`'s snapshot hooks, constructibility and
 * function-passing, a `Host.durableFn`'s start, wait and cancel, and a `Host.namespace`'s paths still apply. Other
 * values pass as they are.
 */
const extensionValue = <R>(
  extension: Extension,
  label: string,
  value: unknown,
  hooks: ToolRuntime.Hooks<R>,
): unknown => {
  if (value instanceof Host.DurableFn) return extensionDurable(extension, label, value, hooks)
  if (value instanceof Host.Namespace) return extensionNamespace(extension, label, value, hooks)
  if (value instanceof Host.Fn) return extensionFn(extension, label, value, hooks)
  if (typeof value === "function") return extensionPlain(extension, label, value, hooks)
  if (typeof value !== "object" || value === null) return value
  const prototype = Object.getPrototypeOf(value)
  if (prototype !== Object.prototype && prototype !== null) return value
  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [key, extensionValue(extension, `${label}.${key}`, item, hooks)]),
  )
}

const extensionProperties = <R>(
  extension: Extension,
  label: string,
  properties: Readonly<Record<string, unknown>> | undefined,
  hooks: ToolRuntime.Hooks<R>,
): Readonly<Record<string, unknown>> | undefined => {
  if (properties === undefined) return undefined
  const entries = Object.entries(properties)
  if (entries.length === 0) return undefined
  return Object.fromEntries(
    entries.map(([key, item]) => [key, extensionValue(extension, `${label}.${key}`, item, hooks)]),
  )
}

const AsyncFunction = (async () => {}).constructor

/** A plain extension function as a synchronous host function, asynchronous only when it is an `async` function. */
const extensionPlain = <R>(
  extension: Extension,
  name: string,
  value: Function,
  hooks: ToolRuntime.Hooks<R>,
): Host.Fn<unknown> => {
  const type = value instanceof AsyncFunction ? "async" : "sync"
  const properties = extensionProperties(extension, name, value as unknown as Readonly<Record<string, unknown>>, hooks)
  return hostFn((args, call) => observe(extension, name, type, args, call, hooks, () => value(...args)), value, {
    type,
    ...(properties === undefined ? {} : { properties }),
  })
}

/** An extension's `Host.fn`, with its options kept and its calls through the extension hooks. */
const extensionFn = <R>(
  extension: Extension,
  name: string,
  value: Host.Fn<unknown>,
  hooks: ToolRuntime.Hooks<R>,
): Host.Fn<unknown> => {
  const properties = extensionProperties(extension, name, value.properties, hooks)
  return hostFn(
    (args, call) => observe(extension, name, value.type, args, call, hooks, () => value.run(args, call)),
    value.source ?? value.run,
    value.type === "async"
      ? {
          type: "async",
          idempotent: value.idempotent,
          snapshot: value.snapshot,
          constructible: value.constructible,
          takesFunctions: value.takesFunctions,
          properties,
        }
      : {
          type: value.type,
          snapshot: value.snapshot,
          constructible: value.constructible,
          takesFunctions: value.takesFunctions,
          properties,
        },
  )
}

/** An extension's `Host.namespace`, whose resolved host functions go through the extension hooks like globals. */
const extensionNamespace = <R>(
  extension: Extension,
  name: string,
  value: Host.Namespace<unknown>,
  hooks: ToolRuntime.Hooks<R>,
): Host.Namespace<unknown> =>
  Host.namespace({
    keys: (path) => value.keys(path),
    resolve: (path) => {
      const found = value.resolve(path)
      if (found instanceof Host.DurableFn) return extensionDurable(extension, [name, ...path].join("."), found, hooks)
      if (found instanceof Host.Fn) return extensionFn(extension, [name, ...path].join("."), found, hooks)
      return found
    },
  })

/**
 * An extension's `Host.durableFn`: `extension.before` fires when `start` begins, and `extension.after` once the call
 * ends. A suspending run detaches the call instead of ending it, so its `after` waits for the resumed `wait`, and
 * `cancel` only runs, and reports `interrupted`, when the run ends for real.
 */
const extensionDurable = <R>(
  extension: Extension,
  name: string,
  value: Host.DurableFn<unknown>,
  hooks: ToolRuntime.Hooks<R>,
): Host.DurableFn<unknown> => {
  const before = hooks["extension.before"]
  const after = hooks["extension.after"]
  // The invocation of each call started in this runtime, for its after hook once the call ends.
  const invocations = new Map<string, ToolRuntime.ExtensionInvocation>()
  const invocationFor = (call: Host.DurableCall): ToolRuntime.ExtensionInvocation =>
    invocations.get(call.key) ?? { extension: extension.name, name, args: call.args }
  const invoke = (result: unknown, context: Context.Context<R>) => settled(result, context) ?? Effect.succeed(result)
  const properties = extensionProperties(extension, name, value.properties, hooks)
  return Host.durableFn<DataValue, R, Host.Properties>({
    start: (args, call) =>
      Effect.gen(function* () {
        const invocation: ToolRuntime.ExtensionInvocation = { extension: extension.name, name, args }
        invocations.set(call.key, invocation)
        const context = yield* Effect.context<R>()
        const started = Effect.suspend(() => invoke(value.start(args, call), context))
        const observed =
          after === undefined
            ? started
            : Effect.onError(started, (cause) => {
                invocations.delete(call.key)
                if (Cause.hasInterruptsOnly(cause)) return after(invocation, { status: "interrupted" })
                return after(invocation, { status: "failure", error: Cause.squash(cause) })
              })
        return (yield* before === undefined ? observed : Effect.andThen(before(invocation), observed)) as DataValue
      }),
    wait: (data, call) =>
      Effect.gen(function* () {
        const invocation = invocationFor(call)
        invocations.set(call.key, invocation)
        const context = yield* Effect.context<R>()
        const waited = Effect.suspend(() => invoke(value.wait(data, call), context))
        if (after === undefined) return yield* waited
        return yield* Effect.onExit(waited, (exit) => {
          // A suspend detaches the call: its wait runs again on resume, and its after hook with it.
          if (call.suspending()) return Effect.void
          invocations.delete(call.key)
          if (Exit.isSuccess(exit)) return after(invocation, { status: "success", value: exit.value })
          if (Cause.hasInterruptsOnly(exit.cause)) return after(invocation, { status: "interrupted" })
          return after(invocation, { status: "failure", error: Cause.squash(exit.cause) })
        })
      }),
    cancel: (data, call) =>
      Effect.gen(function* () {
        const invocation = invocationFor(call)
        const context = yield* Effect.context<R>()
        const cancelled = Effect.suspend(() => invoke(value.cancel(data, call), context))
        // The wait's interruption reports the call's end; cancel only reports it when no wait did.
        const ended =
          after === undefined || !invocations.has(call.key)
            ? cancelled
            : Effect.onExit(cancelled, () => after(invocation, { status: "interrupted" }))
        invocations.delete(call.key)
        return yield* ended
      }),
    ...(properties === undefined ? {} : { properties }),
  })
}

/** A host function with `source` as the program-visible function, so its name and length survive the hooks. */
const hostFn = (
  run: (args: ReadonlyArray<unknown>, call: Host.Call) => unknown,
  source: Function,
  options: Host.Options,
): Host.Fn<unknown> => {
  const adapted = Host.fn(run, options)
  return new Host.Fn(
    adapted.run,
    adapted.type,
    adapted.idempotent,
    adapted.snapshot,
    adapted.constructible,
    adapted.takesFunctions,
    source,
    adapted.properties,
  )
}

/**
 * Runs a host function with the `extension.before` and `extension.after` hooks. A failing before hook keeps the call
 * from reaching the host; after sees how it ended. A synchronous global's returned Promise stays pending, so the
 * program holds its promise as it would without the hooks.
 */
const observe = <R>(
  extension: Extension,
  name: string,
  type: Host.Type,
  args: ReadonlyArray<unknown>,
  call: Host.Call,
  hooks: ToolRuntime.Hooks<R>,
  run: () => unknown,
): unknown => {
  const before = hooks["extension.before"]
  const after = hooks["extension.after"]
  if (before === undefined && after === undefined) return run()
  return Effect.gen(function* () {
    const invocation: ToolRuntime.ExtensionInvocation = { extension: extension.name, name, args }
    if (before !== undefined) yield* before(invocation)
    let result: unknown
    try {
      result = run()
    } catch (reason) {
      if (after !== undefined) yield* after(invocation, { status: "failure", error: reason })
      return yield* Effect.fail(reason)
    }
    const context = yield* Effect.context<R>()
    const waited = settled(result, context)
    if (waited === undefined) {
      if (after !== undefined) yield* after(invocation, { status: "success", value: result })
      return result
    }
    const observed = hooked(invocation, undefined, after, waited, call.suspending)
    // A returned Promise is still pending once the call has run: the program holds a promise for it.
    return type === "sync" && result instanceof Promise ? observed : yield* observed
  })
}

/**
 * A host function's result as an Effect while it still has to settle: a returned Effect, a Promise, or the `HostWork`
 * psychoscript's Effect driver adapts an Effect to. A plain value has none.
 */
const settled = <R>(result: unknown, context: Context.Context<R>): Effect.Effect<unknown, unknown, R> | undefined => {
  if (Effect.isEffect(result)) return result as Effect.Effect<unknown, unknown, R>
  if (result instanceof Promise)
    return Effect.tryPromise({ try: () => result as Promise<unknown>, catch: (reason) => reason })
  if (!isHostWork(result)) return undefined
  return Effect.callback<unknown, unknown>((resume) => {
    const stop = result.start(context, (ended) =>
      resume(ended.ok ? Effect.succeed(ended.value) : Effect.fail(ended.error)),
    )
    return Effect.sync(() => stop?.())
  })
}

type HostWork = {
  readonly start: (
    context: unknown,
    done: (
      ended: { readonly ok: true; readonly value: unknown } | { readonly ok: false; readonly error: unknown },
    ) => void,
  ) => (() => void) | void
}

/**
 * `HostWork` as psychoscript's Effect driver makes it: a `Host.fn` whose function returns an Effect hands one to the
 * driver, which is private to psychoscript. It is read by shape so an extension hook can wait for that work.
 */
const isHostWork = (value: unknown): value is HostWork =>
  typeof value === "object" && value !== null && typeof (value as { readonly start?: unknown }).start === "function"

// A language program whose outcomes report the run's tool calls in place of its metadata, in a scope so extension
// finalizers always run when the program finishes, throws, times out, suspends, or is interrupted.
const reported = <R, E>(program: Language.Program<R, E>): Program<R, E> => ({
  run: () => Effect.map(program.run(), outcome).pipe(Effect.scoped),
  suspend: (options) => Effect.map(program.suspend(options), outcome),
})

// A run's outcome as Code Mode reports it: the tool calls in place of the run's metadata.
const outcome = (ended: Language.Outcome): Outcome => {
  if (ended.ok === "suspended") return ended
  const { metadata, ...result } = ended
  const toolCalls = ToolRuntime.toolCalls(metadata)
  if (!result.ok) return { ...result, error: diagnostic(result.error), toolCalls }
  const { warnings, ...value } = result
  return { ...value, ...(warnings && { warnings: warnings.map(diagnostic) }), toolCalls }
}

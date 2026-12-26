import { Effect, Schema } from "effect"
import { Diagnostic, diagnostic, DiagnosticKind } from "./diagnostic.js"
import type { Extension } from "./extension.js"
import { type BindingKind, preflightProgram, scanProgram, scanTools } from "./scan.js"
import { type Services, type ToolDescription, ToolRuntime } from "./tool-runtime.js"
import type { Tools } from "./tools.js"
import {
  formatLocation,
  fromBytes,
  globalNames,
  Host,
  moduleName,
  parseProgram,
  type Run,
  // Code Mode exports its own Runtime type.
  Runtime as Language,
  type Snapshot,
  SnapshotError,
  type SnapshotHeader,
  toBytes,
} from "psychoscript/effect"

export const SuspendError: typeof Language.SuspendError = Language.SuspendError
export type SuspendError = Language.SuspendError
export { Diagnostic, DiagnosticKind, formatLocation, fromBytes, scanProgram, scanTools, SnapshotError, toBytes }
export type { Snapshot, SnapshotHeader }

/** A program parsed and compiled by `compile`, which `execute` and `program` run as they would its source. */
export type Script = Language.Script

// Models write TypeScript out of habit, so type-only syntax is erased instead of failing the run.
const compiler = Language.make({ typescript: true })

/**
 * Warms the interpreter up once per process, so programs a long-lived process runs later stay fast. It takes about
 * 35 ms, touches no runtime or session, and never fails. Run it at startup, off the request path.
 */
export const warmup: Effect.Effect<void> = Language.warmup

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
  Unlisted,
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

/** Options for `Runtime.preflight`. */
export type PreflightOptions = RunOptions & {
  /** Persistent bindings already in scope, such as `session.bindings()` for a REPL cell. */
  readonly sessionBindings?: ReadonlyArray<SessionBinding>
  /** Skip unknown-identifier checks when outer bindings may exist outside `sessionBindings` (e.g. a concurrent cell). */
  readonly allowUnknownIdentifiers?: boolean
}

/** How `program.suspend` saves a run's state. */
export type SuspendOptions = {
  /** The most bytes a saved state may take; a larger one fails the suspend, and the run goes on. */
  readonly maxBytes?: number
}

export type SessionStore = Language.SessionStore
export type SessionBinding = Language.SessionBinding
export type SessionBindingKind = Language.SessionBindingKind
export type UnloadResult = Language.UnloadResult
export type TrimOptions = Language.TrimOptions
export type TrimResult = Language.TrimResult

/** Options for `runtime.experimental.session`. */
export type SessionOptions = ProgramOptions & {
  /** Optional blob store enabling `session.unload()` and lazy loading of unloaded bindings. */
  readonly store?: SessionStore
}

/** Options for `runtime.experimental.restore`. */
export type RestoreSessionOptions = RunOptions & {
  /** Required when restoring a session that contains unloaded bindings. */
  readonly store?: SessionStore
}

/** A persistent interpreter session whose top-level bindings survive across sequential `eval` calls. */
/** A restored REPL session along with its one-shot suspended cell program(s). */
export type ResumedSession<R = never> = {
  readonly session: Session<R>
  readonly program: Program<R, SnapshotError>
  readonly programs: ReadonlyArray<{ readonly runId: string; readonly program: Program<R, SnapshotError> }>
}

export type Session<R = never> = {
  readonly eval: (
    code: string,
    bindings?: Readonly<Record<string, DataValue>>,
    options?: { readonly runId?: string },
  ) => Effect.Effect<Result, SnapshotError, R>
  readonly program: (
    code: string,
    bindings?: Readonly<Record<string, DataValue>>,
    options?: { readonly runId?: string },
  ) => Program<R, SnapshotError>
  readonly suspend: (options?: SuspendOptions) => Effect.Effect<Suspended, SuspendError>
  readonly unload: (names?: ReadonlyArray<string>) => Effect.Effect<UnloadResult, SuspendError>
  readonly trim: (options?: TrimOptions) => Effect.Effect<TrimResult, SuspendError>
  readonly save: (options?: SuspendOptions) => Effect.Effect<Snapshot, SuspendError>
  readonly bindings: () => ReadonlyArray<SessionBinding>
}

type UnlistedResolver = (path: string) => ToolRuntime.Unlisted<any> | undefined
type UnlistedServices<U> = [U] extends [never]
  ? never
  : U extends (path: string) => ToolRuntime.Unlisted<infer R> | undefined
    ? [unknown] extends [R]
      ? never
      : R
    : never

/** Configuration shared by `CodeMode.make` and `CodeMode.execute`. */
export type Options<
  Provided extends Record<string, unknown> = {},
  Extensions extends ReadonlyArray<Extension> = [],
  Unlisted extends UnlistedResolver = UnlistedResolver,
> = {
  /** Explicit tools exposed to the program as `tools`. */
  tools?: Provided & Tools<Services<Provided>>
  /** Resolves tools outside the visible tree by canonical dotted path. */
  readonly unlisted?: Unlisted | undefined
  /** Hooks around every tool and extension call the program makes; see `Hooks`. */
  hooks?: ToolRuntime.Hooks<Environment<Provided, Extensions, Unlisted>>
  /** Host functions and values exposed as globals, also importable by Node module name; see `Extension.make`. */
  extensions?: Extensions
  /** Resource limits enforced on each execution. Time counts active time only, across every resume of a run. */
  limits?: ExecutionLimits
}

/** The Effect environment an execution needs: what the tools, unlisted resolver, and extensions' Effect globals require. */
export type Environment<
  Provided extends Record<string, unknown>,
  Extensions extends ReadonlyArray<Extension>,
  Unlisted extends UnlistedResolver = UnlistedResolver,
> = Services<Provided> | Extension.Services<Extensions[number]> | UnlistedServices<Unlisted>

/** Options for one CodeMode execution. */
export type ExecuteOptions<
  Provided extends Record<string, unknown> = {},
  Extensions extends ReadonlyArray<Extension> = [],
  Unlisted extends UnlistedResolver = UnlistedResolver,
> = Options<Provided, Extensions, Unlisted> & {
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
  /**
   * Statically checks a program for undeclared identifiers, assignments to constants, and directly awaited or
   * returned top-level calls to unknown `tools.*` paths before running it. Returns `undefined` when nothing is flagged, including when `code` fails to
   * parse so execution reports the canonical parse error.
   */
  readonly preflight: (
    code: string | Script,
    bindings?: Readonly<Record<string, DataValue>>,
    options?: PreflightOptions,
  ) => Diagnostic | undefined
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
  /**
   * Experimental APIs that may change without compatibility guarantees. A session has a real `globalThis`, saved with
   * it, whose properties bare names reach, so an extension global of that name can't start one; a one-shot program has
   * none.
   */
  readonly experimental: {
    readonly session: (bindings?: Readonly<Record<string, DataValue>>, options?: SessionOptions) => Session<R>
    readonly restore: (
      state: Snapshot | Uint8Array,
      options?: RestoreSessionOptions,
    ) => Effect.Effect<Session<R>, SnapshotError>
    readonly resume: (
      state: Snapshot | Uint8Array,
      options?: RestoreSessionOptions & { readonly runId?: string },
    ) => Effect.Effect<ResumedSession<R>, SnapshotError>
  }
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
  Unlisted extends UnlistedResolver = UnlistedResolver,
>(
  options: ExecuteOptions<Provided, Extensions, Unlisted>,
): Effect.Effect<Result, never, Environment<Provided, Extensions, Unlisted>> =>
  make(options).execute(options.code, options.bindings)

/** Creates an Effect-native runtime over explicit, schema-described tools and extensions. */
export function make<
  const Provided extends Record<string, unknown> = {},
  const Extensions extends ReadonlyArray<Extension> = [],
  Unlisted extends UnlistedResolver = UnlistedResolver,
>(options: Options<Provided, Extensions, Unlisted> = {}): Runtime<Environment<Provided, Extensions, Unlisted>> {
  type R = Environment<Provided, Extensions, Unlisted>
  const prepared = ToolRuntime.prepare<R>((options.tools ?? {}) as Tools<Services<Provided>>)
  const limits = resolveExecutionLimits(options.limits)
  const hooks = options.hooks ?? {}
  const unlisted = options.unlisted as ((path: string) => ToolRuntime.Unlisted<R> | undefined) | undefined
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
  // Captures the Run handle passed synchronously into Language.make's globals(run) during session creation/restore/resume.
  let createdRun: Run | undefined
  const pickExtensions = (selected: ReadonlyArray<Extension> = extensions) => {
    for (const extension of selected) {
      if (!extensions.includes(extension)) {
        throw new TypeError(`Extension "${extension.name}" isn't one this runtime was made with.`)
      }
    }
    // In the runtime's order, so the same extensions picked in any order give the same globals, and resume alike.
    return extensions.filter((extension) => selected.includes(extension))
  }
  const runtimeFor = (selected: ReadonlyArray<Extension> = extensions, globalObject = false) => {
    const picked = pickExtensions(selected)
    const key = `${globalObject ? "global:" : ""}${picked.map((extension) => extensions.indexOf(extension)).join(",")}`
    const known = runtimes.get(key)
    if (known !== undefined) return known
    // The tools' and extensions' environment, which the language runtime can't infer through them.
    const made = Language.make({
      globals: (run) => {
        createdRun = run
        return {
          ...ToolRuntime.globals(prepared, hooks, run, limits.maxToolCalls, unlisted),
          ...Object.fromEntries(
            picked.flatMap((extension) =>
              Object.entries(extension.globals).map(([name, value]) => [
                name,
                extensionValue(extension, name, value, hooks, run),
              ]),
            ),
          ),
        }
      },
      // A later extension's module name wins over an earlier one's.
      modules: Object.assign({}, ...picked.map((extension) => extension.modules ?? {})),
      // psychoscript's maximum; real JSON such as accessibility trees nests past its default of 32.
      limits: { timeoutMs: limits.timeoutMs, maxOutputBytes: limits.maxOutputBytes, maxValueDepth: 256 },
      // Tool arguments are checked separately for JSON compatibility.
      translate: { functions: "drop", promises: "await", arrayBuffers: "preserve" },
      // Sessions get a real `globalThis`: a name nothing declares reads and writes its own properties, as in a script.
      globalObject: globalObject ? { name: "globalThis" } : undefined,
      typescript: true,
    }) as unknown as Language.Runtime<R>
    runtimes.set(key, made)
    return made
  }
  const program: Runtime<R>["program"] = (code, bindings, programOptions) =>
    reported(runtimeFor(programOptions?.extensions).program(code, { bindings, runId: programOptions?.runId }))
  const preflight: Runtime<R>["preflight"] = (code, bindings, preflightOptions) => {
    const picked = pickExtensions(preflightOptions?.extensions)
    const ast =
      typeof code === "string"
        ? code.trim().length === 0
          ? undefined
          : (() => {
              const parsed = parseProgram(code, { typescript: true })
              return parsed.ok ? parsed.program : undefined
            })()
        : code.ast
    if (ast === undefined) return undefined
    const globals = new Map<string, BindingKind>()
    for (const name of globalNames) globals.set(name, "const")
    globals.set("tools", "const")
    globals.set("search", "const")
    const modules = new Map<string, string>()
    for (const extension of picked) {
      for (const name of Object.keys(extension.globals)) globals.set(name, "const")
      for (const [name, target] of Object.entries(extension.modules ?? {})) modules.set(name, target)
    }
    const hostGlobals = new Set(globals.keys())
    const sessionBindings = preflightOptions?.sessionBindings
    if (sessionBindings !== undefined) {
      for (const item of sessionBindings) {
        const kind: BindingKind =
          item.kind === "const" ? (item.name === "globalThis" ? "const" : "session-const") : "mutable"
        globals.set(item.name, kind)
      }
    }
    // Per-call bindings shadow persistent session bindings as read-only constants.
    if (bindings !== undefined) {
      for (const name of Object.keys(bindings)) globals.set(name, "const")
    }
    const globalObj = sessionBindings?.find((item) => item.name === "globalThis")
    // Once a prior cell reads or writes `globalThis` (or aliases it), bare names may resolve to its own properties.
    const globalTouched =
      globalObj !== undefined &&
      (globalObj.lastUsedCell > 0 || globalObj.sizeHint > 0 || (!globalObj.loaded && globalObj.type === "unknown"))
    return preflightProgram(ast, {
      globals,
      globalObject: globalObj === undefined ? undefined : "globalThis",
      allowUnknownIdentifiers: preflightOptions?.allowUnknownIdentifiers === true || globalTouched,
      hasModule: (specifier) => {
        const name = moduleName(specifier)
        const target = modules.get(name)
        if (hostGlobals.has(name) || (target !== undefined && hostGlobals.has(target))) return true
        if (name === "url" || name === "util" || name === "buffer") return true
        return name === "fs/promises" && hostGlobals.has("fs")
      },
      checkTool: (path) => ToolRuntime.checkPath(prepared, path, unlisted),
    })
  }
  return {
    get catalog() {
      return prepared.catalog
    },
    preflight,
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
    experimental: {
      session: (bindings, sessionOptions) => {
        createdRun = undefined
        const session = runtimeFor(sessionOptions?.extensions, true).experimental.session({
          bindings,
          runId: sessionOptions?.runId,
          store: sessionOptions?.store,
        })
        const sessionRun = createdRun
        createdRun = undefined
        return reportedSession(session, sessionRun)
      },
      restore: (state, restoreOptions) =>
        Effect.suspend(() => {
          createdRun = undefined
          return Effect.map(
            runtimeFor(restoreOptions?.extensions, true).experimental.restore(state, { store: restoreOptions?.store }),
            (session) => {
              const sessionRun = createdRun
              createdRun = undefined
              if (sessionRun !== undefined) ToolRuntime.retainRuns(sessionRun.metadata, new Set())
              return reportedSession(session, sessionRun)
            },
          )
        }),
      resume: (state, restoreOptions) =>
        Effect.suspend(() => {
          createdRun = undefined
          return Effect.map(
            runtimeFor(restoreOptions?.extensions, true).experimental.resume(state, { store: restoreOptions?.store }),
            (resumed) => {
              const sessionRun = createdRun
              createdRun = undefined
              if (sessionRun !== undefined) {
                ToolRuntime.retainRuns(sessionRun.metadata, new Set(resumed.programs.map((item) => item.runId)))
              }
              const programs = resumed.programs.map((item) => ({
                runId: item.runId,
                program: reported(item.program, item.runId, sessionRun),
              }))
              return {
                session: reportedSession(resumed.session, sessionRun),
                program:
                  restoreOptions?.runId === undefined
                    ? programs[0]!.program
                    : (programs.find((item) => item.runId === restoreOptions.runId)?.program ?? programs[0]!.program),
                programs,
              }
            },
          )
        }),
    },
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
  run: Run,
): unknown => {
  if (
    value instanceof Host.Fn ||
    value instanceof Host.DurableFn ||
    value instanceof Host.Namespace ||
    typeof value === "function"
  ) {
    const observing = observeHooks(extension, label, hooks, run)
    const made = lowered(value) as Host.Fn<unknown> | Host.DurableFn<unknown> | Host.Namespace<unknown>
    return observing === undefined ? made : Host.observe(made, observing)
  }
  if (typeof value !== "object" || value === null) return value
  const prototype = Object.getPrototypeOf(value)
  if (prototype !== Object.prototype && prototype !== null) return value
  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [key, extensionValue(extension, `${label}.${key}`, item, hooks, run)]),
  )
}

/** The extension hooks in the shape `Host.observe` takes, each call mapped to its extension invocation. */
const observeHooks = <R>(
  extension: Extension,
  label: string,
  hooks: ToolRuntime.Hooks<R>,
  run: Run,
): Host.ObserveHooks<R> | undefined => {
  const before = hooks["extension.before"]
  const after = hooks["extension.after"]
  if (before === undefined && after === undefined) return undefined
  // The same invocation reaches both hooks of a call, so a hook can find what its before recorded.
  const invocations = new WeakMap<Host.ObservedCall, ToolRuntime.ExtensionInvocation>()
  const invocation = (call: Host.ObservedCall): ToolRuntime.ExtensionInvocation => {
    const found = invocations.get(call)
    if (found !== undefined) return found
    // The key is not enumerable, so a hook that logs the call as JSON sees only what the program passed.
    const made = Object.defineProperty(
      { extension: extension.name, name: [label, ...call.path].join("."), args: call.args },
      "key",
      { value: call.key },
    ) as ToolRuntime.ExtensionInvocation
    invocations.set(call, made)
    return made
  }
  return {
    ...(before === undefined
      ? {}
      : { before: (call: Host.ObservedCall) => ToolRuntime.beforeOnce(run, call.key, before)!(invocation(call)) }),
    ...(after === undefined
      ? {}
      : { after: (call: Host.ObservedCall, result: Host.CallResult) => after(invocation(call), result) }),
  }
}

const AsyncFunction = (async () => {}).constructor

/**
 * Code Mode's lowering of a value `Host.observe` is about to observe: plain functions become host functions of Code
 * Mode's own kind, at any depth of properties or nested objects, so `Host.observe` finds host functions and keeps
 * their options. Psychoscript lowers a plain member as a `sync` function that takes functions instead.
 */
const lowered = (value: unknown): unknown => {
  if (value instanceof Host.Fn) {
    const properties = value.properties === undefined ? undefined : loweredMembers(value.properties)
    if (properties === value.properties) return value
    return new Host.Fn(
      value.run,
      value.type,
      value.idempotent,
      value.snapshot,
      value.constructible,
      value.takesFunctions,
      value.source ?? value.run,
      properties,
    )
  }
  if (value instanceof Host.DurableFn) {
    const properties = value.properties === undefined ? undefined : loweredMembers(value.properties)
    if (properties === value.properties) return value
    return new Host.DurableFn(value.start, value.wait, value.cancel, properties)
  }
  if (value instanceof Host.Namespace)
    return Host.namespace({
      keys: (path) => value.keys(path),
      resolve: (path) => lowered(value.resolve(path)) as Host.Fn<unknown> | Host.DurableFn<unknown> | Host.Failure,
    })
  if (typeof value === "function") return extensionPlain(value)
  if (typeof value !== "object" || value === null) return value
  const prototype = Object.getPrototypeOf(value)
  if (prototype !== Object.prototype && prototype !== null) return value
  return loweredMembers(value as Readonly<Record<string, unknown>>)
}

/** Code Mode's lowering of a members object, unchanged when it holds no plain functions. */
const loweredMembers = (members: Readonly<Record<string, unknown>>): Readonly<Record<string, unknown>> => {
  let changed = false
  const entries = Object.entries(members).map(([key, item]) => {
    const next = lowered(item)
    if (next !== item) changed = true
    return [key, next] as const
  })
  return changed ? Object.fromEntries(entries) : members
}

/** A plain extension function as Code Mode's host function: asynchronous only when the function is `async`. */
const extensionPlain = (value: Function): Host.Fn<unknown> => {
  const entries = Object.entries(value as unknown as Readonly<Record<string, unknown>>)
  const properties = entries.length === 0 ? undefined : loweredMembers(Object.fromEntries(entries))
  return Host.fn((args: ReadonlyArray<unknown>) => value(...args), {
    type: value instanceof AsyncFunction ? "async" : "sync",
    source: value,
    ...(properties === undefined ? {} : { properties }),
  })
}

const clonedSuspended = new WeakMap<Language.Suspended, Suspended>()

const cloneSuspended = (ended: Language.Suspended): Suspended => {
  const existing = clonedSuspended.get(ended)
  if (existing !== undefined) return existing
  const copy: Suspended = {
    ok: "suspended",
    state: {
      ...ended.state,
      header: {
        ...ended.state.header,
        metadata: structuredClone(ended.state.header.metadata),
      },
    },
  }
  clonedSuspended.set(ended, copy)
  return copy
}

// A language program whose outcomes report the run's tool calls in place of its metadata, in a scope so extension
// finalizers always run when the program finishes, throws, times out, suspends, or is interrupted.
const reported = <R, E>(program: Language.Program<R, E>, runId?: string, sessionRun?: Run): Program<R, E> => {
  // Memoize non-suspended results so concurrent run() / suspend() callers don't double-drain takeToolCalls.
  let cachedResult: Result | undefined
  const convert = (ended: Language.Outcome): Outcome => {
    if (ended.ok === "suspended") return sessionRun === undefined ? ended : cloneSuspended(ended)
    cachedResult ??= resultOf(ended, runId)
    return cachedResult
  }
  return {
    run: () => {
      const base = Effect.map(program.run(), convert).pipe(Effect.scoped)
      if (runId === undefined || sessionRun === undefined) return base
      return base.pipe(
        Effect.onExit((exit) =>
          exit._tag === "Failure"
            ? Effect.sync(() => void ToolRuntime.takeToolCalls(sessionRun.metadata, runId))
            : Effect.void,
        ),
      )
    },
    suspend: (options) => Effect.map(program.suspend(options), convert),
  }
}

// A run's outcome as Code Mode reports it: the tool calls in place of its metadata.
const reportedSession = <R>(session: Language.Session<R>, sessionRun?: Run): Session<R> => ({
  eval: (code, bindings, evalOptions) => {
    const runId = evalOptions?.runId ?? crypto.randomUUID()
    const base = Effect.map(session.eval(code, { bindings, runId }), (ended) => resultOf(ended, runId)).pipe(
      Effect.scoped,
    )
    return sessionRun === undefined
      ? base
      : base.pipe(
          Effect.onExit((exit) =>
            exit._tag === "Failure"
              ? Effect.sync(() => void ToolRuntime.takeToolCalls(sessionRun.metadata, runId))
              : Effect.void,
          ),
        )
  },
  program: (code, bindings, evalOptions) => {
    const runId = evalOptions?.runId ?? crypto.randomUUID()
    return reported(session.program(code, { bindings, runId }), runId, sessionRun)
  },
  suspend: (options) => Effect.map(session.suspend(options), cloneSuspended),
  unload: (names) => session.unload(names),
  trim: (options) => session.trim(options),
  save: (options) => session.save(options),
  bindings: () => session.bindings(),
})
const resultOf = (ended: Language.Result, runId?: string): Result => {
  const { metadata, ...result } = ended
  const toolCalls = runId === undefined ? ToolRuntime.toolCalls(metadata) : ToolRuntime.takeToolCalls(metadata, runId)
  if (!result.ok) return { ...result, error: diagnostic(result.error), toolCalls }
  const { warnings, ...value } = result
  return { ...value, ...(warnings && { warnings: warnings.map(diagnostic) }), toolCalls }
}

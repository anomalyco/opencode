export * as Tool from "./tool.js"
export {
  CallID,
  Content,
  durable,
  durablePhases,
  Error,
  FileContent,
  idempotent,
  isIdempotent,
  RegistrationError,
  TextContent,
} from "@opencode/schema/tool"
export type {
  Calls,
  Context,
  Durable,
  DurableOptions,
  Execute,
  Idempotent,
  Info,
  Metadata,
  Namespace,
  Options,
  Result,
} from "@opencode/schema/tool"

import { isDeepStrictEqual } from "node:util"
import { ToolDefinition, type ToolCallEvent } from "@opencode/ai/effect"
import { CodeMode } from "@opencode/codemode"
import { RegistrationError, Tool } from "@opencode/schema/tool"
import { Identifier } from "@opencode/schema/identifier"
import { isRecord } from "@opencode/util/record"
import { Context, Effect, Exit, Layer, Option, Ref, Result, Schema, SchemaIssue, Stream, Types } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import type { Agent } from "./agent.js"
import { App } from "./app.js"
import { Bus } from "./bus.js"
import type { CodeModeAgents } from "./codemode/agents.js"
import { CodeModeCatalog } from "./codemode/catalog.js"
import { ServerHandoff } from "./codemode/handoff-signal.js"
import { CodeModeRepl } from "./codemode/repl.js"
import { CodeModeJob } from "./codemode/job.js"
import { CodeModeSnapshotFile } from "./codemode/snapshot-file.js"
import { CodeModeSnapshots } from "./codemode/snapshots.js"
import { Database } from "./database/database.js"
import { CodeModeTool } from "./codemode/tool.js"
import { Flag } from "./flag.js"
import { Image } from "./image.js"
import { Mime } from "./mime.js"
import { Permission } from "./permission.js"
import { InteractiveTool } from "./interactive-tool.js"
import { Interaction } from "./session/interaction.js"
import { PermissionPolicy } from "./permission/policy.js"
import { PluginHooks } from "./plugin/hooks.js"
import { SessionEvent } from "./session/event.js"
import { SessionMessage } from "./session/message.js"
import { SessionSchema } from "./session/schema.js"
import { State } from "./state.js"
import {
  decode,
  defaultCodeMode,
  definition,
  effectiveName,
  execute,
  normalizedName,
  normalizeContent,
  settle,
  settleError,
  toToolError,
  encodeMetadata,
} from "./tool/runtime.js"

type RegisteredTool = Tool.Info & { readonly id: string }

export interface Editor {
  readonly list: () => readonly RegisteredTool[]
  readonly get: (id: string) => RegisteredTool | undefined
  readonly namespace: (namespace: Tool.Namespace) => void
  readonly add: <
    Input extends Tool.ValueSchema<any> = Tool.ValueSchema<any>,
    Output extends Tool.ValueSchema<any> | undefined = undefined,
    CMInput extends Tool.ValueSchema<any> = Input,
    CMOutput extends Tool.ValueSchema<any> | undefined = Output,
  >(
    tool: Tool.Info<Input, Output, CMInput, CMOutput>,
  ) => void
  readonly update: (id: string, update: (tool: Types.Mutable<Tool.Info>) => void) => void
  readonly remove: (id: string) => void
}

type Data = {
  tools: Map<string, RegisteredTool>
  // Converted once at registration; schemas cannot change without re-registering the tool.
  definitions: Map<string, ToolDefinition>
  namespaces: Map<string, Tool.Namespace>
  errors: { kind: "tool" | "namespace"; name: string; namespace?: string; error: RegistrationError }[]
}

export interface Policy {
  readonly hidden?: ReadonlySet<string>
  readonly direct?: ReadonlySet<string>
}

export interface SnapshotOptions {
  /** How this request runs Code Mode; plain Code Mode by default. */
  readonly mode?: CodeModeTool.Mode
  /** The session's Location and file services, which full Code Mode's `Bun` global acts through. */
  readonly services?: Context.Context<CodeModeTool.Services>
  /** What `opencode://` fetch sends requests through; gated by the `opencode_api` permission. */
  readonly api?: Context.Context<CodeModeTool.Api>
  /** What runs Code Mode's agent() and agent.start() with `mode.agents`. */
  readonly agents?: CodeModeAgents.Interface
  readonly tools?: Policy
}

export interface Interface extends State.Transformable<Editor> {
  readonly list: () => Effect.Effect<ReadonlyArray<RegisteredTool>>
  readonly codeModeTools: (paths: ReadonlyArray<string>) => Effect.Effect<ReadonlyMap<string, RegisteredTool>>
  readonly snapshot: (policy?: PermissionPolicy.Policy, options?: SnapshotOptions) => Effect.Effect<Snapshot>
  /**
   * Discards a saved Code Mode run a restarted server will not resume, through the execute tool's cancel phase: the
   * work its calls had running is stopped and its snapshot removed. Looks tools up in the whole registry, so it works
   * with full_codemode off and when a request's policy hides execute or an inner durable tool.
   */
  readonly discard: (input: {
    readonly sessionID: SessionSchema.ID
    readonly agent: Agent.ID
    readonly messageID: SessionMessage.ID
    readonly callID: Tool.CallID
    readonly runID: string
  }) => Effect.Effect<void>
  /**
   * Runs a Code Mode program with no model step over only the Code Mode tools named in `tools` (still subject to
   * whole-tool permission filtering and each tool's own executor policy).
   */
  readonly check: (input: CheckInput) => Effect.Effect<CodeMode.Result>
}

export interface CheckInput {
  readonly code: string
  readonly mode?: CodeModeTool.Mode
  readonly tools: ReadonlyArray<string>
  readonly bindings: Readonly<Record<string, CodeMode.DataValue>>
  readonly policy: PermissionPolicy.Policy
  readonly limits: CodeMode.ExecutionLimits
  readonly services?: Context.Context<CodeModeTool.Services>
  readonly context: Omit<Tool.Context, "id" | "tool">
}

/** A local execution result after hooks and content normalization. */
/** A call's context before `tool.call` is bound to it. */
type Call = Omit<Tool.Context, "tool"> & {
  /**
   * A Code Mode call's `tool.execute.before` outcome. A call run again after a suspend skips the hook and runs with
   * what the first run's hook produced.
   */
  readonly before?: CodeModeTool.Before
}

export interface NormalizedResult extends Tool.Result {
  readonly content: ReadonlyArray<Tool.Content>
}

export interface Snapshot {
  readonly definitions: ReadonlyArray<ToolDefinition>
  readonly codeModeCatalog?: CodeModeCatalog.Inventory
  readonly execute: (input: {
    readonly sessionID: SessionSchema.ID
    readonly agent: Agent.ID
    readonly messageID: SessionMessage.ID
    readonly call: ToolCallEvent
    readonly interaction?: Interaction.Call
    /** Reattach a direct call after its before hook. Only an approved preflight may start the executor. */
    readonly resumeInteraction?: Effect.Effect<Tool.Result | undefined, Tool.Error>
    readonly progress?: (update: Tool.Metadata) => Effect.Effect<void>
    /** Completes when the user asks the call to stop; see `Tool.Context.cancel`. */
    readonly cancel?: Effect.Effect<void>
    /** Surviving request definitions, keyed by the names advertised after session context hooks. */
    readonly definitions?: ReadonlyMap<string, ToolDefinition>
  }) => Effect.Effect<NormalizedResult, Tool.Error>
  /**
   * A restarted server resumes the execute call saved on its running part. None when no snapshot this build can resume
   * is saved for `runID`. The returned effect waits for the script and settles it like a direct call.
   */
  readonly resume?: (input: {
    readonly sessionID: SessionSchema.ID
    readonly agent: Agent.ID
    readonly messageID: SessionMessage.ID
    readonly callID: Tool.CallID
    readonly runID: string
    /** The execute call's input, which its after hook reports when the resumed run settles. */
    readonly input?: unknown
  }) => Effect.Effect<Option.Option<Effect.Effect<NormalizedResult, Tool.Error>>>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Tool") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const hooks = yield* PluginHooks.Service
    const image = yield* Image.Service
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service
    const bus = yield* Bus.Service
    const snapshots = yield* CodeModeSnapshots.Service
    const handoff = yield* ServerHandoff.Service
    const repl = yield* CodeModeRepl.Service
    const database = Option.getOrUndefined(yield* Effect.serviceOption(Database.Service))

    type NormalizedItem = Tool.Content | "decode" | "size"
    const normalizeImages = Effect.fnUntraced(function* (content: ReadonlyArray<Tool.Content>) {
      const normalized = yield* Effect.forEach(content, (item): Effect.Effect<NormalizedItem> => {
        if (item.type !== "file") return Effect.succeed(item)
        const declared = Mime.essence(item.mime)
        if (!declared.startsWith("image/")) return Effect.succeed(item)
        const base64 = /^data:[^,]*;base64,(.*)$/s.exec(item.uri)?.[1]
        if (base64 === undefined) return Effect.succeed(item)
        if (!Mime.isValidBase64(base64)) return Effect.succeed("decode" as const)
        const detected = Mime.detectMediaFromBase64(base64)
        if (detected !== undefined && !detected.startsWith("image/")) return Effect.succeed("decode" as const)
        const mime = detected ?? declared
        const fallback = mime === item.mime ? item : { ...item, uri: `data:${mime};base64,${base64}`, mime }
        const resource = item.name ?? `${mime} tool output`
        return image.normalize(resource, { uri: resource, content: base64, encoding: "base64", mime }).pipe(
          Effect.map((result) => ({
            ...item,
            uri: `data:${result.mime};base64,${result.content}`,
            mime: result.mime,
          })),
          Effect.catchTag("Image.ResizerUnavailableError", () => Effect.succeed(fallback)),
          Effect.catchTag("Image.DecodeError", () => Effect.succeed("decode" as const)),
          Effect.catchTag("Image.SizeError", () => Effect.succeed("size" as const)),
        )
      })
      const note = (reason: "decode" | "size", text: string) => {
        const count = normalized.filter((item) => item === reason).length
        if (count === 0) return []
        return [{ type: "text" as const, text: `[${count} image${count === 1 ? "" : "s"} omitted: ${text}]` }]
      }
      return [
        ...normalized.filter((item) => typeof item !== "string"),
        ...note("decode", "could not be decoded."),
        ...note("size", "could not be resized below the image size limit."),
      ]
    })

    const toResult = <A, R>(effect: Effect.Effect<A, Tool.Error, R>) =>
      effect.pipe(
        Effect.map((value) => Result.succeed(value)),
        Effect.catchTag("Tool.Error", (failure) => Effect.succeed(Result.fail(failure))),
      )

    const hookEvent = (name: string, info: Tool.Info | undefined, input: unknown, context: Call) => ({
      tool: name,
      ...(info === undefined ? {} : { info }),
      codemode: context.codemode === true,
      sessionID: context.sessionID,
      agent: context.agent,
      messageID: context.messageID,
      id: context.id,
      input,
    })

    const beforeExecute = (name: string, info: Tool.Info | undefined, input: unknown, context: Call) =>
      hooks.trigger("tool", "execute.before", hookEvent(name, info, input, context))

    // Reports a failed call through the plugin after hook, giving it the same normalized error a direct call gets.
    const fail = Effect.fnUntraced(function* (
      tool: Tool.Info,
      name: string,
      input: unknown,
      context: Call,
      failure: Tool.Error,
    ): Effect.fn.Return<never, Tool.Error> {
      const afterEvent: PluginHooks.Domains["tool"]["execute.after"] = {
        ...hookEvent(name, tool, input, context),
        status: "error",
        error: failure,
      }
      yield* hooks.trigger("tool", "execute.after", afterEvent)
      return yield* normalizeToolError(afterEvent.error)
    })

    // Settles a call once its result is known: the plugin after hook and image normalization. A durable call's
    // `wait` settles here too, since it may finish in another process.
    const complete = Effect.fnUntraced(function* (
      tool: Tool.Info,
      name: string,
      input: unknown,
      context: Call,
      execution: Result.Result<NormalizedResult, Tool.Error>,
    ) {
      if (Result.isFailure(execution)) return yield* fail(tool, name, input, context, execution.failure)
      const afterEvent: PluginHooks.Domains["tool"]["execute.after"] = {
        ...hookEvent(name, tool, input, context),
        status: "completed",
        result: {
          ...(execution.success.output === undefined ? {} : { output: execution.success.output }),
          content: execution.success.content,
          ...(execution.success.metadata === undefined ? {} : { metadata: execution.success.metadata }),
        },
      }
      yield* hooks.trigger("tool", "execute.after", afterEvent)
      const afterContent = yield* normalizeImages(normalizeContent(afterEvent.result.content, afterEvent.result.output))
      // Re-normalize metadata so an execute.after hook cannot reintroduce undefined or non-JSON values.
      const afterMetadata =
        afterEvent.result.metadata === undefined ? undefined : yield* encodeMetadata(afterEvent.result.metadata)
      return {
        ...(afterEvent.result.output === undefined ? {} : { output: afterEvent.result.output }),
        content: afterContent,
        ...(afterMetadata === undefined ? {} : { metadata: afterMetadata }),
      }
    })

    const annotateCall = (name: string, id: Tool.CallID, context: Pick<Call, "sessionID" | "agent">) =>
      Effect.annotateCurrentSpan({
        "gen_ai.tool.name": name,
        "gen_ai.tool.call.id": id,
        "session.id": context.sessionID,
        "gen_ai.agent.name": context.agent,
      })

    const executeTool = Effect.fn("Tool.execute")(function* (
      tool: Tool.Info,
      name: string,
      input: unknown,
      context: Call,
      reachable: ReadonlyMap<string, Tool.Info>,
      interaction?: Interaction.Call,
    ) {
      yield* annotateCall(name, context.id, context)
      const phases = Tool.durablePhases(tool.execute)
      // Only execute saves its run ID on the running part for a restarted server to wait on; any other durable call
      // runs the durable execute itself, which always cancels on failure.
      const runnable =
        phases === undefined || tool.name !== "execute" || context.codemode === true
          ? tool
          : { ...tool, execute: (decoded: unknown, call: Tool.Context) => runDurable(phases, decoded, call) }
      const run = execute(runnable, input, { ...context, tool: calls(reachable, context) })
      const execution = yield* toResult(
        interaction ? run.pipe(Effect.provideService(Interaction.Current, interaction)) : run,
      )
      return yield* complete(tool, name, input, context, execution)
    })

    // Nothing between start returning and wait running can be interrupted, so started work is always waited on or
    // cancelled. The run ID stays on the running part so a restarted server can wait on the saved script again.
    const runDurable = (phases: Tool.DurableOptions<unknown>, input: unknown, context: Tool.Context) =>
      Effect.uninterruptibleMask((restore) =>
        Effect.flatMap(restore(Effect.suspend(() => phases.start(input, context))), (data) =>
          Effect.andThen(
            // A failed write must not orphan the started work: the wait still runs and cancels on failure.
            Effect.exit(
              bus.publish(SessionEvent.Tool.Durable, {
                sessionID: context.sessionID,
                assistantMessageID: context.messageID,
                id: context.id,
                data,
              }),
            ),
            restore(Effect.suspend(() => phases.wait(data, context))).pipe(
              Effect.onExit((exit) =>
                Exit.isSuccess(exit)
                  ? Effect.void
                  : Effect.ignoreCause(Effect.suspend(() => phases.cancel(data, context))),
              ),
            ),
          ),
        ),
      )

    // A plugin may rename a call in a Code Mode program, as it may a direct call, to another of the program's tools.
    const run = Effect.fnUntraced(function* (
      tools: ReadonlyMap<string, Tool.Info>,
      tool: Tool.Info,
      name: string,
      input: unknown,
      context: Call,
      reachable: ReadonlyMap<string, Tool.Info> = tools,
    ) {
      // A call run again after a suspend uses its first run's before-hook outcome instead of firing the hook again.
      const recorded = context.before?.recorded
      const event =
        recorded === undefined
          ? yield* beforeExecute(name, tool, input, context)
          : { tool: recorded.tool, input: recorded.input }
      const selected = event.tool === name ? tool : tools.get(event.tool)
      // A recorded tool may be missing after a handoff; that yields "Tool is not available" like any missing tool.
      if (!selected) return yield* new Tool.Error({ message: `Tool is not available for this request: ${event.tool}` })
      // Only an idempotent call runs again after a suspend, and a redirect may pick a tool that must not run again, so
      // only the call's own idempotent outcome is kept. Anything else fires the hook again on a re-run.
      if (recorded === undefined && event.tool === name && CodeModeTool.codeModeIdempotent(selected))
        context.before?.record(event.tool, event.input)
      return yield* executeTool(selected, event.tool, event.input, context, reachable)
    })

    // `tool.call` for a call: runs another of the tools it may reach as a nested call, whose permission requests show
    // on the call the model made.
    const calls = (tools: ReadonlyMap<string, Tool.Info>, parent: Call): Tool.Calls => ({
      call: (name, input) =>
        Effect.gen(function* () {
          const found = CodeModeTool.find({ tools }, name)
          if (!found) return yield* new Tool.Error({ message: `No tool named "${name}" is available to this call.` })
          const id = Tool.CallID.make(`call_${Identifier.ascending()}`)
          yield* permission.nested(id, parent.id)
          // The call the transcript shows, which tools such as shell record their work under, as in Code Mode.
          const outer = (yield* CodeModeTool.Parent) ?? parent.id
          return yield* run(tools, found.registration, found.id, input, {
            ...parent,
            id,
            // A nested call is its own call, with its own before hook.
            before: undefined,
            // Progress belongs to the outer call, and a stop is its to handle.
            progress: () => Effect.void,
            cancel: undefined,
          }).pipe(Effect.provideService(CodeModeTool.Parent, outer))
        }).pipe(Effect.scoped),
    })

    // A durable Code Mode call's phases, run through the same input handling, permission state and plugin hooks as
    // a direct call. The JSON saved in a suspended script holds the call's nested call ID, its input for the after
    // hook, and the tool's own data. A plugin may repair the input, and may rename the call: the renamed tool runs
    // directly, as on dev, and its whole result is saved for `wait` instead.
    const Settled = Schema.Struct({
      output: Schema.optionalKey(Schema.Json),
      content: Schema.Array(Tool.Content),
      metadata: Schema.optionalKey(Schema.Record(Schema.String, Schema.Json)),
    })
    const saved = Schema.Union([
      Schema.Struct({ callID: Tool.CallID, input: Schema.optionalKey(Schema.Json), data: Schema.Json }),
      Schema.Struct({ callID: Tool.CallID, result: Settled }),
    ])
    const decodeSaved = Schema.decodeUnknownOption(saved)
    // The input a resumed call reports to execute.after: the hook's input as JSON, the decoded input where JSON
    // cannot hold it, or none.
    const jsonInput = (input: unknown, decoded: unknown): Schema.Json | undefined => {
      if (input === undefined) return undefined
      const value = CodeModeTool.jsonValue(input)
      return value !== undefined ? value : CodeModeTool.jsonValue(decoded)
    }
    const durableSpec = (tool: Tool.Info) => Tool.durablePhases(tool.execute)
    const phaseContext = (context: Tool.Context, id: Tool.CallID) => ({
      ...context,
      id,
      codemode: true,
      progress: () => Effect.void,
      cancel: undefined,
    })
    const durableRunner = (
      tools: ReadonlyMap<string, Tool.Info>,
      // An automation's own call IDs, which are not nested under a permission parent, as for its other calls.
      callID?: Effect.Effect<Tool.CallID>,
    ): CodeModeTool.Durable => ({
      start: Effect.fn("Tool.durable.start")(function* (name, tool, input, context) {
        // One nested call for the whole durable call: its start, wait and cancel all report the same ID, and it is
        // saved so a wait in another process keeps it.
        return yield* Effect.scoped(
          Effect.gen(function* () {
            const id = callID === undefined ? Tool.CallID.make(`call_${Identifier.ascending()}`) : yield* callID
            yield* annotateCall(name, id, context)
            if (callID === undefined) yield* permission.nested(id, context.id)
            const phase = phaseContext(context, id)
            const event = yield* beforeExecute(name, tool, input, phase)
            const selected = event.tool === name ? tool : tools.get(event.tool)
            // A renamed call to a missing tool fails as it does on dev, before the after hook.
            if (!selected)
              return yield* new Tool.Error({ message: `Tool is not available for this request: ${event.tool}` })
            // A rename runs the other tool directly, as a direct call does. Its result is saved whole, so `wait`
            // returns it without reconnecting: a renamed call need not survive a suspend.
            if (event.tool !== name) {
              const execution = yield* executeTool(selected, event.tool, event.input, phase, tools)
              const result = Schema.decodeUnknownOption(Settled)(CodeModeTool.jsonValue(execution))
              if (Option.isNone(result))
                return yield* new Tool.Error({
                  message: `Tool "${event.tool}" returned a result that is not JSON.`,
                })
              return { callID: id, result: result.value }
            }
            const spec = durableSpec(tool)
            if (spec === undefined) return yield* new Tool.Error({ message: `Tool "${name}" cannot run durably.` })
            // The data start returns, remembered as soon as it exists: a failure after this point leaves work nothing
            // will wait on, so it has to be stopped here.
            let data: Schema.Json | undefined
            const started = yield* Effect.gen(function* () {
              const decoded = yield* decode(tool, event.input, true)
              // Saved before the work begins: a value JSON cannot hold would otherwise only fail after it started.
              const savedInput = jsonInput(event.input, decoded)
              data = yield* Effect.suspend(() => spec.start(decoded, { ...phase, tool: calls(tools, phase) })).pipe(
                Effect.mapError(settleError),
              )
              // The data is saved into the script, so it must be JSON before the call returns it.
              const stored = yield* Effect.suspend(() => {
                const stored = CodeModeTool.jsonValue(data)
                return stored === undefined
                  ? Effect.fail(new Tool.Error({ message: `Tool "${name}" returned data that is not JSON.` }))
                  : Effect.succeed(stored)
              })
              return { callID: id, ...(savedInput === undefined ? {} : { input: savedInput }), data: stored }
            }).pipe(
              // Once start returned its data, a failure or interrupt while saving the call strands the work.
              Effect.onExit((exit) => {
                if (data === undefined || Exit.isSuccess(exit)) return Effect.void
                const work = data
                return Effect.ignoreCause(spec.cancel(work, phase))
              }),
              toResult,
            )
            // A start that failed after its before hook still reports through the after hook, like a direct call.
            if (Result.isFailure(started)) return yield* fail(tool, name, event.input, phase, started.failure)
            return started.success
          }),
        )
      }),
      wait: Effect.fn("Tool.durable.wait")(function* (name, tool, data, context) {
        const stored = decodeSaved(data)
        if (Option.isNone(stored))
          return yield* new Tool.Error({ message: `Tool "${name}" cannot resume its durable call.` })
        const record = stored.value
        // A renamed call already ran to completion: its saved result is the outcome, not work to reconnect to.
        if ("result" in record) return record.result
        const spec = durableSpec(tool)
        if (spec === undefined)
          return yield* new Tool.Error({ message: `Tool "${name}" cannot resume its durable call.` })
        yield* annotateCall(name, record.callID, context)
        return yield* Effect.scoped(
          Effect.gen(function* () {
            const id = record.callID
            if (callID === undefined) yield* permission.nested(id, context.id)
            const phase = phaseContext(context, id)
            const execution = yield* Effect.suspend(() =>
              spec.wait(record.data, { ...phase, tool: calls(tools, phase) }),
            ).pipe(
              Effect.flatMap((result) => settle(tool, result, true)),
              Effect.mapError(settleError),
              toResult,
            )
            return yield* complete(tool, name, record.input, phase, execution)
          }),
        )
      }),
      cancel: Effect.fn("Tool.durable.cancel")(function* (name, tool, data, context) {
        const stored = decodeSaved(data)
        if (Option.isNone(stored)) return
        const record = stored.value
        if ("result" in record) return
        const spec = durableSpec(tool)
        if (spec === undefined) return
        yield* annotateCall(name, record.callID, context)
        yield* Effect.suspend(() => spec.cancel(record.data, context)).pipe(Effect.mapError(settleError))
      }),
    })

    type CachedCatalog = {
      readonly inventory: CodeModeTool.Inventory
      readonly value: CodeModeCatalog.Inventory
      readonly definition: ToolDefinition
    }
    let catalogData: Data | undefined
    const catalogs = new Map<string, CachedCatalog>()
    const state = State.create<Data, Editor>({
      name: "tool",
      initial: () => ({
        tools: new Map(),
        definitions: new Map(),
        namespaces: new Map(),
        errors: [],
      }),
      editor: (editor) => ({
        list: () => Array.from(editor.tools.values()),
        get: (id) => editor.tools.get(id),
        namespace: (namespace) => {
          const error = namespaceError(namespace.name)
          if (error) {
            editor.errors.push({ kind: "namespace", name: namespace.name, namespace: namespace.name, error })
            return
          }
          editor.namespaces.set(namespace.name, { ...namespace })
        },
        add: (tool) => {
          const id = effectiveName(tool)
          commit(editor, id, { ...tool, id })
        },
        update: (id, update) => {
          const current = editor.tools.get(id)
          if (!current) return
          const draft: Types.Mutable<RegisteredTool> = {
            ...current,
            options: cloneOptions(current.options),
          }
          update(draft)
          draft.name = current.name
          draft.id = id
          if (draft.options?.namespace !== current.options?.namespace)
            draft.options = { ...draft.options, namespace: current.options?.namespace }
          commit(editor, id, draft)
        },
        remove: (id) => {
          editor.tools.delete(id)
          editor.definitions.delete(id)
        },
      }),
      notify: (value) => {
        catalogData = undefined
        catalogs.clear()
        return Effect.forEach(
          value.errors,
          ({ kind, name, namespace, error }) =>
            Effect.logError(`Skipping invalid ${kind} registration`, {
              name,
              namespace,
              error: error.message,
            }),
          { discard: true },
        )
      },
    })

    yield* flags.changes().pipe(
      Stream.runForEach(() => state.reload()),
      Effect.forkScoped({ startImmediately: true }),
    )

    return Service.of({
      transform: state.transform,
      reload: state.reload,
      list: () => Effect.sync(() => Array.from(state.get().tools.values())),
      codeModeTools: (paths) => Effect.sync(() => new Map(codeModeTools(state.get().tools, paths))),
      snapshot: Effect.fn("Tool.snapshot")((input, options) =>
        Effect.gen(function* () {
          const policy = input ?? PermissionPolicy.empty
          // Without Code Mode its tools would be unreachable, so expose them as direct tools instead.
          const codeModeEnabled = codeModeAvailable(policy)
          const mode = options?.mode ?? CodeModeTool.plain
          const data = state.get()
          if (catalogData !== data) {
            catalogData = data
            catalogs.clear()
          }
          const hidden = options?.tools?.hidden
          const keepDirect = options?.tools?.direct
          const direct = new Map<string, Tool.Info>()
          const codemodeEntries: Array<[string, Tool.Info]> = []
          for (const [name, tool] of data.tools) {
            if (hidden?.has(name)) continue
            if (PermissionPolicy.isActionDenied(policy, tool.options?.permission ?? name)) continue
            if (codeModeEnabled && defaultCodeMode(tool) && !keepDirect?.has(name)) {
              codemodeEntries.push([name, tool])
              continue
            }
            direct.set(name, tool)
          }
          // Every tool this request offers, directly or inside Code Mode, which a call's `tool.call` may reach.
          const reachable = new Map([...direct, ...codemodeEntries])
          const codemode = !codeModeEnabled
            ? undefined
            : (() => {
                const fetch = !PermissionPolicy.isActionDenied(policy, "webfetch")
                const key = `${mode.full ? "1" : "0"}${mode.repl ? "1" : "0"}${fetch ? "1" : "0"}\0${codemodeEntries.map(([name]) => name).join("\0")}`
                // Discovery is immutable for a registry revision and visible tool set. Keep executors
                // fresh, but share the inventory, whose prepared runtime and much larger rendered catalog
                // are cached by identity, and the execute tool's definition across steps.
                const cached = catalogs.get(key)
                if (cached) {
                  catalogs.delete(key)
                  catalogs.set(key, cached)
                }
                const inventory: CodeModeTool.Inventory = cached?.inventory ?? {
                  tools: new Map(codemodeEntries),
                  registry: data.tools,
                  namespaces: data.namespaces,
                  definitions: data.definitions,
                }
                const tool = CodeModeTool.create({
                  inventory,
                  mode,
                  executeTool: (name, item, input, context) => run(reachable, item, name, input, context, reachable),
                  permission,
                  services: options?.services,
                  api: options?.api,
                  agents: options?.agents,
                  durable: durableRunner(reachable),
                  handoff,
                  db: database?.db,
                  repl,
                  offers: (id) => direct.has(id),
                  fetch,
                })
                const entry = cached ?? {
                  inventory,
                  value: CodeModeTool.catalog(inventory),
                  definition: definition(tool),
                }
                if (!cached) {
                  if (catalogs.size >= CATALOG_CACHE_LIMIT) {
                    const oldest = catalogs.keys().next().value
                    if (oldest !== undefined) catalogs.delete(oldest)
                  }
                  catalogs.set(key, entry)
                }
                return { tool, inventory, catalog: entry.value, definition: entry.definition }
              })()
          return {
            ...(codemode === undefined ? {} : { codeModeCatalog: codemode.catalog }),
            definitions: [
              ...Array.from(direct)
                .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
                .map(([name]) => data.definitions.get(name)!),
              ...(codemode ? [codemode.definition] : []),
            ],
            execute: Effect.fnUntraced(function* (input: Parameters<Snapshot["execute"]>[0]) {
              const call: Call = {
                sessionID: input.sessionID,
                agent: input.agent,
                messageID: input.messageID,
                id: Tool.CallID.make(input.call.id),
                progress: input.progress ?? (() => Effect.void),
                cancel: input.cancel,
              }
              const context: Tool.Context = { ...call, tool: calls(reachable, call) }
              const initialName = input.definitions?.get(input.call.name)?.name ?? input.call.name
              const initial = initialName === "execute" && codemode ? codemode.tool : direct.get(initialName)
              let executeOffered: boolean | undefined
              const offersExecute = () =>
                (executeOffered ??=
                  !input.definitions || Array.from(input.definitions.values()).some((item) => item.name === "execute"))
              const initialCodemode =
                codemode !== undefined && initialName !== "execute" && !direct.has(initialName) && offersExecute()
              const eligible = (tool: Tool.Info) =>
                InteractiveTool.has(tool.execute) && tool.name === input.call.name && !initialCodemode
              const interaction = input.interaction
              if (input.resumeInteraction && interaction) {
                if (
                  !initial ||
                  !eligible(initial) ||
                  (initialName === "shell" && (yield* hooks.has("shell", "create.before")))
                )
                  return yield* new Tool.Error({ message: "The original tool is no longer available for resumption." })
                const outcome = yield* input.resumeInteraction.pipe(
                  Effect.flatMap((result) =>
                    result === undefined ? execute(initial, input.call.input, context) : settle(initial, result),
                  ),
                  Effect.provideService(Interaction.Current, interaction),
                  toResult,
                )
                return yield* complete(initial, initialName, input.call.input, context, outcome)
              }
              // Never persist hook-injected arguments or run a before hook twice.
              const original =
                interaction && initial && eligible(initial) && (yield* hooks.has("tool", "execute.before"))
                  ? structuredClone(input.call.input)
                  : input.call.input
              const event = yield* beforeExecute(
                input.call.name,
                initial,
                input.call.input,
                initialCodemode ? { ...context, codemode: true } : context,
              ).pipe(Effect.provideService(CodeModeTool.DirectOffers, (id) => direct.has(id)))
              const requested = input.definitions?.get(event.tool)
              // Preserve session context removal and alias resolution, now after the repair hook.
              if (!requested && input.definitions && (direct.has(event.tool) || codemode?.tool.name === event.tool))
                return yield* new Tool.Error({ message: `Tool is not available for this request: ${event.tool}` })
              const name = requested?.name ?? event.tool
              // A tool this request only offers inside Code Mode, called by the model at the top level or renamed there by
              // a plugin, runs as a Code Mode call when the request offered execute.
              const found =
                codemode && name !== "execute" && !direct.has(name) && offersExecute()
                  ? CodeModeTool.find(codemode.inventory, name)
                  : undefined
              if (codemode && (name === "execute" || found)) {
                // A planned handoff saves every running script and blocks new ones. Refuse this on the call, before a
                // background receipt could start a job its script would never get to run.
                if (mode.full && handoff.active()) return yield* new Tool.Error({ message: ServerHandoff.REFUSED })
                // Like an execute program, it moves to the background when it runs long.
                let advertised: Set<string> | undefined
                const directOffers =
                  found || !input.definitions
                    ? undefined
                    : (id: string) => {
                        if (!direct.has(id)) return false
                        advertised ??= new Set(Array.from(input.definitions!.values(), (item) => item.name))
                        return advertised.has(id)
                      }
                const run = (ctx: Tool.Context) =>
                  (found
                    ? executeTool(found.registration, found.id, event.input, { ...ctx, codemode: true }, reachable)
                    : executeTool(codemode.tool, name, event.input, ctx, reachable)
                  ).pipe(
                    Effect.provideService(CodeModeSnapshots.Service, snapshots),
                    Effect.provideService(CodeModeTool.DirectOffers, directOffers),
                  )
                const background = yield* CodeModeJob.Current
                if (!background) return yield* run(context)
                if (found)
                  return yield* background(
                    context,
                    run,
                    // Repair strips `background` against shell's Code Mode schema, so read the original call input.
                    found.id === "shell" && isRecord(input.call.input) && input.call.input.background === true
                      ? { background: true }
                      : undefined,
                  )
                // Decoded as the tool will and prepared before a job starts, so bad code fails on this call.
                const call: Option.Option<CodeMode.Input & CodeModeJob.Options> = Schema.decodeUnknownOption(
                  codemode.tool.input,
                )(event.input)
                if (Option.isNone(call) || !CodeModeTool.prepare(call.value.code).ok) return yield* run(context)
                return yield* background(context, run, call.value)
              }
              const tool = direct.get(name)
              if (tool) {
                const safe =
                  interaction &&
                  eligible(tool) &&
                  isDeepStrictEqual(original, event.input) &&
                  !(name === "shell" && (yield* hooks.has("shell", "create.before")))
                return yield* executeTool(tool, name, event.input, context, reachable, safe ? interaction : undefined)
              }
              return yield* new Tool.Error({
                message: `No tool named "${name}" is currently available. Please use a tool from the available tool list.`,
              })
            }),
            ...(codemode === undefined
              ? {}
              : {
                  resume: (input: Parameters<NonNullable<Snapshot["resume"]>>[0]) =>
                    Effect.gen(function* () {
                      const app = yield* Effect.serviceOption(App.Service)
                      const call: Call = {
                        sessionID: input.sessionID,
                        agent: input.agent,
                        messageID: input.messageID,
                        id: input.callID,
                        progress: () => Effect.void,
                      }
                      const context: Tool.Context = { ...call, tool: calls(reachable, call) }
                      // Read and validate once, before this call's job starts; a missing snapshot is reported now.
                      const waiting = yield* codemode.tool.resume({ store: snapshots, runID: input.runID, context })
                      if (Option.isNone(waiting)) return Option.none()
                      const job = waiting.value.pipe(
                        // The outer execute's after hook runs once, when the resumed script settles.
                        Effect.flatMap((result) => settle(codemode.tool, result)),
                        Effect.mapError(settleError),
                        // Report a failed wait through the after hook too, as a direct call does.
                        toResult,
                        Effect.flatMap((result) => complete(codemode.tool, "execute", input.input, context, result)),
                        Effect.provideService(CodeModeSnapshots.Service, snapshots),
                      )
                      // The job that runs this wait is outside the session's services, so hand it the version this
                      // snapshot was checked against instead of letting it resolve one from its own context.
                      return Option.some(Option.isSome(app) ? Effect.provideService(job, App.Service, app.value) : job)
                    }),
                }),
          }
        }),
      ),
      check: Effect.fn("Tool.check")(function* (input) {
        if (PermissionPolicy.isActionDenied(input.policy, "execute")) {
          return {
            ok: false,
            error: { kind: "ExecutionFailure", message: "Code Mode is disabled for this agent" },
            toolCalls: [],
          } satisfies CodeMode.Result
        }
        const data = state.get()
        const tools = new Map(
          codeModeTools(data.tools, input.tools)
            .filter(([, tool]) => !PermissionPolicy.isActionDenied(input.policy, tool.options?.permission ?? tool.id))
            .map(([, tool]) => [tool.id, tool] as const),
        )
        const callSeq = yield* Ref.make(0)
        return yield* CodeModeTool.check(
          { tools, namespaces: data.namespaces, definitions: data.definitions },
          {
            ...input,
            mode: input.mode ?? CodeModeTool.plain,
            context: (() => {
              const call = { ...input.context, id: Tool.CallID.make(`call_${input.context.messageID}_execute`) }
              return { ...call, tool: calls(tools, call) }
            })(),
            permission,
          },
          (name, tool, toolInput) =>
            Effect.gen(function* () {
              const index = yield* Ref.getAndUpdate(callSeq, (value) => value + 1)
              const context: Call = {
                ...input.context,
                id: Tool.CallID.make(`call_${input.context.messageID}_${index}`),
                codemode: true,
              }
              return yield* run(tools, tool, name, toolInput, context)
            }),
          durableRunner(
            tools,
            Ref.getAndUpdate(callSeq, (value) => value + 1).pipe(
              Effect.map((index) => Tool.CallID.make(`call_${input.context.messageID}_${index}`)),
            ),
          ),
        )
      }),
      discard: Effect.fn("Tool.discard")(function* (input) {
        const data = state.get()
        const call: Call = {
          sessionID: input.sessionID,
          agent: input.agent,
          messageID: input.messageID,
          id: input.callID,
          progress: () => Effect.void,
        }
        const context: Tool.Context = { ...call, tool: calls(data.tools, call) }
        yield* CodeModeTool.discard({
          runID: input.runID,
          context,
          store: snapshots,
          // Every registered tool, not this request's filtered inventory: an inner shell or durable tool still runs
          // when full_codemode is off or a policy hides it.
          tools: data.tools,
          durable: durableRunner(data.tools),
          repl,
        })
      }),
    })
  }),
)

// Hooks can replace event.error with a plain Error or object spread, which is not a yieldable Tool.Error.
function normalizeToolError(error: unknown): Tool.Error {
  if (error instanceof Tool.Error) return error
  if (isRecord(error) && typeof error.message === "string") {
    return new Tool.Error({
      message: error.message,
      ...(error.error === undefined ? {} : { error: error.error }),
      ...(isRecord(error.metadata) ? { metadata: error.metadata } : {}),
    })
  }
  return new Tool.Error({ message: error instanceof globalThis.Error ? error.message : String(error) })
}

const cloneOptions = (options: Tool.Options | undefined): Tool.Options | undefined =>
  options && {
    ...options,
    ...(isRecord(options.codemode) ? { codemode: { ...options.codemode } } : {}),
  }

/** Store a valid tool under its effective name, or record why it was skipped. */
function commit(editor: Data, id: string, input: RegisteredTool) {
  // JavaScript plugins may leave out `input` for a tool that takes none.
  const tool = {
    ...input,
    input: input.input === undefined || input.input === null ? {} : input.input,
    options: cloneOptions(input.options),
  }
  const registered = register(id, tool)
  if (Result.isFailure(registered)) {
    editor.errors.push({
      kind: "tool",
      name: tool.name,
      namespace: tool.options?.namespace,
      error: registered.failure,
    })
    return
  }
  editor.tools.set(id, { ...tool, execute: wrapExecute(tool.execute) })
  editor.definitions.set(id, registered.success)
}

const wrappedExecutes = new WeakSet<Tool.Execute>()

// Built-ins fail with `@opencode/ai`'s standalone `ToolFailure`; convert it at registration so plugins wrapping a tool
// via `editor.update` (or reading `editor.get`) always catch a real `Tool.Error` with its `error` and `metadata`.
function wrapExecute(execute: Tool.Execute): Tool.Execute {
  if (wrappedExecutes.has(execute)) return execute
  const phases = Tool.durablePhases(execute)
  const wrapped: Tool.Execute =
    phases !== undefined
      ? Tool.durable({
          start: (input, context) => phases.start(input, context).pipe(Effect.mapError(toToolError)),
          wait: (data, context) => phases.wait(data, context).pipe(Effect.mapError(toToolError)),
          cancel: (data, context) => phases.cancel(data, context).pipe(Effect.mapError(toToolError)),
        })
      : Tool.isIdempotent(execute)
        ? Tool.idempotent((input, context) => execute(input, context).pipe(Effect.mapError(toToolError)))
        : function (this: unknown, input, context) {
            return execute.call(this, input, context).pipe(Effect.mapError(toToolError))
          }
  if (InteractiveTool.has(execute)) InteractiveTool.mark(wrapped)
  wrappedExecutes.add(wrapped)
  return wrapped
}

function* codeModeTools(registered: Data["tools"], paths: ReadonlyArray<string>) {
  for (const path of paths) {
    const tool = registered.get(path.replaceAll(".", "_"))
    if (
      tool &&
      defaultCodeMode(tool) &&
      (CodeModeTool.qualifiedName(tool) === path || CodeModeTool.legacyPaths.has(path))
    )
      yield [path, tool] as const
  }
}

/** Whether the policy leaves Code Mode's `execute` reachable, as `snapshot` decides it. */
export const codeModeAvailable = (policy: PermissionPolicy.Policy) =>
  !PermissionPolicy.isActionDenied(policy, "execute")

const CATALOG_CACHE_LIMIT = 32

const formatSchemaIssue = SchemaIssue.makeFormatterDefault()

function schemaMakeError(error: unknown) {
  if (error instanceof Error && SchemaIssue.isIssue(error.cause)) return formatSchemaIssue(error.cause)
  return error instanceof Error ? error.message : String(error)
}

const isSchemaValue = (value: unknown) => (typeof value === "object" && value !== null) || typeof value === "function"

function register(id: string, tool: Tool.Info): Result.Result<ToolDefinition, RegistrationError> {
  const namespace = tool.options?.namespace
  if (namespace !== undefined) {
    const error = namespaceError(namespace)
    if (error) return Result.fail(error)
  }
  const name = normalizedName(tool)
  if (!/^[A-Za-z0-9_-]+$/.test(name))
    return Result.fail(new RegistrationError({ name, message: `Invalid tool name: ${name}` }))
  if (!defaultCodeMode(tool) && id === "execute")
    return Result.fail(new RegistrationError({ name: id, message: 'Tool name "execute" is reserved for CodeMode' }))
  // Standard Schema libraries such as ArkType make schemas that are functions.
  if (!isSchemaValue(tool.input))
    return Result.fail(
      new RegistrationError({ name: id, message: `Invalid tool definition ${id}: input must be a schema` }),
    )
  const direct = Result.try({
    try: () => ToolDefinition.make(definition(tool)),
    catch: (error) =>
      new RegistrationError({ name: id, message: `Invalid tool definition ${id}: ${schemaMakeError(error)}` }),
  })
  if (Result.isFailure(direct)) return Result.fail(direct.failure)
  const codemode = tool.options?.codemode
  if (codemode === undefined || typeof codemode === "boolean") return direct
  if (!isRecord(codemode))
    return Result.fail(
      new RegistrationError({
        name: id,
        message: `Invalid tool definition ${id}: options.codemode must be a boolean or object`,
      }),
    )
  if (codemode.idempotent === true && Tool.durablePhases(tool.execute) !== undefined)
    return Result.fail(
      new RegistrationError({
        name: id,
        message: `Invalid tool definition ${id}: a durable execute can't also be idempotent`,
      }),
    )
  if (codemode.input !== undefined && !isSchemaValue(codemode.input))
    return Result.fail(
      new RegistrationError({ name: id, message: `Invalid tool definition ${id}: input must be a schema` }),
    )
  const overridden = Result.try({
    try: () => ToolDefinition.make(definition(tool, true)),
    catch: (error) =>
      new RegistrationError({ name: id, message: `Invalid tool definition ${id}: ${schemaMakeError(error)}` }),
  })
  if (Result.isFailure(overridden)) return Result.fail(overridden.failure)
  return direct
}

function namespaceError(name: string) {
  if (name.split(".").every((segment) => /^[A-Za-z0-9_-]+$/.test(segment))) return
  return new RegistrationError({ name, message: `Invalid tool namespace: ${JSON.stringify(name)}` })
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [
    PluginHooks.node,
    Image.node,
    Permission.node,
    Flag.node,
    Bus.node,
    CodeModeSnapshotFile.node,
    ServerHandoff.node,
    CodeModeRepl.node,
  ],
})

import { Effect, Stream } from "effect"
import { tryRequest } from "./media-model.js"
import type { Model } from "./model.js"
import { AI } from "./ai.js"
import {
  canCompact,
  unsupportedCompaction,
  type CheckpointRequest,
  type CompactionRequest,
  type EndpointCompactOptions,
  type StreamOptions,
  type TriggerCompactOptions,
} from "./route/client.js"
import {
  mergeGeneration,
  AIError,
  StreamEvent,
  type TextResponse,
  type ToolInputErrorEvent,
  ResponseFold,
  Message,
  SystemPart,
  type BaseRequest,
  type CachePolicy,
  type CompactionCheckpointResponse,
  type CompactionResponse,
  type FinishEvent,
  ToolChoice,
  Usage,
  type NativeOptionsOf,
  type GenerationOptionsFields,
  type TextRequest,
  type ReasoningEffort,
  type ToolEntry,
  type ToolEntryInput,
  withPartial,
} from "./schema/index.js"
import {
  isTool,
  toEntry,
  type AnyTool,
  type ExecutableTool,
  type PromiseExecutableTool,
  type PromiseTool,
  type Tool,
} from "./tool.js"
import { runTools } from "./tool-runtime.js"
import { addUsage, nextRequest, pendingCalls } from "./loop.js"
import { foldTools } from "./tool-updates.js"

/** Input accepted by `ai.request`, `ai.generate`, `ai.stream` and `ai.compact`. A `TextRequest` is also a valid input. */
export type TextRequestInput<
  M extends Model = Model,
  Tools extends RequestTools = RequestTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
  MessageInput = Message.Input,
> = TextRequestFields<M, Tools, Choice> & PromptOrMessages<MessageInput>

/**
 * What `text` takes: plain input without `tools` or `toolChoice`, never a built `TextRequest` (which always carries
 * `tools`). Callers with a built request use `generate`, `stream` or `loop`.
 */
export type TextInput<M extends Model = Model, MessageInput = Message.Input> = Omit<
  TextRequestFields<M>,
  "tools" | "toolChoice"
> & {
  readonly tools?: never
  readonly toolChoice?: never
} & PromptOrMessages<MessageInput>

/** What a request's `tools` takes. */
export type RequestTools = ReadonlyArray<AnyTool | ToolEntryInput>

/** What a Promise request's `tools` takes: Promise tools and wire entries only. */
export type PromiseRequestTools = ReadonlyArray<PromiseTool | ToolEntryInput>

/**
 * What `loop`'s `tools` takes: tools it can run, which need `execute`, and wire entries such as hosted provider tools,
 * which the provider runs. A plain wire definition is sent to the model but never run here; a call to it gets an error
 * result.
 */
export type LoopTools = ReadonlyArray<ExecutableTool | PromiseExecutableTool | ToolEntryInput>

/** What the Promise `loop`'s `tools` takes: executable Promise tools and wire entries only. */
export type PromiseLoopTools = ReadonlyArray<PromiseExecutableTool | ToolEntryInput>

/**
 * The names a request's `toolChoice` may force: the literal name of each `tool(...)`, or any string when a tool's name
 * is not known statically (raw definitions, dynamic arrays).
 */
// `Tool<any, any, Name, unknown>` matches tools of any schemas, from either entry point.
export type ToolNames<Tools> =
  Tools extends ReadonlyArray<infer Entry>
    ? Entry extends Tool<any, any, infer Name, unknown>
      ? Name
      : string
    : string

// A forced name typed as a literal must be one of `Tools`; a plain `string` name, such as a built request's, is
// checked when the request is sent.
type CheckedChoice<Choice, Tools> = Choice extends { readonly type: "tool"; readonly name: infer Name }
  ? string extends Name
    ? unknown
    : Name extends ToolNames<Tools>
      ? unknown
      : { readonly name: ToolNames<Tools> }
  : unknown

/** Exactly one of `prompt`, a single user message, or `messages`, the full conversation. */
export type PromptOrMessages<MessageInput = Message.Input> =
  | { readonly prompt: Message.UserContentInput; readonly messages?: never }
  | { readonly messages: ReadonlyArray<Message | MessageInput>; readonly prompt?: never }

interface TextRequestFields<
  M extends Model,
  Tools extends RequestTools = RequestTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
> extends BaseRequest<M, NoInfer<NativeOptionsOf<M>>>,
    GenerationOptionsFields {
  readonly system?: string | SystemPart | ReadonlyArray<SystemPart>
  /**
   * Sent in array order. Pass `tool(...)` values or wire entries such as hosted provider tools. The same as a
   * `Message.tools({ add: tools })` leading the history.
   */
  readonly tools?: Tools
  /** A mode, or `{ type: "tool", name }` to force one of `tools`. A string is always a mode. */
  readonly toolChoice?: Choice & CheckedChoice<NoInfer<Choice>, NoInfer<Tools>>
  /** Portable reasoning effort, clamped to the model's declared capabilities (unknown strings pass through) and lowered to its protocol's `native` field. */
  readonly reasoning?: ReasoningEffort
  readonly cache?: CachePolicy
  /** Stable cache affinity for protocols that support provider-managed prompt caching. */
  readonly affinity?: string
  /** Emit a `raw` event with each provider frame before the events parsed from it. */
  readonly includeRaw?: boolean
}

/** Run one model call and return its assistant `message`, `usage` and `finish`. */
export const generate = <
  const M extends Model,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: TextRequestInput<M, Tools, Choice>,
  options?: StreamOptions,
): Effect.Effect<TextResponse, AIError, AI.Service> =>
  prepare(input).pipe(Effect.flatMap((built) => AI.Service.use((ai) => ai.generate(built, options))))

/**
 * Run one model call from plain input (no `tools`, never a built `TextRequest`) and return the text of its answer,
 * which may be empty. Only a complete answer (`finish.reason` `"stop"`) returns; any other stop fails with an
 * `AIError` whose `partial` holds what arrived. Callers with a built request use `generate`, `stream` or `loop`.
 */
export const text = <const M extends Model>(input: TextInput<M>, options?: StreamOptions) =>
  validatePlainInput(input).pipe(
    Effect.flatMap(() => generate(input, options)),
    Effect.flatMap((response) => {
      const failure = incompleteAnswer(response)
      return failure === undefined ? Effect.succeed(Message.text(response.message)) : Effect.fail(failure)
    }),
  )

const validatePlainInput = (input: {
  readonly tools?: unknown
  readonly toolChoice?: unknown
  readonly messages?: ReadonlyArray<Message | Message.Input>
}): Effect.Effect<void, AIError> => {
  const detail =
    input.tools !== undefined
      ? "takes plain input without `tools`, not a built `TextRequest`"
      : input.toolChoice !== undefined
        ? "takes plain input without `toolChoice`"
        : input.messages?.some((message) => message.role === "system" && (message.tools?.add?.length ?? 0) > 0)
          ? "cannot declare tools in `messages` (`Message.tools`)"
          : undefined
  if (detail === undefined) return Effect.void
  return Effect.fail(
    new AIError({
      reason: new AIError.InvalidRequest({
        message: `ai.text ${detail}; use \`ai.generate\`, \`ai.stream\`, or \`ai.loop\` instead`,
      }),
    }),
  )
}

/** Stream one model call. The `finish` event carries the assistant `message` and `usage`. */
export const stream = <
  const M extends Model,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: TextRequestInput<M, Tools, Choice>,
  options?: StreamOptions,
): Stream.Stream<StreamEvent, AIError, AI.Service> =>
  Stream.unwrap(
    prepare(input).pipe(
      Effect.map((built) =>
        stepStream(built, undefined, options, (step) =>
          Stream.succeed({ ...step.finish, usage: step.response.usage, message: step.response.message }),
        ),
      ),
    ),
  )

export type LoopInput<
  M extends Model = Model,
  Tools extends LoopTools = LoopTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
  MessageInput = Message.Input,
> = Omit<TextRequestFields<M, Tools, Choice>, "tools"> &
  PromptOrMessages<MessageInput> & {
    readonly tools: Tools
    /**
     * Called after each step that has tool calls, with every step's response; returning `true` ends the loop without
     * running them.
     */
    readonly until?: (state: { readonly steps: ReadonlyArray<TextResponse> }) => boolean
  }

/**
 * Stream model calls, running the model's tool calls between them, until a step has no client-executed tool calls,
 * hits the output token limit, or `until` returns `true`. Tool calls whose input is not valid JSON get an error result
 * so the model can retry. A forced `toolChoice` applies to the first step only. Each step is wrapped in `step-start`
 * and `step-finish`, which carry its step index and usage; one `finish` ends the loop with the final step's reason and
 * `message` and the usage summed across steps.
 */
export const loop = <
  const M extends Model,
  Tools extends LoopTools = LoopTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LoopInput<M, Tools, Choice>,
  options?: StreamOptions,
): Stream.Stream<StreamEvent, AIError, AI.Service> => loopWithSignal(input, options, undefined)

/** Internal: the Promise client passes its `RunOptions.signal` so unstarted tool calls do not run after abort. */
export const loopWithSignal = <
  const M extends Model,
  Tools extends LoopTools = LoopTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LoopInput<M, Tools, Choice>,
  options?: StreamOptions,
  signal?: AbortSignal,
): Stream.Stream<StreamEvent, AIError, AI.Service> => {
  const { tools, until, ...rest } = input
  return Stream.unwrap(
    prepare({ ...rest, tools }).pipe(
      // Untyped callers may omit `tools`.
      Effect.map((built) =>
        driveLoop({ tools: runnableTools(tools ?? [], input.messages ?? []), until, options, signal }, built, [], undefined),
      ),
    ),
  )
}

// Tools that `Message.tools(...)` adds run like top-level ones; a later change with the same name replaces or removes them.
const runnableTools = (tools: LoopTools, messages: ReadonlyArray<Message | Message.Input>) =>
  messages
    .reduce<ReadonlyArray<AnyTool | ToolEntryInput>>(
      (current, message) =>
        message.role === "system" && message.tools !== undefined
          ? foldTools(
              current,
              message.tools.add ?? [],
              (message.tools.remove ?? []).map((item) => (typeof item === "string" ? item : item.name)),
            )
          : current,
      tools,
    )
    .filter(isTool)

export { collect, type LoopResponse } from "./loop.js"

interface Step {
  readonly response: TextResponse
  /** Calls whose input was not valid JSON, which the loop answers with an error. */
  readonly invalid: ReadonlyArray<ToolInputErrorEvent>
  readonly finish: FinishEvent
}

/**
 * Stream one model call. Its `finish` is held back: `after` gets the completed step and streams what follows it.
 * With `index`, the step's events are wrapped in `step-start` and `step-finish` carrying it. `step-start` waits for
 * the step's first event, so a call that fails before producing any has none.
 */
const stepStream = (
  request: TextRequest,
  index: number | undefined,
  options: StreamOptions | undefined,
  after: (step: Step) => Stream.Stream<StreamEvent, AIError, AI.Service>,
): Stream.Stream<StreamEvent, AIError, AI.Service> =>
  Stream.suspend(() => {
    let state = ResponseFold.empty()
    let finish: FinishEvent | undefined
    let started = false
    return Stream.unwrap(AI.Service.useSync((ai) => ai.stream(request, options))).pipe(
      Stream.mapAccumArray(
        () => undefined,
        (_, events) => {
          const out: StreamEvent[] = []
          for (const event of events) {
            state = ResponseFold.reduce(state, event)
            if (event.type === "finish") {
              finish = event
              continue
            }
            if (index !== undefined && !started) {
              started = true
              out.push(StreamEvent.stepStart({ index }))
            }
            out.push(event)
          }
          return [undefined, out] as const
        },
      ),
      Stream.mapError((error) => withPartial(error, ResponseFold.partial(state))),
      Stream.concat(
        Stream.suspend(() => {
          const response = ResponseFold.complete(state)
          if (!response || !finish) return Stream.empty
          const invalid = state.invalid
          const next = after({ response, invalid, finish })
          if (index === undefined) return next
          const stepFinish = StreamEvent.stepFinish({
            ...ResponseFold.finish(finish),
            index,
            usage: finish.usage,
            native: finish.native,
          })
          return Stream.concat(
            Stream.fromIterable(started ? [stepFinish] : [StreamEvent.stepStart({ index }), stepFinish]),
            next,
          )
        }),
      ),
    )
  })

interface LoopContext {
  readonly tools: ReadonlyArray<AnyTool>
  readonly until: LoopInput["until"]
  readonly options: StreamOptions | undefined
  readonly signal?: AbortSignal
}

const driveLoop = (
  context: LoopContext,
  request: TextRequest,
  steps: ReadonlyArray<TextResponse>,
  usage: Usage | undefined,
): Stream.Stream<StreamEvent, AIError, AI.Service> =>
  stepStream(request, steps.length, context.options, (step) => {
    const total = addUsage(usage, step.response.usage)
    const calls = pendingCalls(step.response, step.invalid)
    const done = [...steps, step.response]
    if (calls.length === 0 || context.until?.({ steps: done }))
      return Stream.succeed({ ...step.finish, usage: total, message: step.response.message })
    return Stream.unwrap(
      runTools(context.tools, calls, context.signal).pipe(
        Effect.map((results) =>
          Stream.fromIterable(results.flatMap((result) => result.events)).pipe(
            Stream.concat(driveLoop(context, nextRequest(request, step.response, calls, results), done, total)),
          ),
        ),
      ),
    )
  })

const prepare = (input: TextRequestInput) => tryRequest(() => request(input))

/** The failure for a response that is not a complete answer, or `undefined` when the model finished with `stop`. */
const incompleteAnswer = (response: TextResponse) => {
  const finish = response.finish
  if (finish.reason === "stop") return undefined
  const partial = ResponseFold.partialOf(response.message)
  const detail = finish.detail ? `: ${finish.detail}` : ""
  const message = {
    length: "The model stopped at its output limit before finishing",
    "content-filter":
      finish.raw === "refusal"
        ? `The model refused${detail}`
        : `A content filter stopped the model before it finished${detail}`,
    "tool-calls": "The model called a tool instead of answering",
    error: `The provider stopped with an error${finish.raw ? ` (${finish.raw})` : ""}`,
    unknown: `The model stopped without saying why${finish.raw ? ` (${finish.raw})` : ""}`,
  }[finish.reason]
  return new AIError({ reason: new AIError.Incomplete({ message, finish }), partial })
}

/** Normalize text request input into a plain `TextRequest`, with `prompt` turned into the one user message. */
export const request = <
  const M extends Model,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: TextRequestInput<M, Tools, Choice>,
): TextRequest<M> => {
  if ((input.prompt === undefined) === (input.messages === undefined))
    throw new AIError({
      reason: new AIError.InvalidRequest({
        message: "Pass exactly one of `prompt` or `messages`, not both or neither",
      }),
    })
  const tools = input.tools?.map(toEntry) ?? []
  const duplicate = duplicateTool(tools)
  if (duplicate !== undefined)
    throw new AIError({
      reason: new AIError.InvalidRequest({ message: `Duplicate tool name: ${duplicate}` }),
    })
  return {
    model: input.model,
    system: systemParts(input.system),
    messages: input.prompt === undefined ? (input.messages ?? []).map(Message.make) : [Message.user(input.prompt)],
    tools,
    toolChoice: input.toolChoice === undefined ? undefined : toolChoice(input.toolChoice),
    ...mergeGeneration(input),
    reasoning: input.reasoning,
    native: input.native,
    http: input.http,
    apiKey: input.apiKey,
    cache: input.cache,
    affinity: input.affinity,
    includeRaw: input.includeRaw,
  }
}

// Duplicate names are rejected per sibling level; a top-level tool and a namespace may share a name.
const duplicateTool = (entries: ReadonlyArray<ToolEntry>): string | undefined => {
  const seen = new Set<string>()
  for (const entry of entries) {
    const key = `${entry.type}:${entry.name}`
    if (seen.has(key)) return entry.name
    seen.add(key)
    if (entry.type === "namespace") {
      const nested = duplicateTool(entry.tools)
      if (nested !== undefined) return `${entry.name}.${nested}`
    }
  }
  return undefined
}

// A string is always a mode, so a tool named `auto` can only be forced with `{ type: "tool", name: "auto" }`.
const toolChoice = (input: ToolChoice.Input): ToolChoice => {
  if (typeof input !== "string") return input
  if (input === "auto" || input === "none" || input === "required") return { type: input }
  throw new AIError({
    reason: new AIError.InvalidRequest({
      message: `Unknown tool choice mode "${input}"; force a tool with { type: "tool", name: "${input}" }`,
    }),
  })
}

const systemParts = (input: TextRequestFields<Model>["system"]): ReadonlyArray<SystemPart> => {
  if (input === undefined) return []
  if (typeof input === "string") return [SystemPart.make(input)]
  return "type" in input ? [input] : [...input]
}

/** Compact a text request: a replacement window, or a checkpoint with `mechanism: "trigger"`. */
export function compact(
  input: CheckpointRequest,
  options: TriggerCompactOptions,
): Effect.Effect<CompactionCheckpointResponse, AIError, AI.Service>
export function compact(
  input: CompactionRequest,
  options?: EndpointCompactOptions,
): Effect.Effect<CompactionResponse, AIError, AI.Service>
export function compact(
  input: CheckpointRequest | CompactionRequest,
  options?: EndpointCompactOptions | TriggerCompactOptions,
) {
  return tryRequest(() => request<Model>(input)).pipe(
    Effect.flatMap((normalized) => compactRequest(normalized, options)),
  )
}

/** Compact through `AI` for `options.mechanism`, failing typed when the request's route does not support it. */
const compactRequest = (
  request: TextRequest,
  options?: EndpointCompactOptions | TriggerCompactOptions,
): Effect.Effect<CompactionResponse | CompactionCheckpointResponse, AIError, AI.Service> =>
  Effect.gen(function* () {
    const client = yield* AI.Service
    if (options?.mechanism === "trigger" && canCompact(request, options)) return yield* client.compact(request, options)
    if ((options?.mechanism === undefined || options.mechanism === "endpoint") && canCompact(request))
      return yield* client.compact(request, options)
    return yield* unsupportedCompaction(request.model, options?.mechanism)
  })

export { canCompact }

export * as Text from "./text.js"

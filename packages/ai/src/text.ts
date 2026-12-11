import { Effect, Stream } from "effect"
import type { StandardSchemaV1 } from "@standard-schema/spec"
import { tryRequest } from "./media-model.js"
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
  AssistantMessage,
  type TextResponse,
  type ToolInputError,
  ResponseFold,
  Message,
  type LanguageModel,
  SystemPart,
  type BaseRequest,
  type CachePolicy,
  type CompactionCheckpointResponse,
  type CompactionResponse,
  type Finish,
  ToolChoice,
  Usage,
  type JsonSchema,
  type NativeOptionsOf,
  type GenerationOptionsFields,
  type LLMRequest,
  type ToolEntryInput,
  withPartial,
  TextPart,
} from "./schema/index.js"
import { encodeJson } from "./utils/json.js"
import {
  compiled,
  isTool,
  toEntry,
  tool,
  type AnyTool,
  type ExecutableTool,
  type PromiseExecutableTool,
  type PromiseTool,
  type Tool,
  type ToolSchema,
} from "./tool.js"
import { runTools } from "./tool-runtime.js"
import { addUsage, nextRequest, pendingCalls, stepAssistant } from "./loop.js"
import { foldTools } from "./tool-updates.js"

/** Input accepted by `ai.request`, `ai.generate`, `ai.stream` and `ai.compact`. An `LLMRequest` is also a valid input. */
export type LLMRequestInput<
  Model extends LanguageModel = LanguageModel,
  Tools extends RequestTools = RequestTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
  MessageInput = Message.Input,
> = TextRequestFields<Model, Tools, Choice> & PromptOrMessages<MessageInput>

/**
 * What `text` and `object` take: plain input without `tools` or `toolChoice`, never a built `LLMRequest` (which
 * always carries `tools`). Callers with a built request use `generate`, `stream` or `loop`.
 */
export type TextInput<Model extends LanguageModel = LanguageModel, MessageInput = Message.Input> = Omit<
  TextRequestFields<Model>,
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
  Model extends LanguageModel,
  Tools extends RequestTools = RequestTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
> extends BaseRequest<Model, NoInfer<NativeOptionsOf<Model>>>,
    GenerationOptionsFields {
  readonly system?: string | SystemPart | ReadonlyArray<SystemPart>
  /**
   * Sent in array order. Pass `tool(...)` values or wire entries such as hosted provider tools. The same as a
   * `Message.tools({ add: tools })` leading the history.
   */
  readonly tools?: Tools
  /** A mode, or `{ type: "tool", name }` to force one of `tools`. A string is always a mode. */
  readonly toolChoice?: Choice & CheckedChoice<NoInfer<Choice>, NoInfer<Tools>>
  readonly cache?: CachePolicy
  /** Stable cache affinity for protocols that support provider-managed prompt caching. */
  readonly affinity?: string
  /** Emit a `raw` event with each provider frame before the events parsed from it. */
  readonly includeRaw?: boolean
}

/**
 * An Effect Schema or a Standard Schema (Zod, Valibot, ArkType) decodes and types `object`; a raw JSON Schema leaves it
 * `unknown`. A Standard Schema must also implement Standard JSON Schema, as tool inputs must.
 */
export type OutputSchema = ToolSchema<unknown> | StandardSchemaV1 | JsonSchema

export type OutputType<S extends OutputSchema> =
  S extends ToolSchema<infer T> ? T : S extends StandardSchemaV1 ? StandardSchemaV1.InferOutput<S> : unknown

export type ObjectResponse<T> = TextResponse & { readonly object: T }

/** Stream events for a request with `schema`: the `finish` event carries the decoded `object`. */
export type ObjectEvent<T> = Exclude<StreamEvent, Finish> | (Finish & { readonly object: T })

/** Loop events for a request with `schema`: the loop's `finish` event carries the decoded `object`. */
export type LoopObjectEvent<T> = Exclude<StreamEvent, Finish> | (Finish & { readonly object?: T })

/**
 * Run one model call and return its assistant `message`, `usage` and `finish`. With `schema`, the model must answer
 * through a forced tool call decoded into `object`; in `message` that call becomes the JSON text of the answer, so the
 * message can go straight into the history.
 */
export function generate<
  const Model extends LanguageModel,
  S extends OutputSchema,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
  options?: StreamOptions,
): Effect.Effect<ObjectResponse<OutputType<S>>, AIError, AI.Service>
export function generate<
  const Model extends LanguageModel,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LLMRequestInput<Model, Tools, Choice>,
  options?: StreamOptions,
): Effect.Effect<TextResponse, AIError, AI.Service>
export function generate(input: Input, options?: StreamOptions) {
  return prepare(input).pipe(
    Effect.flatMap(({ request, output }) =>
      AI.Service.use((ai) => ai.generate(request, options)).pipe(
        Effect.flatMap((response) =>
          output === undefined
            ? Effect.succeed(response)
            : decodeObject(output, response).pipe(
                Effect.map((object) => ({ ...response, message: answerAsText(response.message), object })),
              ),
        ),
      ),
    ),
  )
}

/**
 * Run one model call from plain input (no `tools`, never a built `LLMRequest`) and return the text of its answer,
 * which may be empty. Only a complete answer (`finish.reason` `"stop"`) returns; any other stop fails with an
 * `AIError` whose `partial` holds what arrived. Callers with a built request use `generate`, `stream` or `loop`.
 */
export const text = <const Model extends LanguageModel>(input: TextInput<Model>, options?: StreamOptions) =>
  validatePlainInput("text", input).pipe(
    Effect.flatMap(() => generate(input, options)),
    Effect.flatMap((response) => {
      const failure = incompleteAnswer(response)
      return failure === undefined ? Effect.succeed(Message.text(response.message)) : Effect.fail(failure)
    }),
  )

/**
 * Run one model call from plain input (no `tools`, never a built `LLMRequest`) that must answer with `schema`, and
 * return the decoded value. `loop` with `schema` runs tools first; `generate` with `schema` takes a built request.
 */
export const object = <const Model extends LanguageModel, S extends OutputSchema>(
  input: TextInput<Model> & { readonly schema: S },
  options?: StreamOptions,
) =>
  validatePlainInput("object", input).pipe(
    Effect.flatMap(() => generate(input, options)),
    Effect.map((response) => response.object),
  )

const validatePlainInput = (
  operation: "text" | "object",
  input: {
    readonly tools?: unknown
    readonly toolChoice?: unknown
    readonly messages?: ReadonlyArray<Message | Message.Input>
  },
): Effect.Effect<void, AIError> => {
  const detail =
    input.tools !== undefined
      ? "takes plain input without `tools`, not a built `LLMRequest`"
      : input.toolChoice !== undefined
        ? "takes plain input without `toolChoice`"
        : input.messages?.some((message) => message.role === "system" && (message.tools?.add?.length ?? 0) > 0)
          ? "cannot declare tools in `messages` (`Message.tools`)"
          : undefined
  if (detail === undefined) return Effect.void
  return Effect.fail(
    new AIError({
      reason: new AIError.InvalidRequest({
        message: `ai.${operation} ${detail}; use \`ai.generate\`, \`ai.stream\`, or \`ai.loop\` instead`,
      }),
    }),
  )
}

/**
 * Stream one model call. The `finish` event carries the assistant `message` and `usage`; with `schema`, also the
 * decoded `object`.
 */
export function stream<
  const Model extends LanguageModel,
  S extends OutputSchema,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
  options?: StreamOptions,
): Stream.Stream<ObjectEvent<OutputType<S>>, AIError, AI.Service>
export function stream<
  const Model extends LanguageModel,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LLMRequestInput<Model, Tools, Choice>,
  options?: StreamOptions,
): Stream.Stream<StreamEvent, AIError, AI.Service>
export function stream(input: Input, options?: StreamOptions) {
  return Stream.unwrap(
    prepare(input).pipe(
      Effect.map(({ request, output }) =>
        stepStream(request, undefined, options, (step) =>
          Stream.fromEffect(finishStep(step, step.response.usage, output)),
        ),
      ),
    ),
  )
}

export type LLMLoopInput<
  Model extends LanguageModel = LanguageModel,
  Tools extends LoopTools = LoopTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
  MessageInput = Message.Input,
> = Omit<TextRequestFields<Model, Tools, Choice>, "tools"> &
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
 * so the model can retry. A forced `toolChoice` applies to the first step only. Each step is wrapped in `step-start` and `step-finish`, which carry its step index and usage; one `finish` ends
 * the loop with the final step's reason and `message` and the usage summed across steps. With `schema`, the model ends
 * by calling the hidden answer tool, decoded into `object` on the `finish`; other tools called in that step still run.
 */
export function loop<
  const Model extends LanguageModel,
  S extends OutputSchema,
  Tools extends LoopTools = LoopTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LLMLoopInput<Model, Tools, Choice> & { readonly schema: S; readonly until?: undefined },
  options?: StreamOptions,
): Stream.Stream<ObjectEvent<OutputType<S>>, AIError, AI.Service>
export function loop<
  const Model extends LanguageModel,
  S extends OutputSchema,
  Tools extends LoopTools = LoopTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LLMLoopInput<Model, Tools, Choice> & { readonly schema: S; readonly until?: LLMLoopInput["until"] },
  options?: StreamOptions,
): Stream.Stream<LoopObjectEvent<OutputType<S>>, AIError, AI.Service>
export function loop<
  const Model extends LanguageModel,
  Tools extends LoopTools = LoopTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(input: LLMLoopInput<Model, Tools, Choice>, options?: StreamOptions): Stream.Stream<StreamEvent, AIError, AI.Service>
export function loop(input: LLMLoopInput & { readonly schema?: OutputSchema }, options?: StreamOptions) {
  const { tools, until, ...rest } = input
  return Stream.unwrap(
    prepare({ ...rest, tools }).pipe(
      // Untyped callers may omit `tools`.
      Effect.map(({ request, output }) =>
        driveLoop(
          { tools: runnableTools(tools ?? [], input.messages ?? []), until, output, options },
          request,
          [],
          undefined,
        ),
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

export { collect, type Collected, type CollectResult } from "./loop.js"

interface Step {
  readonly response: TextResponse
  /** Calls whose input was not valid JSON, which the loop answers with an error. */
  readonly invalid: ReadonlyArray<ToolInputError>
  readonly finish: Finish
}

/**
 * Stream one model call. Its `finish` is held back: `after` gets the completed step and streams what follows it.
 * With `index`, the step's events are wrapped in `step-start` and `step-finish` carrying it. `step-start` waits for
 * the step's first event, so a call that fails before producing any has none.
 */
const stepStream = (
  request: LLMRequest,
  index: number | undefined,
  options: StreamOptions | undefined,
  after: (step: Step) => Stream.Stream<StreamEvent, AIError, AI.Service>,
): Stream.Stream<StreamEvent, AIError, AI.Service> =>
  Stream.suspend(() => {
    let state = ResponseFold.empty()
    let finish: Finish | undefined
    let started = false
    return Stream.unwrap(AI.Service.useSync((ai) => ai.stream(request, options))).pipe(
      Stream.tap((event) =>
        Effect.sync(() => {
          state = ResponseFold.reduce(state, event)
          if (event.type === "finish") finish = event
        }),
      ),
      Stream.filter((event) => event.type !== "finish"),
      Stream.mapArray((events) => {
        if (index === undefined || started) return events
        started = true
        return [StreamEvent.stepStart({ index }), ...events]
      }),
      Stream.mapError((error) => withPartial(error, ResponseFold.partial(state))),
      Stream.concat(
        Stream.suspend(() => {
          const response = ResponseFold.complete(state)
          if (!response || !finish) return Stream.empty
          const invalid = state.events.filter((event) => event.type === "tool-input-error")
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

/** The `finish` that ends a stream or loop: the final step's `message`, the given `usage`, and the decoded `object`. */
const finishStep = (
  step: Step,
  usage: Usage | undefined,
  output: Tool | undefined,
): Effect.Effect<StreamEvent, AIError> => {
  const event: Finish = { ...step.finish, usage, message: step.response.message }
  if (output === undefined) return Effect.succeed(event)
  return decodeObject(output, step.response).pipe(
    Effect.map((object) => ({ ...event, message: answerAsText(step.response.message), object })),
  )
}

interface LoopContext {
  readonly tools: ReadonlyArray<AnyTool>
  readonly until: LLMLoopInput["until"]
  readonly output: Tool | undefined
  readonly options: StreamOptions | undefined
}

const driveLoop = (
  context: LoopContext,
  request: LLMRequest,
  steps: ReadonlyArray<TextResponse>,
  usage: Usage | undefined,
): Stream.Stream<StreamEvent, AIError, AI.Service> =>
  stepStream(request, steps.length, context.options, (step) => {
    const total = addUsage(usage, step.response.usage)
    const calls = pendingCalls(step.response, step.invalid, context.output && OBJECT_TOOL)
    const done = [...steps, step.response]
    const output = context.output
    // An answer alongside other calls ends the loop too, once every call in the step has its result. An answer with
    // invalid JSON input has an error instead of a result, and the model retries it.
    if (output !== undefined && calls.some((item) => item.call.name === OBJECT_TOOL && item.result !== undefined))
      return Stream.unwrap(
        decodeObject(output, step.response).pipe(
          Effect.flatMap((object) =>
            runTools(context.tools, calls).pipe(
              Effect.map((results) => {
                const finish: Finish = { ...step.finish, usage: total, message: stepAssistant(step.response, calls) }
                return Stream.fromIterable([...results.flatMap((result) => result.events), { ...finish, object }])
              }),
            ),
          ),
        ),
      )
    if (calls.length === 0 || context.until?.({ steps: done }))
      return Stream.fromEffect(finishStep(step, total, calls.length === 0 ? context.output : undefined))
    return Stream.unwrap(
      runTools(context.tools, calls).pipe(
        Effect.map((results) =>
          Stream.fromIterable(results.flatMap((result) => result.events)).pipe(
            Stream.concat(
              driveLoop(
                context,
                nextRequest(request, step.response, calls, results, context.output !== undefined),
                done,
                total,
              ),
            ),
          ),
        ),
      ),
    )
  })

const OBJECT_TOOL = "generate_object"

type Input = LLMRequestInput & { readonly schema?: OutputSchema }

// `schema` adds a hidden tool whose input is the answer. With other tools the model only has to call some tool.
const prepare = (input: Input) => {
  const { schema, ...rest } = input
  return tryRequest(() => {
    const description = "Return the structured result by calling this tool."
    const output: Tool | undefined =
      schema === undefined ? undefined : tool({ name: OBJECT_TOOL, description, input: schema })
    const tools = rest.tools ?? []
    const built = request(
      output === undefined
        ? rest
        : {
            ...rest,
            tools: [...tools, output],
            toolChoice: tools.length === 0 ? { type: "tool", name: OBJECT_TOOL } : { type: "required" },
          },
    )
    const duplicate = built.tools.find(
      (entry, index) => built.tools.findIndex((other) => other.name === entry.name) !== index,
    )
    if (duplicate) throw new Error(`Duplicate tool name: ${duplicate.name}`)
    return { request: built, output }
  })
}

// The answer tool's call becomes the JSON text a native JSON mode would have written, in the same place, so the
// history holds the answer without a tool call that never gets a result.
const answerAsText = (message: AssistantMessage) =>
  new AssistantMessage({
    ...message,
    content: message.content.map((part) =>
      part.type === "tool-call" && part.name === OBJECT_TOOL ? TextPart.make(encodeJson(part.input)) : part,
    ),
  })

const decodeObject = (output: Tool, response: TextResponse) => {
  const call = Message.toolCalls(response.message).find((part) => part.name === OBJECT_TOOL)
  // The partial shows the answer tool's input as the JSON text it would have decoded from.
  const answered = { ...response, message: answerAsText(response.message) }
  const unreadable = (problem: "missing" | "decode", message: string, cause?: unknown) =>
    new AIError({
      reason: new AIError.StructuredOutput({ message, problem, cause }),
      partial: ResponseFold.partialOf(answered.message),
    })
  // A cut-off, filtered or refused answer arrives with truncated or no input, so a decode error would hide why.
  const reason = response.finish.reason
  const stopped = reason === "length" || reason === "content-filter" ? incompleteAnswer(answered) : undefined
  if (stopped) return Effect.fail(stopped)
  if (call)
    return compiled(output)
      .decode(call.input)
      .pipe(Effect.mapError((error) => unreadable("decode", `schema decode failed: ${error.message}`, error)))
  return Effect.fail(unreadable("missing", `model did not call the forced \`${OBJECT_TOOL}\` tool`))
}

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

/** Normalize text request input into a plain `LLMRequest`, with `prompt` turned into the one user message. */
export const request = <
  const Model extends LanguageModel,
  Tools extends RequestTools = RequestTools,
  const Choice extends ToolChoice.Input = ToolChoice.Input,
>(
  input: LLMRequestInput<Model, Tools, Choice>,
): LLMRequest<Model> => {
  if ((input.prompt === undefined) === (input.messages === undefined))
    throw new AIError({
      reason: new AIError.InvalidRequest({
        message: "Pass exactly one of `prompt` or `messages`, not both or neither",
      }),
    })
  return {
    model: input.model,
    system: systemParts(input.system),
    messages: input.prompt === undefined ? (input.messages ?? []).map(Message.make) : [Message.user(input.prompt)],
    tools: input.tools?.map(toEntry) ?? [],
    toolChoice: input.toolChoice === undefined ? undefined : toolChoice(input.toolChoice),
    ...mergeGeneration(input),
    native: input.native,
    http: input.http,
    apiKey: input.apiKey,
    cache: input.cache,
    affinity: input.affinity,
    includeRaw: input.includeRaw,
  }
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

const systemParts = (input: TextRequestFields<LanguageModel>["system"]): ReadonlyArray<SystemPart> => {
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
  return tryRequest(() => request<LanguageModel>(input)).pipe(
    Effect.flatMap((normalized) => compactRequest(normalized, options)),
  )
}

/** Compact through `AI` for `options.mechanism`, failing typed when the request's route does not support it. */
const compactRequest = (
  request: LLMRequest,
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

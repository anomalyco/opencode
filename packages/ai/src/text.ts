import { Effect, Schema, Stream } from "effect"
import type { StandardSchemaV1 } from "@standard-schema/spec"
import { httpApi } from "./api-internal.js"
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
  type ToolCallPart,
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
  type FinishDetails,
  ToolChoice,
  ToolDefinition,
  type ToolEntry,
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
  compileSchema,
  isTool,
  toEntry,
  type AnyTool,
  type ExecutableTool,
  type PromiseExecutableTool,
  type PromiseTool,
  type Tool,
  type ToolSchema,
} from "./tool.js"
import { runTools } from "./tool-runtime.js"
import { addUsage, invalidPending, nextRequest, pendingCalls, stepAssistant } from "./loop.js"
import { addsTools, foldTools } from "./tool-updates.js"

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
 * Run one model call and return its assistant `message`, `usage` and `finish`. With `schema`, the model answers with
 * JSON decoded into `object` (natively where supported, or through a hidden fallback tool whose call becomes the JSON
 * text of `message`), so `message` can go straight into the history.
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
  return prepare(input, "single").pipe(
    Effect.flatMap(({ request, output }) =>
      AI.Service.use((ai) => ai.generate(request, options)).pipe(
        Effect.flatMap((response) => {
          if (output === undefined) return Effect.succeed(response)
          if (output.mode === "native")
            return decodeObject(output, { response }).pipe(Effect.map((object) => ({ ...response, object })))
          const call = Message.toolCalls(response.message).find((part) => part.name === output.toolName)
          const message = answerAsText(response.message, output.toolName)
          const finish = normalizeFinishDetails(response.finish, message, call !== undefined)
          const visible = { ...response, message, finish }
          return decodeObject(output, { response: visible, answerCall: call }).pipe(
            Effect.map((object) => ({ ...visible, object })),
          )
        }),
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
 * Stream one model call. The `finish` event carries the assistant `message` and `usage`; with `schema`, the structured
 * JSON streams as text events and `finish` carries the decoded `object`.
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
    prepare(input, "single").pipe(
      Effect.map(({ request, output }) =>
        stepStream(request, undefined, options, output, (step) =>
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
 * the loop with the final step's reason and `message` and the usage summed across steps. With `schema`, the final
 * structured JSON streams as text events and is decoded into `object` on `finish`; any sibling user tools called in
 * that step still run.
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
    prepare({ ...rest, tools }, "loop").pipe(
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

type OutputPlan =
  | {
      readonly mode: "native"
      readonly decode: (input: unknown) => Effect.Effect<unknown, Schema.SchemaError>
    }
  | {
      readonly mode: "tool"
      readonly toolName: string
      readonly decode: (input: unknown) => Effect.Effect<unknown, Schema.SchemaError>
    }

interface Step {
  readonly response: TextResponse
  /** User tool calls whose input was not valid JSON, which the loop answers with an error. */
  readonly invalid: ReadonlyArray<ToolInputError>
  readonly finish: Finish
  readonly answerCall?: Pick<ToolCallPart, "input">
  readonly answerError?: ToolInputError
}

/**
 * Stream one model call. Its `finish` is held back: `after` gets the completed step and streams what follows it.
 * When `output` uses the hidden fallback tool, its tool events are translated into text events so the stream and
 * `finish.message` agree. With `index`, the step's events are wrapped in `step-start` and `step-finish` carrying it.
 */
const stepStream = (
  request: LLMRequest,
  index: number | undefined,
  options: StreamOptions | undefined,
  output: OutputPlan | undefined,
  after: (step: Step) => Stream.Stream<StreamEvent, AIError, AI.Service>,
): Stream.Stream<StreamEvent, AIError, AI.Service> =>
  Stream.suspend(() => {
    const answerTool = output?.mode === "tool" ? output.toolName : undefined
    let state = ResponseFold.empty()
    let finish: Finish | undefined
    let started = false
    let answerCall: Pick<ToolCallPart, "input"> | undefined
    let answerError: ToolInputError | undefined
    const answerStarted = new Set<string>()
    const answerEnded = new Set<string>()

    const translate = (event: StreamEvent): ReadonlyArray<StreamEvent> => {
      if (event.type === "finish") {
        finish = event
        return []
      }
      if (answerTool === undefined) return [event]
      if (event.type === "tool-input-start" && event.name === answerTool) {
        answerStarted.add(event.id)
        return [StreamEvent.textStart({ id: event.id, native: event.native })]
      }
      if (event.type === "tool-input-delta" && event.name === answerTool) {
        if (answerStarted.has(event.id)) return [StreamEvent.textDelta({ id: event.id, text: event.text })]
        answerStarted.add(event.id)
        return [StreamEvent.textStart({ id: event.id }), StreamEvent.textDelta({ id: event.id, text: event.text })]
      }
      if (event.type === "tool-input-end" && event.name === answerTool) {
        if (!answerStarted.has(event.id) || answerEnded.has(event.id)) return []
        answerEnded.add(event.id)
        return [StreamEvent.textEnd({ id: event.id, native: event.native })]
      }
      if (event.type === "tool-call" && event.name === answerTool) {
        answerCall ??= event
        if (answerStarted.has(event.id)) {
          if (answerEnded.has(event.id)) return []
          answerEnded.add(event.id)
          return [StreamEvent.textEnd({ id: event.id, native: event.native })]
        }
        answerStarted.add(event.id)
        answerEnded.add(event.id)
        return [
          StreamEvent.textStart({ id: event.id }),
          StreamEvent.textDelta({ id: event.id, text: encodeJson(event.input) }),
          StreamEvent.textEnd({ id: event.id, native: event.native }),
        ]
      }
      if (event.type === "tool-input-error" && event.name === answerTool) {
        answerError ??= event
        if (answerStarted.has(event.id)) {
          if (answerEnded.has(event.id)) return []
          answerEnded.add(event.id)
          return [StreamEvent.textEnd({ id: event.id })]
        }
        if (event.raw.length === 0) return []
        answerStarted.add(event.id)
        answerEnded.add(event.id)
        return [
          StreamEvent.textStart({ id: event.id }),
          StreamEvent.textDelta({ id: event.id, text: event.raw }),
          StreamEvent.textEnd({ id: event.id }),
        ]
      }
      return [event]
    }

    return Stream.unwrap(AI.Service.useSync((ai) => ai.stream(request, options))).pipe(
      Stream.flatMap((event) => {
        const visible = translate(event)
        for (const mapped of visible) state = ResponseFold.reduce(state, mapped)
        if (visible.length === 0) return Stream.empty
        if (index === undefined || started) return Stream.fromIterable(visible)
        started = true
        return Stream.fromIterable([StreamEvent.stepStart({ index }), ...visible])
      }),
      Stream.mapError((error) => withPartial(error, ResponseFold.partial(state))),
      Stream.concat(
        Stream.suspend(() => {
          if (!finish) return Stream.empty
          const normalized = normalizeFinishEvent(finish, state.message, answerCall !== undefined)
          state = ResponseFold.reduce(state, normalized)
          const response = ResponseFold.complete(state)
          if (!response) return Stream.empty
          const invalid = state.events.filter((event) => event.type === "tool-input-error")
          const next = after({ response, invalid, finish: normalized, answerCall, answerError })
          if (index === undefined) return next
          const stepFinish = StreamEvent.stepFinish({
            ...ResponseFold.finish(normalized),
            index,
            usage: normalized.usage,
            native: normalized.native,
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
  output: OutputPlan | undefined,
): Effect.Effect<StreamEvent, AIError> => {
  const event: Finish = { ...step.finish, usage, message: step.response.message }
  if (output === undefined) return Effect.succeed(event)
  return decodeObject(output, step).pipe(Effect.map((object) => ({ ...event, object })))
}

interface LoopContext {
  readonly tools: ReadonlyArray<AnyTool>
  readonly until: LLMLoopInput["until"]
  readonly output: OutputPlan | undefined
  readonly options: StreamOptions | undefined
}

const driveLoop = (
  context: LoopContext,
  request: LLMRequest,
  steps: ReadonlyArray<TextResponse>,
  usage: Usage | undefined,
): Stream.Stream<StreamEvent, AIError, AI.Service> =>
  stepStream(request, steps.length, context.options, context.output, (step) => {
    const total = addUsage(usage, step.response.usage)
    const calls = pendingCalls(step.response, step.invalid)
    const done = [...steps, step.response]
    const output = context.output
    // In fallback tool mode, an answer alongside sibling user tools ends the loop once those user tools finish.
    if (output?.mode === "tool" && step.answerCall !== undefined) {
      if (step.response.finish.reason === "length" || step.response.finish.reason === "content-filter")
        return Stream.fromEffect(finishStep(step, total, output))
      return Stream.unwrap(
        decodeObject(output, step).pipe(
          Effect.flatMap((object) => {
            if (calls.length === 0 || context.until?.({ steps: done }))
              return Effect.succeed(
                Stream.fromIterable([{ ...step.finish, usage: total, message: step.response.message, object }]),
              )
            return runTools(context.tools, calls).pipe(
              Effect.map((results) => {
                const finish: Finish = { ...step.finish, usage: total, message: stepAssistant(step.response, calls) }
                return Stream.fromIterable([...results.flatMap((result) => result.events), { ...finish, object }])
              }),
            )
          }),
        ),
      )
    }
    const answerRetry =
      output?.mode === "tool" &&
      step.answerCall === undefined &&
      step.answerError !== undefined &&
      step.response.finish.reason !== "length" &&
      step.response.finish.reason !== "content-filter"
        ? invalidPending(step.answerError)
        : undefined
    const hasPending = calls.length > 0 || answerRetry !== undefined
    if (!hasPending || context.until?.({ steps: done }))
      return Stream.fromEffect(finishStep(step, total, !hasPending ? output : undefined))
    return Stream.unwrap(
      runTools(context.tools, calls).pipe(
        Effect.map((results) => {
          const wireCalls = answerRetry === undefined ? calls : [...calls, answerRetry]
          const wireResults =
            answerRetry === undefined
              ? results
              : [...results, { result: { type: "error" as const, value: answerRetry.error ?? "" }, events: [] }]
          return Stream.fromIterable(results.flatMap((result) => result.events)).pipe(
            Stream.concat(
              driveLoop(
                context,
                nextRequest(
                  request,
                  step.response,
                  wireCalls,
                  wireResults,
                  output?.mode === "tool" ? output.toolName : undefined,
                ),
                done,
                total,
              ),
            ),
          )
        }),
      ),
    )
  })

const OBJECT_TOOL = "generate_object"

type Input = LLMRequestInput & { readonly schema?: OutputSchema }

const invalidRequest = (message: string) => new AIError({ reason: new AIError.InvalidRequest({ message }) })

const canUseNative = (base: LLMRequest, jsonSchema: JsonSchema): boolean => {
  if (base.model.capabilities?.structuredOutput !== true) return false
  const api = httpApi(base.model)
  const support = api?.protocol.structuredOutput
  if (support === undefined || support === false) return false
  return support === true ? true : support({ ...base, outputSchema: jsonSchema })
}

const forceableToolNames = (base: LLMRequest) => {
  const names = (tools: ReadonlyArray<ToolEntry>, path: ReadonlyArray<string>): ReadonlyArray<string> =>
    tools.flatMap((entry) =>
      entry.type === "namespace"
        ? names(entry.tools, [...path, entry.name])
        : [[...path, entry.name].join("."), [...path, entry.name].join("_")],
    )
  const added = base.messages.flatMap((message) =>
    message.role === "system" && message.tools !== undefined ? message.tools.add : [],
  )
  return new Set(names([...base.tools, ...added], []))
}

const usedToolNames = (base: LLMRequest) => {
  const names = new Set<string>(forceableToolNames(base))
  for (const entry of base.tools) names.add(entry.name)
  for (const message of base.messages) {
    if (message.role === "system" && message.tools !== undefined) {
      for (const entry of message.tools.add) names.add(entry.name)
    }
    if (message.role === "assistant") {
      for (const part of message.content) {
        if (part.type === "tool-call") names.add(part.name)
      }
    }
  }
  return names
}

const pickAnswerToolName = (used: ReadonlySet<string>): string => {
  if (!used.has(OBJECT_TOOL)) return OBJECT_TOOL
  for (let i = 1; ; i++) {
    const candidate = `${OBJECT_TOOL}_${i}`
    if (!used.has(candidate)) return candidate
  }
}

const prepare = (input: Input, mode: "single" | "loop") => {
  const { schema, ...rest } = input
  return tryRequest(() => {
    const base = request(rest)
    const duplicate = base.tools.find(
      (entry, index) => base.tools.findIndex((other) => other.name === entry.name) !== index,
    )
    if (duplicate) throw invalidRequest(`Duplicate tool name: ${duplicate.name}`)
    if (schema === undefined) return { request: base, output: undefined }
    if (base.outputSchema !== undefined) throw invalidRequest("Cannot set both `schema` and `outputSchema`")

    const { jsonSchema, decode } = compileSchema(schema)
    const hasTools = base.tools.length > 0 || addsTools(base)
    const useNative = canUseNative(base, jsonSchema)
    const choice = base.toolChoice

    if (choice?.type === "tool") {
      if (!forceableToolNames(base).has(choice.name))
        throw invalidRequest(`Tool choice names "${choice.name}", which is not one of the request's tools`)
      if (mode === "single")
        throw invalidRequest(
          `toolChoice forcing "${choice.name}" conflicts with schema in a single-step call; use ai.loop to run tools before returning structured output`,
        )
    }
    if (choice?.type === "required") {
      if (mode === "single")
        throw invalidRequest(
          `toolChoice: "required" conflicts with schema in a single-step call; use ai.loop to run tools before returning structured output`,
        )
      if (!hasTools) throw invalidRequest(`toolChoice: "required" requires at least one tool when used with schema`)
    }

    if (useNative)
      return {
        request: { ...base, outputSchema: jsonSchema },
        output: { mode: "native" as const, decode },
      }

    if (choice?.type === "none")
      throw invalidRequest(`toolChoice: "none" conflicts with schema when using tool-based structured output`)
    if (choice?.type === "auto")
      throw invalidRequest(
        `toolChoice: "auto" conflicts with schema when using tool-based structured output; omit toolChoice so the structured output tool can be required`,
      )

    const toolName = pickAnswerToolName(usedToolNames(base))
    const resolvedChoice: ToolChoice = choice ?? (hasTools ? { type: "required" } : { type: "tool", name: toolName })
    const supportedChoices = base.model.capabilities?.tools?.choice
    if (supportedChoices !== undefined && !supportedChoices.includes(resolvedChoice.type))
      throw invalidRequest(
        `${base.model.provider}/${base.model.id} does not support forced tool choice required for tool-based structured output with this schema`,
      )
    const answerDef = ToolDefinition.make({
      name: toolName,
      description: "Return the structured result by calling this tool.",
      inputSchema: jsonSchema,
    })
    return {
      request: { ...base, tools: [...base.tools, answerDef], toolChoice: resolvedChoice },
      output: { mode: "tool" as const, toolName, decode },
    }
  })
}

const normalizeFinishDetails = (finish: FinishDetails, message: AssistantMessage, answered: boolean): FinishDetails =>
  answered && finish.reason === "tool-calls" && Message.toolCalls(message).length === 0
    ? { ...finish, reason: "stop" }
    : finish

const normalizeFinishEvent = (finish: Finish, message: AssistantMessage, answered: boolean): Finish =>
  answered && finish.reason === "tool-calls" && Message.toolCalls(message).length === 0
    ? { ...finish, reason: "stop" }
    : finish

// The answer tool's call becomes the JSON text a native JSON mode would have written, in the same place, so the
// history holds the answer without a tool call that never gets a result.
const answerAsText = (message: AssistantMessage, toolName: string) =>
  new AssistantMessage({
    ...message,
    content: message.content.map((part) =>
      part.type === "tool-call" && part.name === toolName ? TextPart.make(encodeJson(part.input)) : part,
    ),
  })

const decodeJsonString = Schema.decodeUnknownEffect(Schema.fromJsonString(Schema.Unknown))

const decodeObject = (
  output: OutputPlan,
  step: {
    readonly response: TextResponse
    readonly answerCall?: Pick<ToolCallPart, "input">
    readonly answerError?: ToolInputError
  },
) => {
  const unreadable = (problem: "missing" | "decode", message: string, cause?: unknown) =>
    new AIError({
      reason: new AIError.StructuredOutput({ message, problem, cause }),
      partial: ResponseFold.partialOf(step.response.message),
    })
  // A cut-off, filtered or refused answer arrives with truncated or no input, so a decode error would hide why.
  const reason = step.response.finish.reason
  const stopped = reason === "length" || reason === "content-filter" ? incompleteAnswer(step.response) : undefined
  if (stopped) return Effect.fail(stopped)

  if (output.mode === "native") {
    const raw = Message.text(step.response.message).trim()
    if (raw === "") return Effect.fail(unreadable("missing", "model did not return a structured JSON answer"))
    return decodeJsonString(raw).pipe(
      Effect.flatMap((parsed) => output.decode(parsed)),
      Effect.mapError((error) => unreadable("decode", `schema decode failed: ${error.message}`, error)),
    )
  }

  if (step.answerCall !== undefined)
    return output
      .decode(step.answerCall.input)
      .pipe(Effect.mapError((error) => unreadable("decode", `schema decode failed: ${error.message}`, error)))
  if (step.answerError !== undefined)
    return Effect.fail(unreadable("decode", `schema decode failed: invalid JSON input (${step.answerError.raw})`))
  return Effect.fail(unreadable("missing", `model did not call the forced \`${output.toolName}\` tool`))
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
  const outputSchema =
    "outputSchema" in input ? (input as { readonly outputSchema?: JsonSchema }).outputSchema : undefined
  return {
    model: input.model,
    system: systemParts(input.system),
    messages: input.prompt === undefined ? (input.messages ?? []).map(Message.make) : [Message.user(input.prompt)],
    tools: input.tools?.map(toEntry) ?? [],
    toolChoice: input.toolChoice === undefined ? undefined : toolChoice(input.toolChoice),
    ...(outputSchema === undefined ? {} : { outputSchema }),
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
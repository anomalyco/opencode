import { Effect, Schema } from "effect"
import {
  AIError,
  StreamEvent,
  type ToolCallPart,
  ToolFailure,
  ToolResultValue,
  type ToolResultValue as ToolResultValueType,
} from "./schema/index.js"
import { compiled, project, type AnyTool, type ToolExecuteContext } from "./tool.js"

const isToolResultValue = Schema.is(ToolResultValue)

export interface DispatchResult {
  readonly result: ToolResultValueType
  readonly events: ReadonlyArray<StreamEvent>
}

/**
 * Execute one canonical tool call without owning provider IO or continuation. The model gets back an error result for
 * a call it got wrong or a `ToolFailure`; a value that breaks the tool's own `output` schema is a bug in the tool, so
 * it fails with an `AIError` instead.
 */
export const dispatch = (tools: ReadonlyArray<AnyTool>, call: ToolCallPart): Effect.Effect<DispatchResult, AIError> =>
  dispatchCall(tools, call)

const dispatchCall = (
  tools: ReadonlyArray<AnyTool>,
  call: ToolCallPart,
  signal?: AbortSignal,
): Effect.Effect<DispatchResult, AIError> => {
  const name = call.namespace === undefined ? call.name : `${call.namespace}.${call.name}`
  const tool = tools.find((item) => item.name === name)
  if (!tool)
    return Effect.succeed(
      result(call, {
        type: "error",
        value: `No tool named "${name}" is currently available. Please use a tool from the available tool list.`,
      }),
    )
  const execute = tool.execute as ExecuteFn | undefined
  if (!execute) return Effect.succeed(result(call, { type: "error", value: `Tool has no execute handler: ${name}` }))

  return decodeAndExecute(tool, execute, call, signal).pipe(
    Effect.map((value) => result(call, value)),
    Effect.catchTag("Tool.Error", (failure) => Effect.succeed(result(call, { type: "error", value: failure.message }))),
  )
}

/** A call the loop answers after a step. With `error`, it is not run and the model gets that back. */
export interface PendingCall {
  readonly call: ToolCallPart
  readonly error?: string
}

/** Run a step's tool calls concurrently, with results in call order. */
export const runTools = (tools: ReadonlyArray<AnyTool>, calls: ReadonlyArray<PendingCall>, signal?: AbortSignal) =>
  Effect.forEach(
    calls,
    (item) =>
      item.error !== undefined
        ? Effect.succeed(result(item.call, { type: "error", value: item.error }))
        : dispatchCall(tools, item.call, signal),
    { concurrency: "unbounded" },
  )

const toToolFailure = (error: unknown) =>
  new ToolFailure({ message: error instanceof Error ? error.message : String(error), error })

const isPromiseLike = (value: unknown): value is PromiseLike<unknown> =>
  (typeof value === "object" || typeof value === "function") &&
  value !== null &&
  "then" in value &&
  typeof value.then === "function"

type ExecuteFn = (input: unknown, context: ToolExecuteContext & { readonly signal: AbortSignal }) => unknown

// `execute` may be a Promise tool's, which reads `context.signal`; it is aborted when the call is interrupted.
const invoke = (
  execute: ExecuteFn,
  input: unknown,
  context: ToolExecuteContext,
  signal?: AbortSignal,
): Effect.Effect<unknown, ToolFailure> =>
  Effect.suspend(() => {
    // The caller's signal can abort while an earlier sibling is executing. Do not start this tool; the
    // interrupted loop ends the step and rejects with the abort reason.
    if (signal?.aborted) return Effect.never
    const controller = new AbortController()
    return Effect.try({
      try: () => execute(input, { ...context, signal: controller.signal }),
      catch: toToolFailure,
    }).pipe(
      Effect.flatMap((output) => {
        if (Effect.isEffect(output)) return output as Effect.Effect<unknown, ToolFailure>
        if (isPromiseLike(output))
          return Effect.tryPromise({ try: () => Promise.resolve(output), catch: toToolFailure })
        return Effect.succeed(output)
      }),
      Effect.onInterrupt(() => Effect.sync(() => controller.abort())),
    )
  })

const decodeAndExecute = (tool: AnyTool, execute: ExecuteFn, call: ToolCallPart, signal?: AbortSignal) => {
  const codecs = compiled(tool)
  return codecs.decode(call.input).pipe(
    Effect.mapError((error) => new ToolFailure({ message: `Invalid tool input: ${error.message}` })),
    Effect.flatMap((decoded) =>
      invoke(
        execute,
        decoded,
        {
          id: call.id,
          name: call.name,
          namespace: call.namespace,
        },
        signal,
      ).pipe(
        Effect.flatMap((value) =>
          codecs.encode(value).pipe(
            Effect.mapError(
              (error) =>
                new AIError({
                  reason: new AIError.InvalidOutput({
                    message: `Tool ${tool.name} returned a value that doesn't match its output schema: ${error.message}`,
                  }),
                }),
            ),
          ),
        ),
        Effect.map((encoded) =>
          codecs.legacyResult && isToolResultValue(encoded) ? encoded : project(tool, decoded, call.id, encoded),
        ),
      ),
    ),
  )
}

const result = (call: ToolCallPart, value: ToolResultValueType): DispatchResult => ({
  result: value,
  events: [
    StreamEvent.toolResult({
      id: call.id,
      name: call.name,
      namespace: call.namespace,
      result: value,
      native: call.native,
    }),
  ],
})

export const ToolRuntime = { dispatch } as const

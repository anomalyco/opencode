import { Effect, Schema } from "effect"
import {
  AIError,
  StreamEvent,
  type ToolCallPart,
  ToolFailure,
  ToolResultValue,
  type ToolResultValue as ToolResultValueType,
} from "./schema/index.js"
import { compiled, project, registeredExecute, type AnyTool, type ToolExecute, type ToolExecuteContext } from "./tool.js"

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
export const dispatch = (tools: ReadonlyArray<AnyTool>, call: ToolCallPart): Effect.Effect<DispatchResult, AIError> => {
  const name = call.namespace === undefined ? call.name : `${call.namespace}.${call.name}`
  const tool = tools.find((item) => item.name === name)
  if (!tool)
    return Effect.succeed(
      result(call, {
        type: "error",
        value: `No tool named "${name}" is currently available. Please use a tool from the available tool list.`,
      }),
    )
  if (!tool.execute)
    return Effect.succeed(result(call, { type: "error", value: `Tool has no execute handler: ${name}` }))
  const execute = registeredExecute(tool.execute) ?? withSignal(tool.execute as ToolExecute<any, any>)

  return decodeAndExecute(tool, execute, call).pipe(
    Effect.map((value) => result(call, value)),
    Effect.catchTag("Tool.Error", (failure) => Effect.succeed(result(call, { type: "error", value: failure.message }))),
  )
}

/** A call the loop answers after a step. With `error` or `result`, it is not run and the model gets that back. */
export interface PendingCall {
  readonly call: ToolCallPart
  readonly error?: string
  readonly result?: ToolResultValueType
}

/** Run a step's tool calls concurrently, with results in call order. */
export const runTools = (tools: ReadonlyArray<AnyTool>, calls: ReadonlyArray<PendingCall>) =>
  Effect.forEach(
    calls,
    (item) => {
      if (item.error !== undefined) return Effect.succeed(result(item.call, { type: "error", value: item.error }))
      if (item.result !== undefined) return Effect.succeed(result(item.call, item.result))
      return dispatch(tools, item.call)
    },
    { concurrency: "unbounded" },
  )

const toToolFailure = (error: unknown) =>
  new ToolFailure({ message: error instanceof Error ? error.message : String(error), error })

const isPromiseLike = (value: unknown): value is PromiseLike<unknown> =>
  (typeof value === "object" || typeof value === "function") &&
  value !== null &&
  "then" in value &&
  typeof value.then === "function"

const invoke = (
  execute: ToolExecute<any, any>,
  input: unknown,
  context: ToolExecuteContext,
): Effect.Effect<unknown, ToolFailure> =>
  Effect.try({ try: () => execute(input, context), catch: toToolFailure }).pipe(
    Effect.flatMap((output) => {
      if (Effect.isEffect(output)) return output as Effect.Effect<unknown, ToolFailure>
      if (isPromiseLike(output))
        return Effect.tryPromise({ try: () => Promise.resolve(output), catch: toToolFailure })
      return Effect.succeed(output)
    }),
  )

// An `execute` no tool was built with may be a Promise tool's, so it gets a `signal` that aborts on interrupt.
const withSignal =
  (execute: ToolExecute<any, any>): ToolExecute<any, any> =>
  (input, context) =>
    Effect.suspend(() => {
      const controller = new AbortController()
      return invoke(execute, input, { ...context, signal: controller.signal } as ToolExecuteContext).pipe(
        Effect.onInterrupt(() => Effect.sync(() => controller.abort())),
      )
    })

const decodeAndExecute = (tool: AnyTool, execute: ToolExecute<any, any>, call: ToolCallPart) => {
  const codecs = compiled(tool)
  return codecs.decode(call.input).pipe(
    Effect.mapError((error) => new ToolFailure({ message: `Invalid tool input: ${error.message}` })),
    Effect.flatMap((decoded) =>
      invoke(execute, decoded, {
        id: call.id,
        name: call.name,
        namespace: call.namespace,
      }).pipe(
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

import { Effect, Schema } from "effect"
import {
  AIError,
  InvalidProviderOutputError,
  StreamEvent,
  type ToolCallPart,
  ToolFailure,
  ToolOutput,
  ToolResultValue,
  type ToolOutput as ToolOutputType,
  type ToolResultValue as ToolResultValueType,
} from "./schema/index.js"
import { compiled, project, type Tool } from "./tool.js"

const isToolResultValue = Schema.is(ToolResultValue)

export interface ToolSettlement {
  readonly result: ToolResultValueType
  readonly output?: ToolOutputType
}

export interface DispatchResult extends ToolSettlement {
  readonly events: ReadonlyArray<StreamEvent>
}

/**
 * Execute one canonical tool call without owning provider IO or continuation. The model gets back an error result for
 * a call it got wrong or a `ToolFailure`; a value that breaks the tool's own `output` schema is a bug in the tool, so
 * it fails with an `AIError` instead.
 */
export const dispatch = (tools: ReadonlyArray<Tool>, call: ToolCallPart): Effect.Effect<DispatchResult, AIError> => {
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

  return decodeAndExecute(tool, call).pipe(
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
export const runTools = (tools: ReadonlyArray<Tool>, calls: ReadonlyArray<PendingCall>) =>
  Effect.forEach(
    calls,
    (item) => {
      if (item.error !== undefined) return Effect.succeed(result(item.call, { type: "error", value: item.error }))
      if (item.result !== undefined) return Effect.succeed(result(item.call, item.result))
      return dispatch(tools, item.call)
    },
    { concurrency: "unbounded" },
  )

const decodeAndExecute = (tool: Tool, call: ToolCallPart): Effect.Effect<ToolSettlement, ToolFailure | AIError> => {
  const codecs = compiled(tool)
  return codecs.decode(call.input).pipe(
    Effect.mapError((error) => new ToolFailure({ message: `Invalid tool input: ${error.message}` })),
    Effect.flatMap((decoded) =>
      tool.execute!(decoded, {
        id: call.id,
        name: call.name,
        namespace: call.namespace,
      }).pipe(
        Effect.flatMap((value) =>
          codecs.encode(value).pipe(
            Effect.mapError(
              (error) =>
                new AIError({
                  reason: new InvalidProviderOutputError({
                    message: `Tool ${tool.name} returned a value that doesn't match its output schema: ${error.message}`,
                  }),
                }),
            ),
          ),
        ),
        Effect.map((encoded) => {
          if (codecs.legacyResult && isToolResultValue(encoded))
            return { result: encoded, output: ToolOutput.fromResultValue(encoded) }
          const output = project(tool, decoded, call.id, encoded)
          const result = ToolOutput.toResultValue(output)
          return result.type === "error" ? { result } : { result, output }
        }),
      ),
    ),
  )
}

const result = (call: ToolCallPart, value: ToolResultValueType | ToolSettlement): DispatchResult => {
  const settlement = isToolResultValue(value) ? { result: value } : value
  return {
    result: settlement.result,
    output: settlement.output,
    events: [
      StreamEvent.toolResult({
        id: call.id,
        name: call.name,
        namespace: call.namespace,
        result: settlement.result,
        output: settlement.output,
        native: call.native,
      }),
    ],
  }
}

export const ToolRuntime = { dispatch } as const

import z from 'zod/v4'

import { toolResultOutputSchema } from './messages/content-part'

export const printModeStartSchema = z.object({
  type: z.literal('start'),
  agentId: z.string().optional(),
  messageHistoryLength: z.number(),
})
export type PrintModeStart = z.infer<typeof printModeStartSchema>

export const printModeErrorSchema = z.object({
  type: z.literal('error'),
  message: z.string(),
  /** Auto-recovered stream endings ('stream-interrupted': connection cut
   *  mid-response; 'output-limit': reasoning ended with no usable answer;
   *  'provider-error': the provider reported a retryable failure mid-stream).
   *  The agent loop is automatically taking another step; UIs show a
   *  transient retrying indicator rather than a failure. */
  source: z
    .enum(['stream-interrupted', 'output-limit', 'provider-error'])
    .optional(),
})
export type PrintModeError = z.infer<typeof printModeErrorSchema>

export const printModeDownloadStatusSchema = z.object({
  type: z.literal('download'),
  version: z.string(),
  status: z.enum(['complete', 'failed']),
})
export type PrintModeDownloadStatus = z.infer<
  typeof printModeDownloadStatusSchema
>

export const printModeToolCallSchema = z.object({
  type: z.literal('tool_call'),
  toolCallId: z.string(),
  toolName: z.string(),
  input: z.record(z.string(), z.any()),
  agentId: z.string().optional(),
  parentAgentId: z.string().optional(),
  includeToolCall: z.boolean().optional(),
})
export type PrintModeToolCall = z.infer<typeof printModeToolCallSchema>

export const printModeToolResultSchema = z.object({
  type: z.literal('tool_result'),
  toolCallId: z.string(),
  toolName: z.string(),
  output: toolResultOutputSchema.array(),
  parentAgentId: z.string().optional(),
})
export type PrintModeToolResult = z.infer<typeof printModeToolResultSchema>

export const printModeTextSchema = z.object({
  type: z.literal('text'),
  text: z.string(),
  agentId: z.string().optional(),
})
export type PrintModeText = z.infer<typeof printModeTextSchema>

export const printModeFinishSchema = z.object({
  type: z.literal('finish'),
  agentId: z.string().optional(),
  totalCost: z.number(),
})
export type PrintModeFinish = z.infer<typeof printModeFinishSchema>

export const printModeSubagentStartSchema = z.object({
  type: z.literal('subagent_start'),
  agentId: z.string(),
  agentType: z.string(),
  displayName: z.string(),
  /** The spawner's 1-2 word name for this agent's piece of work. */
  name: z.string().optional(),
  onlyChild: z.boolean(),
  parentAgentId: z.string().optional(),
  params: z.record(z.string(), z.any()).optional(),
  prompt: z.string().optional(),
})
export type PrintModeSubagentStart = z.infer<
  typeof printModeSubagentStartSchema
>

export const printModeSubagentFinishSchema = z.object({
  type: z.literal('subagent_finish'),
  agentId: z.string(),
  agentType: z.string(),
  displayName: z.string(),
  /** The spawner's 1-2 word name for this agent's piece of work. */
  name: z.string().optional(),
  onlyChild: z.boolean(),
  parentAgentId: z.string().optional(),
  params: z.record(z.string(), z.any()).optional(),
  prompt: z.string().optional(),
  /** Optional for older senders. A terminal event can mean failure or cancellation. */
  status: z.enum(['completed', 'failed', 'interrupted']).optional(),
  /** A short, safe explanation; never an exception dump or provider response. */
  detail: z.string().optional(),
})
export type PrintModeSubagentFinish = z.infer<
  typeof printModeSubagentFinishSchema
>

export const printModeReasoningDeltaSchema = z.object({
  type: z.literal('reasoning_delta'),
  text: z.string(),
  ancestorRunIds: z.string().array(),
  runId: z.string(),
  /** The reasoning agent's stable id (matches subagent_start/subagent_chunk
   *  agentId), so consumers can attribute reasoning to the right agent. */
  agentId: z.string(),
})
export type PrintModeReasoningDelta = z.infer<
  typeof printModeReasoningDeltaSchema
>

/** A tool call's arguments as the model writes them. Display only, never
 *  input: the call runs, and its `tool_call` event follows under a different
 *  id, once the arguments are complete. `done` ends the preview, sent for
 *  every call that started, whether or not a `tool_call` follows. The SDK
 *  hands these to `handleToolInput` alone, never to `handleEvent`. */
export const printModeToolInputSchema = z.object({
  type: z.literal('tool_input'),
  /** The provider's id for the call being written. */
  inputId: z.string(),
  toolName: z.string(),
  /** Argument text appended since the last event for this call. */
  delta: z.string(),
  done: z.boolean().optional(),
  agentId: z.string().optional(),
  parentAgentId: z.string().optional(),
})
export type PrintModeToolInput = z.infer<typeof printModeToolInputSchema>

export const printModeEventSchema = z.discriminatedUnion('type', [
  printModeDownloadStatusSchema,
  printModeErrorSchema,
  printModeFinishSchema,
  printModeStartSchema,
  printModeSubagentFinishSchema,
  printModeSubagentStartSchema,
  printModeTextSchema,
  printModeToolCallSchema,
  printModeToolResultSchema,
  printModeToolInputSchema,

  printModeReasoningDeltaSchema,
])

export type PrintModeEvent = z.infer<typeof printModeEventSchema>

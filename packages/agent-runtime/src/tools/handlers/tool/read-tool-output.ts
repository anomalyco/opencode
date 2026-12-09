import { jsonToolResult } from '@codebuff/common/util/messages'

import { readToolOutput } from '../../../util/tool-output-cap'

import type { CodebuffToolHandlerFunction } from '../handler-function-type'
import type {
  CodebuffToolCall,
  CodebuffToolOutput,
} from '@codebuff/common/tools/list'
import type { AgentState } from '@codebuff/common/types/session-state'

export const handleReadToolOutput = (async (params: {
  previousToolCallFinished: Promise<void>
  toolCall: CodebuffToolCall<'read_tool_output'>
  agentState: AgentState
}): Promise<{ output: CodebuffToolOutput<'read_tool_output'> }> => {
  const { previousToolCallFinished, toolCall, agentState } = params
  await previousToolCallFinished
  return { output: jsonToolResult(readToolOutput(agentState, toolCall.input)) }
}) satisfies CodebuffToolHandlerFunction<'read_tool_output'>

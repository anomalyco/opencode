import z from 'zod/v4'

import { jsonValueSchema } from '../../../types/json'
import { jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'read_tool_output'
const endsAgentStep = false
const inputSchema = z.object({
  id: z.string().describe('The id from the cut note.'),
  field: z.string().optional().describe('The field from the cut note.'),
  offset: z
    .number()
    .int()
    .min(0)
    .optional()
    .describe('The character to start at. Default 0.'),
})
const description = `Read the cut part of a long tool result. The cut note gives the input. Returns up to 10,000 characters per call.`

export const readToolOutputParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(jsonValueSchema),
} satisfies $ToolParams

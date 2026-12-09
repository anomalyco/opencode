import z from 'zod/v4'

import { updateFileResultSchema } from './str-replace'
import { jsonToolResultSchema, repairInput } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'write_file'
const endsAgentStep = false
const fileSchema = z.object({
  path: z
    .string()
    .min(1, 'Path cannot be empty')
    .describe('Path from the project root.'),
  instructions: z
    .string()
    .optional()
    .describe('One sentence: what the change does.'),
  content: z.string().describe('The full file content.'),
})
/** `contents` or `_content` for `content` (~115-270 calls/day, Nov 2026). */
function contentAlias(input: Record<string, unknown>) {
  if (input.content === undefined) {
    const alias = input.contents ?? input._content
    if (typeof alias === 'string') input.content = alias
  }
  return input
}
const inputSchema = repairInput(contentAlias, fileSchema)
const description = `Create a file, or replace all of its content. To delete or rename a file, use the terminal.`

export const writeFileParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(updateFileResultSchema),
} satisfies $ToolParams

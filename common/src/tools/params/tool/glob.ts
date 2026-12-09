import z from 'zod/v4'

import { jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'glob'
const endsAgentStep = false
const inputSchema = z.object({
  pattern: z
    .string()
    .min(1, 'Pattern cannot be empty')
    .describe('e.g. *.js or src/glob/*.ts'),
  cwd: z
    .string()
    .optional()
    .describe('Directory to search, from the project root.'),
  max_results: z
    .number()
    .int()
    .positive()
    .optional()
    .describe('Max paths to return.'),
})
const description = `Find files by name pattern. Returns paths, newest first.`

export const globParams = {
  toolName,
  description,
  endsAgentStep,
  inputSchema,
  outputSchema: jsonToolResultSchema(
    z.union([
      z.object({
        files: z.array(z.string()).describe('Array of matching file paths'),
        count: z
          .number()
          .describe('Total number of files matching the pattern'),
        message: z.string().describe('Success message'),
      }),
      z.object({
        errorMessage: z.string().describe('Error message if search failed'),
      }),
    ]),
  ),
} satisfies $ToolParams

import z from 'zod/v4'

import {
  coerceToArray,
  jsonToolResultSchema,
  liftSingleReplacement,
  normalizeReplacementAliases,
  repairInput,
} from '../utils'

import type { $ToolParams } from '../../constants'

export const updateFileResultSchema = z.union([
  z.object({
    file: z.string(),
    message: z.string(),
  }),
  z.object({
    file: z.string(),
    errorMessage: z.string(),
    patch: z.string().optional(),
  }),
])

const toolName = 'str_replace'
const endsAgentStep = false
const editsSchema = z.object({
  path: z.string().min(1, 'Path cannot be empty').describe('File to edit.'),
  replacements: z.preprocess(
    coerceToArray,
    z
      .array(
        z.preprocess(
          normalizeReplacementAliases,
          z.object({
            oldString: z
              .string()
              .min(1, 'oldString cannot be empty')
              .describe('Exact text to replace, with its whitespace.'),
            newString: z.string().describe('New text. Empty deletes.'),
            allowMultiple: z
              .boolean()
              .optional()
              .default(false)
              .describe('Replace every match.'),
          }),
        ),
      )
      .min(1, 'Replacements cannot be empty'),
  ),
})
const inputSchema = repairInput(liftSingleReplacement, editsSchema)
const description = `Edit a file by replacing exact text. Put all edits to one file in one call.`

export const strReplaceParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(updateFileResultSchema),
} satisfies $ToolParams

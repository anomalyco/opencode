import z from 'zod/v4'

import { jsonToolResultSchema, repairInput } from '../utils'

import type { $ToolParams } from '../../constants'

/** A number in `flags` is a result cap in the wrong field: drop it rather than refuse the search. */
function dropNumericFlags(input: Record<string, unknown>) {
  if (typeof input.flags === 'number') delete input.flags
  return input
}

const toolName = 'code_search'
const endsAgentStep = true
const searchSchema = z.object({
  pattern: z
    .string()
    .min(1, 'Pattern cannot be empty')
    .describe('Rust regex. Escape { and }.'),
  flags: z
    .string()
    .optional()
    .describe(
      'ripgrep flags, e.g. "-i", "-g *.ts", "-g !*.test.ts", "-C 2", "-l", "-F".',
    ),
  cwd: z
    .string()
    .optional()
    .describe(
      'Directory to search, from the project root. Default: the whole project.',
    ),
  maxResults: z
    .number()
    .int()
    .positive()
    .optional()
    .default(15)
    .describe('Max results per file. Default 15. Max 250 in total.'),
})
const inputSchema = repairInput(dropNumericFlags, searchSchema)
const legacyInputSchema = inputSchema
const buildDescription = (guidance: string) =>
  `
Search file contents and names with ripgrep. Skips binary, hidden and gitignored files, and never searches .env files. Use a narrow pattern, e.g. "function handleAuth", not "handleAuth".
${guidance}
`.trim()

const legacyDescription = buildDescription(
  'Use read_files when you know the file.',
)
const description = buildDescription(
  // read_files says how to read a range of a big file.
  'Results have line numbers.',
)

export const codeSearchDisplayVariants = {
  legacy: { description: legacyDescription, inputSchema: legacyInputSchema },
  windowed: { description, inputSchema },
}

export const codeSearchParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(
    z.union([
      z.object({
        stdout: z.string(),
        stderr: z.string().optional(),
        exitCode: z.number().optional(),
        message: z.string(),
      }),
      z.object({
        errorMessage: z.string(),
      }),
    ]),
  ),
} satisfies $ToolParams

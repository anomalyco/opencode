import z from 'zod/v4'

import { jsonToolResultSchema, repairInput } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'web_search'
const endsAgentStep = true
const keywordQuery = z.string().trim().min(1).max(200)
const searchSchema = z.object({
  query: keywordQuery.describe(
    'Keywords, 3-6 words. Use exact names and errors.',
  ),
  objective: z
    .string()
    .trim()
    .min(1)
    .max(5000)
    .optional()
    .describe('What you need to find out, with versions and context.'),
  additional_queries: z
    .array(keywordQuery)
    .max(2)
    .optional()
    .describe('Up to 2 more queries for the same goal.'),
  live: z
    .boolean()
    .optional()
    .describe('Get fresh pages. Slower. Use only for recent facts.'),
})
/** More than two `additional_queries` (~230 calls/day, Nov 2026): search the first two. */
function keepTwoAdditionalQueries(input: Record<string, unknown>) {
  if (Array.isArray(input.additional_queries))
    input.additional_queries = input.additional_queries.slice(0, 2)
  return input
}
const inputSchema = repairInput(keepTwoAdditionalQueries, searchSchema)
const description = `Search the web. Returns excerpts with URLs. Answer from the excerpts and cite the URLs. Use read_url when you need more detail.`

export const webSearchParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(
    z.union([
      z.object({
        result: z.string(),
      }),
      z.object({
        errorMessage: z.string(),
      }),
    ]),
  ),
} satisfies $ToolParams

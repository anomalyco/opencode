import z from 'zod/v4'

import { jsonToolResultSchema, repairInput } from '../utils'

import type { $ToolParams } from '../../constants'

/** An out-of-range `max_chars` is clamped rather than refused. */
function clampMaxChars(input: Record<string, unknown>) {
  if (typeof input.max_chars === 'number') {
    input.max_chars = Math.min(50_000, Math.max(1_000, input.max_chars))
  }
  return input
}

const toolName = 'read_url'
const endsAgentStep = true
const urlSchema = z.object({
  url: z.url().refine((value) => {
    try {
      const parsedUrl = new URL(value)
      return parsedUrl.protocol === 'http:' || parsedUrl.protocol === 'https:'
    } catch {
      return false
    }
  }, 'URL must use http:// or https://'),
  objective: z
    .string()
    .trim()
    .min(1)
    .max(5000)
    .optional()
    .describe('What to find on the page. Leave out to read it in order.'),
  live: z
    .boolean()
    .optional()
    .describe('Get a fresh copy. Use only for recent facts.'),
  max_chars: z
    .number()
    .int()
    .min(1_000)
    .max(50_000)
    .default(20_000)
    .optional()
    .describe('Max characters. Default 20,000.'),
})
const inputSchema = repairInput(clampMaxChars, urlSchema)

const description = `Read the text of a web page. Use it instead of curl.`

export const readUrlParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(
    z.union([
      z.object({
        url: z.string(),
        finalUrl: z.string().optional(),
        status: z.number().optional(),
        contentType: z.string().optional(),
        title: z.string().optional(),
        description: z.string().optional(),
        publishDate: z.string().optional(),
        text: z.string(),
        truncated: z.boolean(),
      }),
      z.object({
        url: z.string().optional(),
        errorMessage: z.string(),
      }),
    ]),
  ),
} satisfies $ToolParams

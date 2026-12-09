import z from 'zod/v4'

import { coerceToArray, jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'suggest_followups'
const endsAgentStep = false

const followupSchema = z.object({
  prompt: z
    .string()
    .describe(
      'Sent as the user message on click. One sentence that names the result, not the steps.',
    ),
  label: z.string().optional().describe('Short card label.'),
})

export type SuggestFollowup = z.infer<typeof followupSchema>

const inputSchema = z.object({
  followups: z.preprocess(
    coerceToArray,
    z.array(followupSchema).min(1, 'Must provide at least one followup'),
  ),
})

const outputSchema = z.object({
  message: z.string(),
})

// The order rule (finish the tools, write the answer, then this tool) was in
// the CLI's system prompt; without it the CLI ended 40% of sessions' turns
// with cards and no answer (2026-11-07; docs/freebuff-muse-spark.md).
const description = `After a task, suggest about 3 next prompts the user can click. First finish all tool work and write your full answer as text, then call this last. Never put the answer in this tool. Suggest work you can do, not "commit" or tasks for the user. Do not repeat earlier suggestions.`

export const suggestFollowupsParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(outputSchema),
} satisfies $ToolParams

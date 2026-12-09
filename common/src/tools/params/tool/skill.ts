import z from 'zod/v4'

import { jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'skill'
const endsAgentStep = true

const inputSchema = z.object({
  name: z.string().min(1),
})

const outputValueSchema = z.object({
  name: z.string(),
  description: z.string(),
  content: z.string(),
  license: z.string().optional(),
})

/**
 * Placeholder marker that will be replaced with the actual available skills XML.
 * This is replaced at runtime when generating tool prompts.
 */
export const AVAILABLE_SKILLS_PLACEHOLDER = '{{AVAILABLE_SKILLS}}'

// Base description - the full description with available skills is generated dynamically
const baseDescription = `Load a skill's full instructions by name. Skills:
${AVAILABLE_SKILLS_PLACEHOLDER}
Skills added in this session also load.`

export const skillParams = {
  toolName,
  endsAgentStep,
  description: baseDescription.trim(),
  inputSchema,
  outputSchema: jsonToolResultSchema(outputValueSchema),
} satisfies $ToolParams

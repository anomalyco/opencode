import z from 'zod/v4'

import { coerceToArray, jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

export const questionSchema = z.object({
  question: z.string(),
  header: z.string().max(18).optional().describe(
    // Tell the llm 12 chars so that if it goes over slightly, it will still be under the max.
    'A label of 12 characters max, e.g. "Auth method".',
  ),
  options: z
    .preprocess(
      coerceToArray,
      z
        .object({
          label: z.string(),
          description: z.string().optional(),
        })
        .array()
        .refine((opts) => opts.length >= 2, {
          message: 'Each question must have at least 2 options',
        }),
    )
    .describe('2 or more options. Do not add "Other": the UI adds it.'),

  multiSelect: z
    .boolean()
    .default(false)
    .describe('Let the user pick more than one.'),
  validation: z
    .object({
      maxLength: z.number().optional(),
      minLength: z.number().optional(),
      pattern: z.string().optional(),
      patternError: z.string().optional(),
    })
    .optional()
    .describe('Rules for the "Other" text.'),
})

export type AskUserQuestion = z.infer<typeof questionSchema>

const toolName = 'ask_user'
const endsAgentStep = true
const inputSchema = z.object({
  questions: z.preprocess(
    coerceToArray,
    z.array(questionSchema).min(1, 'Must provide at least one question'),
  ),
})

const outputSchema = z.object({
  answers: z
    .array(
      z.object({
        questionIndex: z.number(),
        selectedOption: z
          .string()
          .optional()
          .describe('The selected option text (single-select mode)'),
        selectedOptions: z
          .array(z.string())
          .optional()
          .describe('Array of selected option texts (multi-select mode)'),
        otherText: z
          .string()
          .optional()
          .describe('Custom text input (if user typed their own answer)'),
      }),
    )
    .optional()
    .describe(
      'Array of user answers, one per question. Each answer has either selectedOption (single), selectedOptions (multi), or otherText.',
    ),
  skipped: z
    .boolean()
    .optional()
    .describe('True if user skipped the questions'),
})

const description = `Ask the user multiple choice questions and wait for the answers. Use it only when you cannot continue without the answer and a wrong guess wastes much work. Otherwise choose, and say what you chose.`

export const askUserParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(outputSchema),
} satisfies $ToolParams

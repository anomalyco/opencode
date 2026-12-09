import z from 'zod/v4'

import { coerceToArray } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'write_todos'
const endsAgentStep = false
const inputSchema = z.object({
  todos: z
    .preprocess(
      coerceToArray,
      z.array(
        z.object({
          task: z.string(),
          completed: z.boolean().default(false),
        }),
      ),
    )
    .describe('Every step the request needs, in order. Nothing extra.'),
})
const description = `Write a step list for a task with several steps. Not for a question or a small change. After each step, send the full list again with that step completed.`

export const writeTodosParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: z.tuple([
    z.object({
      type: z.literal('json'),
      value: z.object({
        message: z.string(),
      }),
    }),
  ]),
} satisfies $ToolParams

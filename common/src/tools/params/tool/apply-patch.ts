import z from 'zod/v4'

import { coerceToObject, jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

export const applyPatchResultSchema = z.union([
  z.object({
    message: z.string(),
    applied: z.array(
      z.object({
        file: z.string(),
        action: z.enum(['add', 'update', 'delete']),
      }),
    ),
  }),
  z.object({
    errorMessage: z.string(),
  }),
])

const toolName = 'apply_patch'
const endsAgentStep = false

const operationSchema = z.discriminatedUnion('type', [
  z.object({
    type: z.literal('create_file'),
    path: z.string().min(1, 'Path cannot be empty'),
    diff: z.string().min(1, 'Diff cannot be empty'),
  }),
  z.object({
    type: z.literal('update_file'),
    path: z.string().min(1, 'Path cannot be empty'),
    diff: z.string().min(1, 'Diff cannot be empty'),
  }),
  z.object({
    type: z.literal('delete_file'),
    path: z.string().min(1, 'Path cannot be empty'),
  }),
])

export type ApplyPatchOperation = z.infer<typeof operationSchema>

const inputSchema = z.object({
  operation: z.preprocess(coerceToObject, operationSchema),
})

const description = `Change one file with a Codex-style patch.
- create_file: path and diff, every line starts with +.
- update_file: path and a unified diff with @@ hunks.
- delete_file: path only.`

export const applyPatchParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(applyPatchResultSchema),
} satisfies $ToolParams

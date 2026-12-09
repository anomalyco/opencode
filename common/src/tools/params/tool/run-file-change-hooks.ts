import z from 'zod/v4'

import { terminalCommandOutputSchema } from './run-terminal-command'
import { jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'run_file_change_hooks'
const endsAgentStep = true
const inputSchema = z.object({
  files: z.array(z.string()).describe('The files you changed.'),
})
const description = `Run the project's checks (tests, lint, typecheck) that match the files you changed.`

export const runFileChangeHooksParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(
    z
      .union([
        terminalCommandOutputSchema.and(
          z.object({
            hookName: z.string(),
          }),
        ),
        z.object({
          errorMessage: z.string(),
        }),
      ])
      .array(),
  ),
} satisfies $ToolParams

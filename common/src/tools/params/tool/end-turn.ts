import z from 'zod/v4'

import { textToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'end_turn'
const endsAgentStep = true
const inputSchema = z.object({})
const description = `End your turn and give control to the user. Use it only when the work is done or you need the user's answer. Do not call it with other tools in the same response.`

export const endTurnParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: textToolResultSchema(),
} satisfies $ToolParams

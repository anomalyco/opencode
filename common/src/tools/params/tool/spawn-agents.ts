import z from 'zod/v4'

import { jsonObjectSchema } from '../../../types/json'
import { coerceToArray, coerceToObject, jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

export const spawnAgentsOutputSchema = z
  .object({
    agentType: z.string(),
  })
  .and(jsonObjectSchema)
  .array()

/** Most agents one spawn_agents call may spawn; the runtime handler refuses a
 *  bigger batch with the same number, so bypassing this schema changes nothing. */
export const MAX_SPAWN_AGENTS_PER_CALL = 6

/** Most subagents of any type one root run may have running at once, nested
 *  ones included. Each spawn_agents call is held to MAX_SPAWN_AGENTS_PER_CALL
 *  on its own, which nesting multiplies (6 agents each spawning 6 is 42 live);
 *  the runtime handler refuses a spawn past this total. An agent counts until
 *  it reports, so a parent waiting on its children keeps its slot too (a
 *  file-picker and its file-lister take two). Freebuff Projects subagents keep
 *  their own count (FREEBUFF_PROJECTS_MAX_LIVE_SUBAGENTS), and each one gets
 *  this same allowance for its own helpers and their spawns, apart from the
 *  root's. */
export const MAX_LIVE_SUBAGENTS_PER_ROOT = 20

const toolName = 'spawn_agents'
const endsAgentStep = true
const inputSchema = z.object({
  agents: z.preprocess(
    coerceToArray,
    z
      .object({
        agent_type: z.string().describe('An agent name, not a tool name.'),
        name: z
          .string()
          .optional()
          .describe(
            'A 1-2 word name for its part of the work. The user sees it.',
          ),
        prompt: z.string().optional().describe('The task for the agent.'),
        params: z
          .preprocess(coerceToObject, z.object({}).catchall(z.any()))
          .optional()
          .describe("The agent's params. Give every required field."),
      })
      .array()
      // One swarm at a time, and never a big one: a free-mode root once
      // fanned out to 21 subagents in a single call (2026-10-10). The
      // runtime handler enforces the same ceiling, so a caller that
      // bypasses the schema still cannot.
      .max(
        MAX_SPAWN_AGENTS_PER_CALL,
        `Spawn at most ${MAX_SPAWN_AGENTS_PER_CALL} agents in one call. For more, spawn again after these return.`,
      ),
  ),
})

const description = `Start agents to do parts of the task. They run at the same time and return their final answers. Max ${MAX_SPAWN_AGENTS_PER_CALL} per call. To use a tool, call it directly, not through an agent.`

export const spawnAgentsParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(spawnAgentsOutputSchema),
} satisfies $ToolParams

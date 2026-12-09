/**
 * The agent harness KPIs (docs/agent-harness-kpis.md): one `agent_turn` row
 * per user turn, written by the web API when the turn's root run finishes.
 * The runtime measures what only it sees (time, tool calls, the task check)
 * and sends it with the FINISH; the server adds what only it sees (cost,
 * tokens, requests, the surface).
 */

import { parseAgentId } from '../util/agent-id-parsing'
import {
  FREEBUFF_DESKTOP_AUTORUN_AGENT_ID,
  FREEBUFF_PROJECT_UNDERSTANDING_AGENT_ID,
  isFreebuffRootAgent,
} from './free-agents'

/**
 * A root run of one of these is a user turn: a Freebuff root agent, but not
 * the Desktop auto-run decider or the project-understanding agent, which run
 * beside a turn rather than as one.
 */
export function isAgentTurnAgent(fullAgentId: string): boolean {
  if (!isFreebuffRootAgent(fullAgentId)) return false
  const { agentId } = parseAgentId(fullAgentId)
  return (
    agentId !== FREEBUFF_DESKTOP_AUTORUN_AGENT_ID &&
    agentId !== FREEBUFF_PROJECT_UNDERSTANDING_AGENT_ID
  )
}

/** Where a turn ran, as the KPI wall splits it. */
export const AGENT_TURN_SURFACES = ['cli', 'desktop', 'web', 'mobile'] as const
export type AgentTurnSurface = (typeof AGENT_TURN_SURFACES)[number]

export const TASK_CHECK_ANSWERS = ['yes', 'no', 'undecided'] as const
export type TaskCheckAnswer = (typeof TASK_CHECK_ANSWERS)[number]

/** What the runtime sends with a user turn's FINISH. */
export type TurnKpis = {
  /** From the turn's start to its end, before any background work. */
  durationMs: number
  /** From the turn's start to the first streamed token; null if none came. */
  ttftMs: number | null
  /** Tool calls the model made, sub-agents included. */
  toolCalls: number
  /** Of those, the ones refused before running: an unknown or unavailable
   *  tool, or input that did not match the tool's schema. */
  badToolCalls: number
  /** The task check's answer, on the turns it ran on and answered. */
  taskCheck?: TaskCheckAnswer
}

/** The share of user turns the task check runs on, chosen at random. */
export const TASK_CHECK_SAMPLE_RATE = 0.1

/** `codebuff_metadata` key that marks a task-check request: the server leaves
 *  it out of the turn's cost, tokens and requests. */
export const TASK_CHECK_METADATA_KEY = 'task_check'

export const TASK_CHECK_TIMEOUT_MS = 5 * 60_000

/**
 * Asked of the agent's own model after the turn, with the turn's full history
 * in front of it. Only what the user has asked counts, not what they might
 * ask later or what they never asked for.
 */
export const TASK_CHECK_PROMPT = `Stop working. Do not call any tools. Answer one question about this conversation.

Based only on what the user has asked so far, has the agent delivered it?

- yes: everything the user asked for so far is done.
- no: the user asked for something the agent has not delivered.
- undecided: there is no task yet, the work is still in progress, or the conversation does not show whether it was delivered.

Judge the agent only on what the user asked. Do not count things the user never asked for.

Reply with exactly one word: yes, no or undecided.`

/** The answer in a task-check reply, or null when it is not one. */
export function readTaskCheck(reply: string): TaskCheckAnswer | null {
  const words = reply
    .toLowerCase()
    .replace(/<think>[\s\S]*?<\/think>/g, ' ')
    .match(/[a-z]+/g)
  // One word was asked for; a few around it are tolerated ("Answer: yes").
  if (!words?.length || words.length > 5) return null
  const found = new Set(
    words.filter((word): word is TaskCheckAnswer =>
      (TASK_CHECK_ANSWERS as readonly string[]).includes(word),
    ),
  )
  return found.size === 1 ? [...found][0] : null
}

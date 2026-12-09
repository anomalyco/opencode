/**
 * What the runtime measures of a user turn for its `agent_turn` row
 * (common/src/constants/agent-turn-kpis.ts): time, first token and tool calls,
 * sub-agents included. Kept here, keyed by the turn's root run id, rather than
 * on the AgentState that hosts persist: nothing of it outlives the turn.
 */

import type { TurnKpis } from '@codebuff/common/constants/agent-turn-kpis'

type Tally = {
  startedAt: number
  firstTokenAt: number | null
  endedAt: number | null
  toolCalls: number
  badToolCalls: number
}

/** A turn whose FINISH never came (a crashed host) is dropped past this. */
const MAX_OPEN_TURNS = 1_000

const tallies = new Map<string, Tally>()

/** The run a run's turn is keyed by: its root's. */
function rootRunId(state: {
  runId?: string
  ancestorRunIds?: string[]
}): string | undefined {
  return state.ancestorRunIds?.[0] ?? state.runId
}

export function beginTurnTally(runId: string, startedAt: number): void {
  if (tallies.size >= MAX_OPEN_TURNS) {
    const oldest = tallies.keys().next().value
    if (oldest !== undefined) tallies.delete(oldest)
  }
  tallies.set(runId, {
    startedAt,
    firstTokenAt: null,
    endedAt: null,
    toolCalls: 0,
    badToolCalls: 0,
  })
}

export function noteTurnFirstToken(state: {
  runId?: string
  ancestorRunIds?: string[]
}): void {
  const id = rootRunId(state)
  const tally = id ? tallies.get(id) : undefined
  if (tally && tally.firstTokenAt === null) tally.firstTokenAt = Date.now()
}

/** One tool call the model made; `bad` when it was refused before running. */
export function countTurnToolCall(
  state: { runId?: string; ancestorRunIds?: string[] },
  bad = false,
): void {
  const id = rootRunId(state)
  const tally = id ? tallies.get(id) : undefined
  if (!tally) return
  tally.toolCalls++
  if (bad) tally.badToolCalls++
}

/** A call already counted by {@link countTurnToolCall} was refused. */
export function countTurnBadToolCall(state: {
  runId?: string
  ancestorRunIds?: string[]
}): void {
  const id = rootRunId(state)
  const tally = id ? tallies.get(id) : undefined
  if (tally) tally.badToolCalls++
}

/** The turn's own work is over; background work after it is not timed. */
export function endTurnTally(runId: string): void {
  const tally = tallies.get(runId)
  if (tally && tally.endedAt === null) tally.endedAt = Date.now()
}

/** The turn's numbers, once, for its FINISH. */
export function takeTurnKpis(
  runId: string,
  taskCheck?: TurnKpis['taskCheck'],
): TurnKpis | undefined {
  const tally = tallies.get(runId)
  if (!tally) return undefined
  tallies.delete(runId)
  const endedAt = tally.endedAt ?? Date.now()
  return {
    durationMs: Math.max(0, endedAt - tally.startedAt),
    ttftMs:
      tally.firstTokenAt === null
        ? null
        : Math.max(0, tally.firstTokenAt - tally.startedAt),
    toolCalls: tally.toolCalls,
    badToolCalls: tally.badToolCalls,
    ...(taskCheck ? { taskCheck } : {}),
  }
}

/** A child `spawn_agents` is about to run. `agentId` is its runtime id. */
export type SubagentSlotRequest = {
  agentId: string
  agentType: string
  name: string
  assignment: string
}

export type SubagentSlotOutcome = 'completed' | 'failed' | 'interrupted'

export type SubagentSlot =
  | {
      admitted: true
      /** Aborts when the child may no longer run (its slot was lost). */
      signal?: AbortSignal
      /** The child ended. Called once, never rejects. */
      release: (outcome: SubagentSlotOutcome) => Promise<void>
    }
  /** `message` is the spawn's error, written for the spawning agent. */
  | { admitted: false; message: string }

/**
 * A host's limit on running subagents, asked once per `spawn_agents` call for
 * the whole batch: one answer per request, in order. A rejection refuses the
 * batch.
 */
export type AcquireSubagentSlots = (
  requests: readonly SubagentSlotRequest[],
) => Promise<SubagentSlot[]>

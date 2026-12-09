import {
  FREEBUFF_PROJECTS_MAX_LIVE_SUBAGENTS,
  FREEBUFF_PROJECTS_SUBAGENT_ID,
} from '@codebuff/common/constants/free-agents'
import { MAX_SPAWN_AGENTS_PER_CALL } from '@codebuff/common/tools/params/tool/spawn-agents'

import { base3ProviderOptions } from './base3'
import { publisher } from './constants'

import type { SecretAgentDefinition } from './types/secret-agent-definition'

/**
 * The subagent a Freebuff Projects account's threads may spawn (the
 * Projects allowlist only; the completions route refuses the id for anyone
 * else). Unlike fast mode's worker it is a full agent: it has the root's
 * coding tools, terminal included. It spawns nothing: it has no spawn
 * tool and names no agent, so a thread fans out only from its main agent,
 * which is the one place that sees every subagent's report. A hosted chat
 * also enforces that in the runtime (the run's `rootOnlySpawning`).
 *
 * It runs the root's model with `inheritParentSystemPrompt` and
 * `includeMessageHistory`, like the fast-mode worker (agents/base3-fast.ts):
 * the request is the root's prefix plus the assignment, a prompt-cache hit on
 * a prefix-cached provider, and the session gate accepts it because the model
 * is the session's own. The inherited prompt was written for the root, so
 * the instructions below say which parts of it are not the subagent's.
 *
 * At most FREEBUFF_PROJECTS_MAX_LIVE_SUBAGENTS run at once under one root
 * (the agent runtime's spawn_agents handler), and every spawn_agents call is
 * held to MAX_SPAWN_AGENTS_PER_CALL. Every agent also has its step budget.
 */
export function createProjectsSubagent(options: {
  model: SecretAgentDefinition['model']
  /** The tools the subagent may run: the root's own, minus any that address
   *  the human. Never a spawn tool: one passed here is dropped. */
  toolNames: readonly string[]
}): SecretAgentDefinition {
  return {
    id: FREEBUFF_PROJECTS_SUBAGENT_ID,
    publisher,
    model: options.model,
    providerOptions: base3ProviderOptions(options.model),
    displayName: 'Buffy Subagent',
    // The one place the root reads how to use it: the agents list and this
    // agent's tool both show it.
    spawnerPrompt:
      `A full coding agent in this workspace for one independent part of the task: it reads, edits, runs commands and tests, in parallel with other agents. It sees this whole conversation and has your system prompt, so brief it: say what it owns. It cannot spawn agents. At most ${MAX_SPAWN_AGENTS_PER_CALL} per call and ${FREEBUFF_PROJECTS_MAX_LIVE_SUBAGENTS} running at once. Do small or linked work yourself. Give each a one- or two-word name. Never give two agents the same file. Read all reports before you say the work is done. Its last message is its report.`,
    inputSchema: {
      prompt: {
        type: 'string',
        description:
          'The assignment: what this subagent owns (files, area, question), what it must not touch because a sibling owns it, and what to report back. Brief: it already has the context above.',
      },
    },
    outputMode: 'last_message',
    includeMessageHistory: true,
    inheritParentSystemPrompt: true,
    windowedFileReads: true,
    toolNames: options.toolNames.filter(
      (name) => name !== 'spawn_agents' && name !== 'spawn_agent_inline',
    ) as SecretAgentDefinition['toolNames'],
    spawnableAgents: [],
    instructionsPrompt: `You are a SUBAGENT spawned by the agent whose conversation appears above, possibly one of several running in parallel. The plan to spawn you has already happened: you are that spawn.

- Do your assignment and only that. Stay inside what it says you own; if the work needs a change a sibling owns, leave it and say so in your report.
- Do not re-explore what the conversation above already established.
- The system prompt above was written for the main agent. Anything in it about spawning subagents or the researcher-web agent does not apply to you: you cannot start subagents, only the main agent can. If your piece needs more hands, say which parts in your report.
- Do web lookups yourself with web_search and read_url when you have them.
- Verify what you changed when the assignment calls for it. Never commit, push or open a PR unless the assignment says to.
- Your last message is your report: what you did, every file you changed, and anything left undone or worth checking, in a few sentences.`,
  }
}

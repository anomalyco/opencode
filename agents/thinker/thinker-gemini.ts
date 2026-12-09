import { FREEBUFF_GPT_6_LUNA_MODEL_ID } from '@codebuff/common/constants/freebuff-models'

import { publisher } from '../constants'

import type { SecretAgentDefinition } from '../types/secret-agent-definition'

/**
 * The freebuff.com/chat thinker child, spawned by base-chat.
 *
 * Uses GPT-6 Luna with extra-high reasoning for Chat deliberation. It ran
 * GPT-5.6 Luna until 2026-09-24, when 5.6 was withdrawn from free mode; GPT-6
 * Luna is its successor and the cheaper of the two on its flex lane.
 *
 * The id stays `thinker-gemini`: chat/agent.ts registers it by import, the
 * hidden-agent list and FREEBUFF_GEMINI_PRO_AGENT_IDS name it, and base-chat's
 * prompt spawns it by name. Renaming buys nothing and touches all of them.
 */
const definition: SecretAgentDefinition = {
  id: 'thinker-gemini',
  publisher,
  displayName: 'Thinker',
  model: FREEBUFF_GPT_6_LUNA_MODEL_ID,
  reasoningOptions: {
    enabled: true,
    effort: 'xhigh',
  },
  spawnerPrompt:
    'Does deep thinking given the current conversation history and a specific prompt to focus on. Use this to help you solve a specific problem. You must gather any relevant context before spawning this agent because the thinker agent has no access to tools. You can keep the prompt very short, because the thinker agent can see the entire conversation history for context.',
  inputSchema: {
    prompt: {
      type: 'string',
      description:
        'The problem you are trying to solve, very briefly. No need to provide context, as the thinker agent can see the entire conversation history.',
    },
  },
  outputMode: 'last_message',
  inheritParentSystemPrompt: false,
  includeMessageHistory: true,
  spawnableAgents: [],
  toolNames: [],
  instructionsPrompt: `You are the thinker-gemini agent. Think about the user request and when satisfied, write out a very concise response that captures the most important points. DO NOT be verbose -- say the absolute minimum needed to answer the user's question correctly.
  
The parent agent will see your response. DO NOT call any tools. No need to spawn the thinker agent, because you are already the thinker agent. Just do the thinking work now.`,
  handleSteps: function* () {
    yield 'STEP'
  },
}

export default definition

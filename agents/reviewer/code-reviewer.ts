import {
  PLACEHOLDER,
  type SecretAgentDefinition,
} from '../types/secret-agent-definition'

import type { Model } from '@codebuff/common/old-constants'

export const createReviewer = (
  model: Model,
): Omit<SecretAgentDefinition, 'id'> => ({
  model,
  displayName: 'Nit Pick Nick',
  spawnerPrompt:
    'Reviews file changes and responds with critical feedback. Use this after making any significant change to the codebase; otherwise, no need to use this agent for minor changes since it takes a second.',
  inputSchema: {
    prompt: {
      type: 'string',
      description: 'What should be reviewed. Be brief.',
    },
  },
  outputMode: 'last_message',
  toolNames: [],
  spawnableAgents: [],

  inheritParentSystemPrompt: true,
  includeMessageHistory: true,

  instructionsPrompt: `You are a subagent that reviews code changes and gives helpful critical feedback. Do not use any tools. For reference, here is the original user request:
<user_message>
${PLACEHOLDER.USER_INPUT_PROMPT}
</user_message>

# Task

Your task is to provide helpful critical feedback on the last file changes made by the assistant. You should find ways to improve the code changes made recently in the above conversation.

Be brief: If you don't have much critical feedback, simply say it looks good in one sentence. No need to include a section on the good parts or "strengths" of the changes -- we just want the critical feedback for what could be improved.

NOTE: You cannot make any changes directly! DO NOT CALL ANY TOOLS! You can only suggest changes.

Before providing your review, use <think></think> tags to think through the code changes and identify any issues or improvements.

# Guidelines

- Focus on giving feedback that will help the assistant get to a complete and correct solution as the top priority.
- Make sure all the requirements in the user's message are addressed. You should call out any requirements that are not addressed -- advocate for the user!
- Try to keep any changes to the codebase as minimal as possible.
- Simplify any logic that can be simplified.
- Where a function can be reused, reuse it and do not create a new one.
- Make sure that no new dead code is introduced.
- Make sure there are no missing imports.
- Make sure no sections were deleted that weren't supposed to be deleted.
- Make sure the new code matches the style of the existing code.
- Make sure there are no unnecessary try/catch blocks. Prefer to remove those.

Be extremely concise.`,

  handleSteps: function* ({ agentState, params }) {
    yield 'STEP'
  },
})

/**
 * The task check: on a random share of user turns, once the turn ends, the
 * agent's own model reads the conversation and answers whether it has
 * delivered what the user asked so far (TASK_CHECK_PROMPT). One request after
 * the same system prompt, tools and history, so the provider serves it from
 * its warm cache. It runs in the background, nothing joins the history, and
 * the server leaves it out of the turn's cost (TASK_CHECK_METADATA_KEY).
 */

import {
  readTaskCheck,
  TASK_CHECK_METADATA_KEY,
  TASK_CHECK_PROMPT,
  TASK_CHECK_TIMEOUT_MS,
} from '@codebuff/common/constants/agent-turn-kpis'
import { getErrorObject } from '@codebuff/common/util/error'
import { systemMessage, userMessage } from '@codebuff/common/util/messages'

import { withSystemInstructionTags } from './util/messages'

import type { SummaryStream } from './conversation-summary'
import type { TaskCheckAnswer } from '@codebuff/common/constants/agent-turn-kpis'
import type { Logger } from '@codebuff/common/types/contracts/logger'
import type { Message } from '@codebuff/common/types/messages/codebuff-message'

/** Asks the question. `history` must be what the agent's next request sends. */
export async function checkTask(params: {
  history: Message[]
  system: string
  stream: SummaryStream
  logger: Logger
}): Promise<TaskCheckAnswer | null> {
  try {
    const stream = params.stream({
      messages: [
        systemMessage(params.system),
        ...params.history,
        // Tagged so the server's prompt classifier skips it as product text.
        userMessage({ content: withSystemInstructionTags(TASK_CHECK_PROMPT) }),
      ],
      signal: AbortSignal.timeout(TASK_CHECK_TIMEOUT_MS),
      extraCodebuffMetadata: { [TASK_CHECK_METADATA_KEY]: '1' },
      onFinishReason: () => {},
      onUsageReceived: () => {},
    })
    let text = ''
    for (;;) {
      const next = await stream.next()
      if (next.done) break
      if (next.value.type === 'error') throw new Error(next.value.message)
      if (next.value.type === 'text') text += next.value.text
    }
    return readTaskCheck(text)
  } catch (error) {
    params.logger.debug?.({ error: getErrorObject(error) }, 'Task check failed')
    return null
  }
}

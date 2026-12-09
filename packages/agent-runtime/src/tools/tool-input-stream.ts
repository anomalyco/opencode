import { TOOL_CALL_WRITE_EVENT } from '@codebuff/common/util/axiom-only-log'

import { countTokens } from '../util/token-counter'

import type { Logger } from '@codebuff/common/types/contracts/logger'
import type { PrintModeToolInput } from '@codebuff/common/types/print-mode'

type OpenInput = {
  toolName: string
  text: string
  startedAt: number
}

/**
 * One model response's tool calls while their arguments are still being
 * written. Forwards each argument delta for clients to paint, ends each call
 * exactly once (finished, or the response stopped first), and logs
 * `tool_call_write` for a call that followed text. Display and measurement
 * only: nothing here runs a tool or reads the partial arguments as input.
 */
export function createToolInputStream(params: {
  emit: (event: PrintModeToolInput) => Promise<void> | void
  logger: Logger
  model: string
  agentTemplateId: string
  agentId: string
  parentAgentId: string | undefined
  now?: () => number
}) {
  const { emit, logger, model, agentTemplateId, agentId, parentAgentId } =
    params
  const now = params.now ?? Date.now
  const open = new Map<string, OpenInput>()
  let lastTextAt: number | undefined

  const end = (inputId: string, input: OpenInput) => {
    open.delete(inputId)
    return emit({
      type: 'tool_input',
      inputId,
      toolName: input.toolName,
      delta: '',
      done: true,
      agentId,
      parentAgentId,
    })
  }

  return {
    text() {
      lastTextAt = now()
    },

    async delta(chunk: { id: string; toolName: string; delta: string }) {
      let input = open.get(chunk.id)
      if (!input) {
        input = { toolName: chunk.toolName, text: '', startedAt: now() }
        open.set(chunk.id, input)
      }
      input.text += chunk.delta
      await emit({
        type: 'tool_input',
        inputId: chunk.id,
        toolName: input.toolName,
        delta: chunk.delta,
        agentId,
        parentAgentId,
      })
    },

    /** The provider finished the call; the runtime runs it next. */
    async finished(call: { toolCallId: string; toolName: string; input: unknown }) {
      const at = now()
      const input = open.get(call.toolCallId)
      if (lastTextAt !== undefined) {
        const args =
          input?.text ??
          (typeof call.input === 'string'
            ? call.input
            : JSON.stringify(call.input ?? {}))
        logger.info(
          {
            axiomEvent: TOOL_CALL_WRITE_EVENT,
            model,
            agent_id: agentTemplateId,
            tool_name: call.toolName,
            gap_ms: at - lastTextAt,
            ...(input ? { write_ms: at - input.startedAt } : {}),
            arg_chars: args.length,
            arg_tokens: countTokens(args),
            streamed: Boolean(input?.text),
          },
          'Tool call finished after text',
        )
        lastTextAt = undefined
      }
      if (input) await end(call.toolCallId, input)
    },

    /** The response is over: no open call will finish now. */
    async endAll() {
      for (const [inputId, input] of [...open]) await end(inputId, input)
    },
  }
}

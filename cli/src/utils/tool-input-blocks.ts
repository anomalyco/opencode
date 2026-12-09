import {
  appendToolToAgentBlock,
  closeNativeReasoningBlock,
  removeToolInputPreviews,
} from './block-operations'

import type { ContentBlock, ToolInputContentBlock } from '../types/chat'
import type { PrintModeToolInput } from '@codebuff/common/types/print-mode'

const growPreview = (
  blocks: ContentBlock[],
  inputId: string,
  delta: string,
): ContentBlock[] => {
  let changed = false
  const next = blocks.map((block) => {
    if (block.type === 'tool-input' && block.inputId === inputId) {
      changed = true
      return { ...block, text: block.text + delta }
    }
    if (block.type === 'agent' && block.blocks) {
      const inner = growPreview(block.blocks, inputId, delta)
      if (inner !== block.blocks) {
        changed = true
        return { ...block, blocks: inner }
      }
    }
    return block
  })
  return changed ? next : blocks
}

/**
 * Apply one `tool_input` event: start or grow the call's preview block, or
 * drop it once the call is finished. The finished call's own `tool_call`
 * event adds the real card.
 */
export const applyToolInput = (
  blocks: ContentBlock[],
  event: PrintModeToolInput,
): ContentBlock[] => {
  if (event.done) return removeToolInputPreviews(blocks, event.inputId)
  const grown = growPreview(blocks, event.inputId, event.delta)
  if (grown !== blocks) return grown
  const preview: ToolInputContentBlock = {
    type: 'tool-input',
    inputId: event.inputId,
    toolName: event.toolName,
    text: event.delta,
    agentId: event.agentId,
  }
  if (event.parentAgentId && event.agentId) {
    const nested = appendToolToAgentBlock(blocks, event.agentId, preview)
    if (nested !== blocks) return nested
  }
  return [...closeNativeReasoningBlock(blocks), preview]
}

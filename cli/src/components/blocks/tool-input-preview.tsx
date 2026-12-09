import { formatPartialToolInput } from '@codebuff/common/util/partial-tool-input'
import { sanitizeTerminalOutput } from '@codebuff/common/util/terminal-safe-text'
import { memo } from 'react'

import { getToolDisplayInfo } from '../../utils/codebuff-client'
import { ToolCallItem } from '../tools/tool-call-item'

/** How much of the arguments being written stays on screen: the newest lines. */
const PREVIEW_LINES = 6

interface ToolInputPreviewProps {
  toolName: string
  text: string
}

/** A tool call the model is still writing: its name and the tail of its
 *  arguments so far, until the finished call's card replaces it. */
export const ToolInputPreview = memo(
  ({ toolName, text }: ToolInputPreviewProps) => {
    const tail = sanitizeTerminalOutput(formatPartialToolInput(text))
      .split('\n')
      .slice(-PREVIEW_LINES)
      .join('\n')
    return (
      <ToolCallItem
        name={getToolDisplayInfo(toolName).name}
        content={null}
        isCollapsed
        isStreaming
        streamingLabel=" writing"
        streamingPreview={tail}
        finishedPreview=""
      />
    )
  },
)

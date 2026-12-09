import type { MessageUpdater } from './message-updater'
import type {
  EventHandlerState,
  SetStreamingAgentsFn,
  SetStreamStatusFn,
} from './sdk-event-handlers'
import type { StreamController } from '../hooks/stream-state'
import type { Logger } from '@codebuff/common/types/contracts/logger'
import type { MutableRefObject } from 'react'

export type CreateEventHandlerStateParams = {
  isActive?: () => boolean
  streamRefs: StreamController
  setStreamingAgents: SetStreamingAgentsFn
  setStreamStatus: SetStreamStatusFn
  aiMessageId: string
  updater: MessageUpdater
  hasReceivedContentRef: MutableRefObject<boolean>
  addActiveSubagent: (id: string) => void
  removeActiveSubagent: (id: string) => void
  logger: Logger
  setIsRetrying: (retrying: boolean) => void
  onTotalCost?: (cost: number) => void
}

export const createEventHandlerState = (
  params: CreateEventHandlerStateParams,
): EventHandlerState => {
  const {
    isActive,
    streamRefs,
    setStreamingAgents,
    setStreamStatus,
    aiMessageId,
    updater,
    hasReceivedContentRef,
    addActiveSubagent,
    removeActiveSubagent,
    logger,
    setIsRetrying,
    onTotalCost,
  } = params

  return {
    isActive,
    streaming: {
      streamRefs,
      setStreamingAgents,
      setStreamStatus,
    },
    message: {
      aiMessageId,
      updater,
      hasReceivedContentRef,
    },
    subagents: {
      addActiveSubagent,
      removeActiveSubagent,
    },
    logger,
    setIsRetrying,
    onTotalCost,
  }
}

import { FREEBUFF_PROVIDER_USAGE_MESSAGE } from '@codebuff/common/constants/freebuff-errors'
import { getErrorObject } from '@codebuff/common/util/error'

import {
  markFreebuffSessionCountryBlocked,
  markFreebuffSessionEnded,
  markFreebuffSessionSuperseded,
  refreshFreebuffSession,
} from '../use-freebuff-session'
import { noteAdTurnFailure } from '../../ads/ad-signals'
import { getProjectRoot } from '../../project-files'
import { useChatStore } from '../../state/chat-store'
import { processBashContext } from '../../utils/bash-context-processor'
import { markRunningAgentsAsCancelled } from '../../utils/block-operations'
import {
  getCountryBlockFromFreeModeError,
  getFreeModeUnavailableErrorMessage,
  getFreebuffGateErrorKind,
  getFreebuffRateLimitErrorMessage,
  getFreebuffSupersededReason,
  getWakeFailureMessage,
  isFreebuffProviderUsageError,
  isFreeModeUnavailableError,
  FREEBUFF_MODEL_UNAVAILABLE_MESSAGE,
  FREEBUFF_REFUNDED_START_HINT,
  WAKE_SESSION_ENDED_MESSAGE,
  WAKE_TURN_FAILED_MESSAGE,
} from '../../utils/error-handling'
import { formatElapsedTime } from '../../utils/format-elapsed-time'
import { processImagesForMessage } from '../../utils/image-processor'
import { logger } from '../../utils/logger'
import { appendInterruptionNotice } from '../../utils/message-block-helpers'
import { getUserMessage } from '../../utils/message-history'
import {
  createBatchedMessageUpdater,
  type BatchedMessageUpdater,
} from '../../utils/message-updater'
import { yieldToEventLoop } from '../../utils/yield-to-event-loop'

import type {
  PendingAttachment,
  PendingFileAttachment,
  PendingImageAttachment,
  PendingTextAttachment,
} from '../../types/store'
import type { ChatMessage } from '../../types/chat'
import type { FreebuffGateErrorKind } from '../../utils/error-handling'
import type { SendMessageTimerController } from '../../utils/send-message-timer'
import type { StreamController } from '../stream-state'
import type { StreamStatus } from '../use-message-queue'
import type { MessageContent, RunState } from '@codebuff/sdk'
import type { MutableRefObject, SetStateAction } from 'react'

/** Resets queue state on early return (before streaming starts). */
export type ResetEarlyReturnStateParams = {
  setCanProcessQueue: (can: boolean) => void
  updateChainInProgress: (value: boolean) => void
  isProcessingQueueRef?: MutableRefObject<boolean>
  isQueuePausedRef?: MutableRefObject<boolean>
}

export const resetEarlyReturnState = (
  params: ResetEarlyReturnStateParams,
): void => {
  const {
    setCanProcessQueue,
    updateChainInProgress,
    isProcessingQueueRef,
    isQueuePausedRef,
  } = params

  updateChainInProgress(false)
  setCanProcessQueue(!isQueuePausedRef?.current)
  if (isProcessingQueueRef) {
    isProcessingQueueRef.current = false
  }
}

/** Resets queue state after streaming completes, aborts, or errors. */
export type FinalizeQueueStateParams = {
  setStreamStatus: (status: StreamStatus) => void
  setCanProcessQueue: (can: boolean) => void
  updateChainInProgress: (value: boolean) => void
  isProcessingQueueRef?: MutableRefObject<boolean>
  isQueuePausedRef?: MutableRefObject<boolean>
  resumeQueue?: () => void
}

export const finalizeQueueState = (params: FinalizeQueueStateParams): void => {
  const {
    setStreamStatus,
    setCanProcessQueue,
    updateChainInProgress,
    isProcessingQueueRef,
    isQueuePausedRef,
    resumeQueue,
  } = params

  setStreamStatus('idle')
  // Release lock here as part of normal completion flow.
  // Also released in finally block and .catch() as safety nets (idempotent).
  if (isProcessingQueueRef) {
    isProcessingQueueRef.current = false
  }
  if (resumeQueue) {
    resumeQueue()
  } else {
    setCanProcessQueue(!isQueuePausedRef?.current)
  }
  updateChainInProgress(false)
}

const DEFAULT_RUN_OUTPUT_ERROR_MESSAGE = 'No output from agent run'

export type PrepareUserMessageDeps = {
  setMessages: (update: SetStateAction<ChatMessage[]>) => void
  scrollToLatest: () => void
}

export const prepareUserMessage = async (params: {
  content: string
  postUserMessage?: (prev: ChatMessage[]) => ChatMessage[]
  attachments?: PendingAttachment[]
  signal?: AbortSignal
  deps: PrepareUserMessageDeps
}): Promise<{
  userMessageId: string
  messageContent: MessageContent[] | undefined
  bashContextForPrompt: string
  finalContent: string
}> => {
  const { content, postUserMessage, attachments, signal, deps } = params
  const { setMessages, scrollToLatest } = deps

  const { pendingBashMessages, clearPendingBashMessages } =
    useChatStore.getState()
  const { bashMessages, bashContextForPrompt } =
    processBashContext(pendingBashMessages)

  if (bashMessages.length > 0) {
    setMessages((prev) => [...prev, ...bashMessages])
  }
  clearPendingBashMessages()

  // Split attachments by kind
  const allAttachments =
    attachments ?? useChatStore.getState().pendingAttachments
  if (!attachments && allAttachments.length > 0) {
    useChatStore.getState().clearPendingAttachments()
  }

  const pendingImages = allAttachments.filter(
    (a): a is PendingImageAttachment => a.kind === 'image',
  )
  const pendingTextAttachments = allAttachments.filter(
    (a): a is PendingTextAttachment => a.kind === 'text',
  )

  const pendingFileAttachments = allAttachments.filter(
    (a): a is PendingFileAttachment => a.kind === 'file',
  )

  // Append text attachments to the content
  let finalContent = content
  if (pendingTextAttachments.length > 0) {
    const textAttachmentContent = pendingTextAttachments
      .map((att) => `[Pasted Text]\n${att.content}`)
      .join('\n\n')
    finalContent = content
      ? `${content}\n\n${textAttachmentContent}`
      : textAttachmentContent
  }

  // Append file/folder attachments to the content
  if (pendingFileAttachments.length > 0) {
    const fileAttachmentContent = pendingFileAttachments
      .filter((att) => att.status === 'ready')
      .map((att) =>
        att.isDirectory
          ? `[Directory: ${att.path}]\n${att.content}`
          : `[File: ${att.path}]\n${att.content}`,
      )
      .join('\n\n')
    if (fileAttachmentContent) {
      finalContent = finalContent
        ? `${finalContent}\n\n${fileAttachmentContent}`
        : fileAttachmentContent
    }
  }

  const { attachments: imageAttachments, messageContent } =
    await processImagesForMessage({
      content: finalContent,
      pendingImages,
      projectRoot: getProjectRoot(),
    })

  // A chat switch can happen while image processing is awaiting filesystem
  // work. Do not append the old prompt after the destination chat has reset.
  if (signal?.aborted) {
    throw new Error('Message preparation aborted')
  }

  // Convert pending text attachments to stored text attachments for display
  const textAttachmentsForMessage = pendingTextAttachments.map((att) => ({
    id: att.id,
    content: att.content,
    preview: att.preview,
    charCount: att.charCount,
  }))

  // Convert pending file attachments to stored file attachments for display
  const fileAttachmentsForMessage = pendingFileAttachments
    .filter((att) => att.status === 'ready')
    .map((att) => ({
      path: att.path,
      filename: att.filename,
      isDirectory: att.isDirectory,
      note: att.note,
    }))

  // Pass original content (not finalContent) for display, but finalContent goes to agent
  const userMessage = getUserMessage(
    content,
    imageAttachments,
    textAttachmentsForMessage,
    fileAttachmentsForMessage,
  )
  const userMessageId = userMessage.id
  if (imageAttachments.length > 0) {
    userMessage.attachments = imageAttachments
  }

  setMessages((prev) => {
    let next = [...prev, userMessage]
    if (postUserMessage) {
      next = postUserMessage(next)
    }
    // Keep the full transcript: this array is what saveChatState persists to
    // chat-messages.json, so trimming here would permanently lose history.
    // Rendering stays cheap because useChatMessages paginates what's shown.
    return next
  })

  await yieldToEventLoop()
  setTimeout(() => scrollToLatest(), 0)

  return {
    userMessageId,
    messageContent,
    bashContextForPrompt,
    finalContent,
  }
}

export const setupStreamingContext = (params: {
  aiMessageId: string
  timerController: SendMessageTimerController
  setMessages: (updater: (messages: ChatMessage[]) => ChatMessage[]) => void
  streamRefs: StreamController
  abortController?: AbortController
  setStreamStatus: (status: StreamStatus) => void
  setCanProcessQueue: (can: boolean) => void
  isQueuePausedRef?: MutableRefObject<boolean>
  isProcessingQueueRef?: MutableRefObject<boolean>
  updateChainInProgress: (value: boolean) => void
  setIsRetrying: (value: boolean) => void
  setStreamingAgents: (updater: (prev: Set<string>) => Set<string>) => void
}) => {
  const {
    timerController,
    setMessages,
    streamRefs,
    setStreamStatus,
    setCanProcessQueue,
    isQueuePausedRef,
    isProcessingQueueRef,
    updateChainInProgress,
    setIsRetrying,
    setStreamingAgents,
  } = params
  const { aiMessageId } = params

  streamRefs.reset()
  timerController.start(aiMessageId)
  const updater = createBatchedMessageUpdater(aiMessageId, setMessages)
  // Clear any previous UI-only error on this message when starting a new run
  updater.clearUserError()
  const hasReceivedContentRef = { current: false }
  const abortController = params.abortController ?? new AbortController()

  abortController.signal.addEventListener('abort', () => {
    // Abort means the user stopped streaming; update UI with an interruption notice.
    // Release the chain lock immediately so new messages can be sent directly instead
    // of being queued.
    streamRefs.setters.setWasAbortedByUser(true)
    setIsRetrying(false)
    timerController.stop('aborted')

    // Update stream status so the UI reflects cancellation visually
    setStreamStatus('idle')

    // Clear streaming agents so cancelled status displays correctly in UI
    setStreamingAgents(() => new Set())

    // Release chain lock and queue state so new messages are sent directly
    updateChainInProgress(false)
    setCanProcessQueue(!isQueuePausedRef?.current)
    if (isProcessingQueueRef) {
      isProcessingQueueRef.current = false
    }

    updater.updateAiMessageBlocks((blocks) => {
      const cancelledBlocks = markRunningAgentsAsCancelled(blocks)
      return appendInterruptionNotice(cancelledBlocks)
    })
    updater.markComplete()
  })

  return { updater, hasReceivedContentRef, abortController }
}

export const handleRunCompletion = (params: {
  runState: RunState
  actualCredits: number | undefined
  timerController: SendMessageTimerController
  updater: BatchedMessageUpdater
  aiMessageId: string
  wasAbortedByUser: boolean
  /** Immutable inference source captured when this run started. */
  isByokRun?: boolean
  /** Whether the run streamed any content before finishing. A freebuff gate
   *  rejection with no content means the prompt was consumed unprocessed —
   *  surfaced as an inline error instead of silently looking sent. */
  hasReceivedContent?: boolean
  /** An event turn: its errors never ask the user to resend anything. */
  isWake?: boolean
  setStreamStatus: (status: StreamStatus) => void
  setCanProcessQueue: (can: boolean) => void
  updateChainInProgress: (value: boolean) => void
  resumeQueue?: () => void
  isProcessingQueueRef?: MutableRefObject<boolean>
  isQueuePausedRef?: MutableRefObject<boolean>
}) => {
  const {
    runState,
    actualCredits,
    timerController,
    updater,
    wasAbortedByUser,
    isByokRun = false,
    setStreamStatus,
    setCanProcessQueue,
    updateChainInProgress,
    resumeQueue,
    isProcessingQueueRef,
    isQueuePausedRef,
  } = params

  // If user aborted, the abort handler already handled UI updates and released the
  // chain lock. Don't finalize queue state again to avoid interfering with any new
  // run that may have started after the abort. Uses per-run abort signal (not shared
  // streamRefs) so a newer run's reset() can't clear this flag.
  if (wasAbortedByUser) {
    return
  }

  const output = runState.output
  const finalizeAfterError = () => {
    finalizeQueueState({
      setStreamStatus,
      setCanProcessQueue,
      updateChainInProgress,
      isProcessingQueueRef,
      isQueuePausedRef,
    })
    timerController.stop('error')
  }

  if (!output) {
    if (!wasAbortedByUser) {
      updater.setError(DEFAULT_RUN_OUTPUT_ERROR_MESSAGE)
      finalizeAfterError()
    }
    return
  }

  if (output.type === 'error') {
    // COD-757: the failure's class and time only, never its text.
    noteAdTurnFailure(output.message)
    if (!isByokRun && isFreebuffProviderUsageError(output)) {
      updater.setError(FREEBUFF_PROVIDER_USAGE_MESSAGE)
      finalizeAfterError()
      return
    }

    if (!isByokRun && isFreeModeUnavailableError(output)) {
      updater.setError(getFreeModeUnavailableErrorMessage(output))
      markFreebuffSessionCountryBlocked(
        getCountryBlockFromFreeModeError(output) ?? {
          countryCode: 'UNKNOWN',
        },
      )
      finalizeAfterError()
      return
    }

    const gateKind = getFreebuffGateErrorKind(output)
    if (!isByokRun && gateKind) {
      handleFreebuffGateError(gateKind, updater, {
        messageWasDropped: params.hasReceivedContent === false,
        isWake: params.isWake,
        serverMessage: output.message,
      })
      finalizeAfterError()
      return
    }

    const freebuffRateLimitMessage = !isByokRun
      ? getFreebuffRateLimitErrorMessage(output)
      : null
    if (freebuffRateLimitMessage && !params.isWake) {
      updater.setError(freebuffRateLimitMessage)
      finalizeAfterError()
      return
    }

    if (params.isWake) {
      logger.warn({ output }, 'Background wake turn failed')
      updater.setError(getWakeFailureMessage(output))
      finalizeAfterError()
      return
    }

    // Pass the raw error message to setError (displayed in UserErrorBanner without additional wrapper formatting)
    updater.setError(output.message ?? DEFAULT_RUN_OUTPUT_ERROR_MESSAGE)

    finalizeAfterError()
    return
  }

  finalizeQueueState({
    setStreamStatus,
    setCanProcessQueue,
    updateChainInProgress,
    isProcessingQueueRef,
    isQueuePausedRef,
    resumeQueue,
  })
  const timerResult = timerController.stop('success')

  const elapsedMs = timerResult?.elapsedMs ?? 0
  const elapsedSeconds = Math.floor(elapsedMs / 1000)
  let completionTime: string | undefined
  if (elapsedSeconds > 0) {
    completionTime = formatElapsedTime(elapsedSeconds)
  }

  updater.markComplete({
    ...(completionTime && { completionTime }),
    ...(actualCredits !== undefined && { credits: actualCredits }),
  })
}

export const handleRunError = (params: {
  error: unknown
  timerController: SendMessageTimerController
  updater: BatchedMessageUpdater
  setIsRetrying: (value: boolean) => void
  setStreamStatus: (status: StreamStatus) => void
  setCanProcessQueue: (can: boolean) => void
  updateChainInProgress: (value: boolean) => void
  isProcessingQueueRef?: MutableRefObject<boolean>
  isQueuePausedRef?: MutableRefObject<boolean>
  /** See handleRunCompletion — flags an unprocessed prompt on gate errors. */
  hasReceivedContent?: boolean
  /** Immutable inference source captured when this run started. */
  isByokRun?: boolean
  /** See handleRunCompletion. */
  isWake?: boolean
}) => {
  const {
    error,
    timerController,
    updater,
    setIsRetrying,
    setStreamStatus,
    setCanProcessQueue,
    updateChainInProgress,
    isProcessingQueueRef,
    isQueuePausedRef,
    hasReceivedContent,
    isByokRun = false,
  } = params

  const errorInfo = getErrorObject(error, { includeRawError: true })

  logger.error({ error: errorInfo }, 'SDK client.run() failed')
  // COD-757: the failure's class and time only, never its text.
  noteAdTurnFailure(
    typeof errorInfo?.message === 'string' ? errorInfo.message : undefined,
  )
  setIsRetrying(false)
  finalizeQueueState({
    setStreamStatus,
    setCanProcessQueue,
    updateChainInProgress,
    isProcessingQueueRef,
    isQueuePausedRef,
  })
  timerController.stop('error')

  if (!isByokRun && isFreebuffProviderUsageError(error)) {
    updater.setError(FREEBUFF_PROVIDER_USAGE_MESSAGE)
    return
  }

  if (!isByokRun && isFreeModeUnavailableError(error)) {
    updater.setError(getFreeModeUnavailableErrorMessage(error))
    markFreebuffSessionCountryBlocked(
      getCountryBlockFromFreeModeError(error) ?? {
        countryCode: 'UNKNOWN',
      },
    )
    return
  }

  const gateKind = getFreebuffGateErrorKind(error)
  if (!isByokRun && gateKind) {
    handleFreebuffGateError(gateKind, updater, {
      messageWasDropped: hasReceivedContent === false,
      isWake: params.isWake,
      serverMessage: errorInfo.message,
    })
    return
  }

  if (params.isWake) {
    updater.setError(getWakeFailureMessage(error))
    return
  }

  const freebuffRateLimitMessage = !isByokRun
    ? getFreebuffRateLimitErrorMessage(error)
    : null
  if (freebuffRateLimitMessage) {
    updater.setError(freebuffRateLimitMessage)
    return
  }

  // Use setError for all errors so they display in UserErrorBanner consistently
  const errorMessage = errorInfo.message || 'An unexpected error occurred'
  updater.setError(errorMessage)
}

/**
 * Surface + recover from a session gate rejection. The server rejected
 * the request because our session is no longer valid; update local state so
 * the UI reflects reality and we stop sending requests until we re-admit.
 */
function handleFreebuffGateError(
  kind: FreebuffGateErrorKind,
  updater: BatchedMessageUpdater,
  opts: {
    messageWasDropped?: boolean
    serverMessage?: string
    isWake?: boolean
  } = {},
) {
  switch (kind) {
    case 'session_expired':
    case 'waiting_room_required':
    case 'session_model_mismatch':
      // Our seat is gone mid-chat. Finalize the AI message so its streaming
      // indicator stops — otherwise `isComplete` stays false and the message
      // keeps rendering a blinking cursor forever, making the user think the
      // agent is still working. Also disposes the batched-updater flush
      // interval.
      updater.markComplete()
      // Always say why the turn stopped. Chat-first Freebuff has no
      // session-ended banner, so a run that got partway (say, right after the
      // user answered an ask_user question) otherwise just stops, and the
      // next send's admission prompt reads as the CLI refusing it. A prompt
      // rejected before producing anything is not re-queued, so say that too.
      updater.setError(
        opts.isWake
          ? WAKE_SESSION_ENDED_MESSAGE
          : opts.messageWasDropped
          ? 'Your free session ended before this message was processed. Send it again after starting a new session.'
          : 'Your free session ended, so the agent stopped here. Send a message to start a new session and continue.',
      )
      // Flip to `ended` instead of auto re-queuing: in-flight agent work can
      // finish under the server-side grace period, and the next send admits a
      // new session (use-freebuff-chat-admission.ts).
      markFreebuffSessionEnded()
      return
    case 'waiting_room_queued':
      // Legacy error code: sessions are admitted immediately now, so this is
      // only reachable in a transient race with a concurrent session request.
      updater.setError(
        opts.isWake
          ? WAKE_TURN_FAILED_MESSAGE
          : 'Your free session is still being set up. Try again in a moment.',
      )
      // Re-sync without resetting chat — this is a "we'll wait", not a
      // "let's start fresh".
      refreshFreebuffSession().catch(() => {})
      return
    case 'session_superseded': {
      const reason = getFreebuffSupersededReason(opts.serverMessage)
      if (reason !== 'taken_over') {
        // A refunded start or an already-closed hour, not another instance:
        // nothing is fighting us for the seat, and restarting Freebuff would
        // not help. Say what the server said and end the session, so the next
        // send admits a new one (possibly on another model). Both readings
        // come from the message, so it is never empty here.
        updater.markComplete()
        const serverMessage = (opts.serverMessage ?? '').trim()
        updater.setError(
          opts.isWake
            ? WAKE_SESSION_ENDED_MESSAGE
            : reason === 'refunded_start'
            ? `${serverMessage} ${FREEBUFF_REFUNDED_START_HINT}`
            : serverMessage,
        )
        markFreebuffSessionEnded()
        return
      }
      updater.setError(
        'This Freebuff session was released or taken over by another instance. Restart Freebuff to start another session.',
      )
      // Terminal state: stop polling and flip UI to a "please restart" screen
      // so we don't silently fight the other instance for the seat.
      markFreebuffSessionSuperseded()
      return
    }
    case 'model_unavailable':
      // The model was withdrawn from free mode. Terminal for this request
      // only: the session survives (`endsTheSession: false`), so neither end it
      // nor re-admit — that is the re-admission loop the code exists to avoid.
      // The server's message names the replacement model.
      updater.setError(
        opts.isWake
          ? WAKE_TURN_FAILED_MESSAGE
          : opts.serverMessage?.trim() || FREEBUFF_MODEL_UNAVAILABLE_MESSAGE,
      )
      return
    default: {
      // A new gate code must get its own case, never a silent no-op.
      const unhandled: never = kind
      updater.setError(
        opts.isWake
          ? WAKE_TURN_FAILED_MESSAGE
          : opts.serverMessage?.trim() ||
          'Freebuff could not run this turn on your free session.',
      )
      logger.warn({ kind: unhandled }, 'Unhandled freebuff gate error kind')
      return
    }
  }
}

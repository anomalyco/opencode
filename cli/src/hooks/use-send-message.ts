import {
  freebuffBackgroundWakes,
  freebuffChatNeedsAdmission,
  requestFreebuffChatAdmission,
} from '../state/freebuff-chat-store'
import {
  compactOutcome,
  isCloudCompactPrompt,
} from '@codebuff/common/desktop-cloud/compact'
import { capturePendingAttachments } from '../utils/pending-attachments'
import { getSystemMessage } from '../utils/message-history'
import { randomUUID } from 'node:crypto'

import { useCallback, useEffect, useRef } from 'react'

import { setCurrentChatId } from '../project-files'
import { createStreamController } from './stream-state'
import { useChatStore } from '../state/chat-store'
import { getFreebuffInstanceId } from './use-freebuff-session'
import {
  getSelectedFreebuffReasoningEffort,
  getSelectedFreebuffModel,
} from '../state/freebuff-model-store'
import { getCodebuffClient } from '../utils/codebuff-client'
import {
  byokLoadFailureMessage,
  isByokSetupOpen,
  resolveByokConnection,
  selectedByokConnection,
} from '../utils/byok'
import { AGENT_MODE_TO_COST_MODE } from '../utils/constants'
import {
  isPromptPolicyRefusal,
  WAKE_TURN_FAILED_MESSAGE,
} from '../utils/error-handling'
import { createEventHandlerState } from '../utils/create-event-handler-state'
import { captureCliFunnel, cliFunnelKey } from '../utils/cli-product-funnel'
import { createCliRunFunnel } from '../utils/cli-run-funnel'
import { createRunConfig } from '../utils/create-run-config'
import { getAgentIdForMode } from '../utils/freebuff-agent-selection'
import {
  clientDescriptorMetadata,
  freebuffSessionMetadata,
} from '../utils/freebuff-session-identity'
import { loadAgentDefinitions } from '../utils/local-agent-registry'
import { runWithFreebuffCatalogStaleRetry } from '../utils/freebuff-model-catalog'
import { logger } from '../utils/logger'
import {
  clearActiveRun,
  getChatEpoch,
  registerActiveRun,
} from '../utils/active-run'
import { seenExitsFor, trackRunKills } from '../utils/background-wake'
import { readChatTitle, titleChat } from '../utils/chat-title'
import {
  forgetQuickStatus,
  lastReplyText,
  quickStatusPrompt,
  requestQuickStatus,
} from '../utils/quick-status'
import {
  clearLiveChatStateProvider,
  loadMostRecentChatState,
  resolveCurrentChatDir,
  saveChatState,
  scheduleCheckpointSave,
  setLiveChatStateProvider,
  settleCheckpointSave,
} from '../utils/run-state-storage'
import {
  autoCollapsePreviousMessages,
  createAiMessageShell,
  createErrorMessage as createErrorChatMessage,
  generateAiMessageId,
  sanitizeRestoredMessages,
} from '../utils/send-message-helpers'
import { createSendMessageTimerController } from '../utils/send-message-timer'
import { takePendingSponsoredBrief } from '../utils/sponsored-brief'
import { withSponsoredModelEventTap } from '../utils/sponsored-run'
import {
  activateSteering,
  deactivateSteering,
  drainSteeringMessages as drainSteeringBuffer,
} from '../utils/steering-buffer'
import {
  handleRunCompletion,
  handleRunError,
  prepareUserMessage as prepareUserMessageHelper,
  resetEarlyReturnState,
  setupStreamingContext,
} from './helpers/send-message'
import { yieldToEventLoop } from '../utils/yield-to-event-loop'

import type { ElapsedTimeTracker } from './use-elapsed-time'
import type { StreamStatus } from './use-message-queue'
import type { BackgroundWake } from '../utils/background-wake'
import type { PendingAttachment } from '../types/store'
import type { ChatMessage } from '../types/chat'
import type {
  SendMessageFn,
  SponsoredSend,
} from '../types/contracts/send-message'
import type { SendMessageTimerEvent } from '../utils/send-message-timer'
import {
  STATE_SNAPSHOT_INTERRUPTION_MESSAGE,
  toUserInterruptedRunState,
  withCompactionSummary,
} from '@codebuff/sdk'

import type { MessageContent, RunState } from '@codebuff/sdk'


interface UseSendMessageOptions {
  inputRef: React.MutableRefObject<any>
  activeSubagentsRef: React.MutableRefObject<Set<string>>
  isChainInProgressRef: React.MutableRefObject<boolean>
  setStreamStatus: (status: StreamStatus) => void
  setCanProcessQueue: (can: boolean) => void
  onBeforeMessageSend: () => Promise<{
    success: boolean
    errors: Array<{ id: string; message: string }>
  }>
  mainAgentTimer: ElapsedTimeTracker
  scrollToLatest: () => void
  onTimerEvent?: (event: SendMessageTimerEvent) => void
  isQueuePausedRef?: React.MutableRefObject<boolean>
  isProcessingQueueRef?: React.MutableRefObject<boolean>
  resumeQueue?: () => void
  /** Put a message back at the head of the queue. Used by the freebuff
   *  run-start guard so a message that can't be sent (session fully over)
   *  is held for the next session instead of consumed. */
  requeueMessageAtFront?: (message: {
    content: string
    attachments: PendingAttachment[]
  }) => void
  /** Pause the queue. Used when requeueing an undelivered steering message
   *  after a user interrupt, so the held text doesn't auto-start a new turn
   *  the user just stopped. */
  pauseQueue?: () => void
  /** Drop queued copies of a message the server refused under the usage
   *  policy, which would each be refused again and count again. */
  dropQueuedCopies?: (content: string) => void
  /** A BACKGROUND command of this chat ended; Freebuff only. */
  onBackgroundWake?: (wake: BackgroundWake) => void
  /** A turn the user sent ended without being interrupted. Never called for a
   *  sponsored or event turn. */
  onUserTurnSettled?: () => void
  continueChat: boolean
  continueChatId?: string
  /** Dependency injection seam for component-level run lifecycle tests. */
  getClient?: typeof getCodebuffClient
}


// Respect bash context, but avoid sending empty prompts when only images are attached.
const buildPromptWithContext = (
  promptWithBashContext: string,
  messageContent: MessageContent[] | undefined,
) => {
  const trimmedPrompt = promptWithBashContext.trim()
  if (trimmedPrompt.length > 0) {
    return promptWithBashContext
  }

  if (messageContent && messageContent.length > 0) {
    return 'See attached image(s)'
  }

  return ''
}

type PinnedByokRunState = RunState & {
  byokConnection?: { id: string; revision: number }
}

function pinnedByokConnection(
  runState: RunState | null,
): { id: string; revision: number } | undefined {
  return (runState as PinnedByokRunState | null)?.byokConnection
}

/** `runState` with its idle clock started now (`AgentState.lastActivityAt`). */
function stoppedNow(runState: RunState): RunState {
  const sessionState = runState.sessionState
  if (!sessionState) return runState
  return {
    ...runState,
    sessionState: {
      ...sessionState,
      mainAgentState: {
        ...sessionState.mainAgentState,
        lastActivityAt: Date.now(),
      },
    },
  }
}

function pinByokConnection(
  runState: RunState,
  connection: { id: string; revision: number } | undefined,
): RunState {
  if (!connection) return runState
  return { ...runState, byokConnection: connection } as PinnedByokRunState
}

export const useSendMessage = ({
  inputRef,
  activeSubagentsRef,
  isChainInProgressRef,
  setStreamStatus,
  setCanProcessQueue,
  onBeforeMessageSend,
  mainAgentTimer,
  scrollToLatest,
  onTimerEvent = () => {},
  isQueuePausedRef,
  isProcessingQueueRef,
  resumeQueue,
  requeueMessageAtFront,
  pauseQueue,
  dropQueuedCopies,
  onBackgroundWake,
  onUserTurnSettled,
  continueChat,
  continueChatId,
  getClient = getCodebuffClient,
}: UseSendMessageOptions): {
  sendMessage: SendMessageFn
  clearMessages: () => void
} => {
  // Pull setters directly from store - these are stable references that don't need
  // to trigger re-renders, so using getState() outside of callbacks is intentional.
  const {
    setMessages,
    setFocusedAgentId,
    setInputFocused,
    setStreamingAgents,
    setActiveSubagents,
    setIsChainInProgress,
    addSessionCredits,
    setRunState,
    setIsRetrying,
  } = useChatStore.getState()
  const previousRunStateRef = useRef<RunState | null>(
    useChatStore.getState().runState,
  )
  // Memoize stream controller to maintain referential stability across renders
  const streamRefsRef = useRef<ReturnType<
    typeof createStreamController
  > | null>(null)
  if (!streamRefsRef.current) {
    streamRefsRef.current = createStreamController()
  }
  const streamRefs = streamRefsRef.current

  useEffect(() => {
    if (continueChat && !previousRunStateRef.current) {
      const loadedState = loadMostRecentChatState(continueChatId ?? undefined)
      if (loadedState) {
        previousRunStateRef.current = loadedState.runState
        setRunState(loadedState.runState)
        const messages = sanitizeRestoredMessages(loadedState.messages)
        setMessages(messages)
        if (loadedState.chatId) {
          setCurrentChatId(loadedState.chatId)
          const first = messages.find((m) => m.variant === 'user')
          const title = readChatTitle(resolveCurrentChatDir())
          if (first && title) {
            useChatStore
              .getState()
              .setChatTitle({ messageId: first.id, title })
          }
        }
      }
    }
  }, [continueChat, continueChatId, setMessages, setRunState])

  const updateChainInProgress = useCallback(
    (value: boolean) => {
      isChainInProgressRef.current = value
      setIsChainInProgress(value)
    },
    [setIsChainInProgress, isChainInProgressRef],
  )

  const updateActiveSubagents = useCallback(
    (mutate: (next: Set<string>) => void) => {
      setActiveSubagents((prev) => {
        const next = new Set(prev)
        mutate(next)
        activeSubagentsRef.current = next
        return next
      })
    },
    [setActiveSubagents, activeSubagentsRef],
  )

  const addActiveSubagent = useCallback(
    (subagentId: string) => {
      updateActiveSubagents((next) => next.add(subagentId))
    },
    [updateActiveSubagents],
  )

  const removeActiveSubagent = useCallback(
    (subagentId: string) => {
      updateActiveSubagents((next) => next.delete(subagentId))
    },
    [updateActiveSubagents],
  )

  function clearMessages() {
    previousRunStateRef.current = null
    setRunState(null)
  }

  const prepareUserMessage = useCallback(
    (params: {
      content: string
      postUserMessage?: (prev: ChatMessage[]) => ChatMessage[]
      attachments?: PendingAttachment[]
      signal?: AbortSignal
    }) => {
      return prepareUserMessageHelper({
        ...params,
        deps: {
          setMessages,
          scrollToLatest,
        },
      })
    },
    [setMessages, scrollToLatest],
  )

  const sendMessage = useCallback<SendMessageFn>(
    async ({
      content,
      agentMode,
      postUserMessage,
      attachments,
      sponsored,
      wake,
    }) => {
      // CRITICAL: Set chain in progress immediately (synchronously) before any async work.
      // This ensures the router can detect that we're busy and queue subsequent messages.
      // Set the ref directly first to guarantee immediate visibility to other code paths,
      // then call updateChainInProgress to also update React state for re-renders.
      isChainInProgressRef.current = true
      updateChainInProgress(true)
      setCanProcessQueue(false)

      // A sponsored turn is paid by the sponsor's grant and never by the
      // user's own source: no BYOK connection, and no Freebuff session.
      let sponsoredErrorText: string | null = null
      let sponsoredSettled = false
      const settleSponsored = (aborted: boolean) => {
        if (!sponsored || sponsoredSettled) return
        sponsoredSettled = true
        sponsored.onSettled({ errorText: sponsoredErrorText, aborted })
      }

      // Snapshot the source before any await. A selected connection always
      // runs directly and must never attempt Freebuff session admission.
      const selectedByok = !sponsored ? selectedByokConnection() : undefined
      const shouldUseByok = selectedByok !== undefined

      // Preserve the submitted text and attachments until send-time admission
      // (and any wallet/model-switch consent) finishes. The persistent runtime
      // holds the queue until this model has a live session.
      if (!shouldUseByok && !sponsored && freebuffChatNeedsAdmission()) {
        // An event turn never starts a session and is never kept for one.
        if (!wake) {
          // BYOK setup must never purchase a Freebuff session.
          if (!isByokSetupOpen()) requestFreebuffChatAdmission()
          requeueMessageAtFront?.({
            content,
            attachments: attachments ?? capturePendingAttachments(),
          })
        }
        resetEarlyReturnState({
          setCanProcessQueue,
          updateChainInProgress,
          isProcessingQueueRef,
          isQueuePausedRef,
        })
        return
      }

      // Initialize timer for elapsed time tracking
      const timerController = createSendMessageTimerController({
        mainAgentTimer,
        onTimerEvent,
      })
      setIsRetrying(false)

      // The reply's id now, so its quick status line is asked for at the
      // press, as on Desktop, and can land while the send is still prepared.
      const aiMessageId = generateAiMessageId()
      const quickStatusWords = quickStatusPrompt({
        content,
        byok: shouldUseByok,
        sponsored: Boolean(sponsored),
        wake: Boolean(wake),
      })
      if (quickStatusWords) {
        void requestQuickStatus({
          messageId: aiMessageId,
          prompt: quickStatusWords,
          model: getSelectedFreebuffModel(),
          previous: lastReplyText(useChatStore.getState().messages),
          readReply: () =>
            useChatStore
              .getState()
              .messages.find((message) => message.id === aiMessageId),
        })
      }

      // Own cancellation before the first await. Previously an interrupt or
      // context switch during attachment processing, validation, or client
      // creation had no controller to stop.
      const runOwnerId = randomUUID()
      const funnelDetails = {
        run_id: runOwnerId,
        thread_id: cliFunnelKey(useChatStore.getState().chatSessionId),
        model: shouldUseByok ? 'byok' : getSelectedFreebuffModel(),
        harness: 'codebuff' as const,
        has_attachments:
          (attachments?.length ??
            useChatStore.getState().pendingAttachments.length) > 0,
        character_count: Math.min(content.length, 10_000_000),
      }
      /** The pre-send agent validation's duration, reported on `send:accepted`. */
      let validateMs: number | undefined
      const runFunnel = createCliRunFunnel({
        capture: (stage, state, details) => {
          // Sponsored work and its generated followups never count as
          // conversion, and neither does an event turn the user did not send.
          if (!sponsored && !wake) {
            const accepted = stage === 'send' && state === 'accepted'
            if (accepted)
              captureCliFunnel('model_selection', 'applied', funnelDetails)
            captureCliFunnel(stage, state, {
              ...funnelDetails,
              ...details,
              ...(accepted && validateMs !== undefined
                ? { validate_ms: validateMs }
                : {}),
            })
          }
        },
      })
      const abortController = new AbortController()
      abortController.signal.addEventListener(
        'abort',
        () => runFunnel.cancel(),
        {
          once: true,
        },
      )
      const runChatDir = resolveCurrentChatDir()
      const runChatIsCurrent = () => resolveCurrentChatDir() === runChatDir
      const runChatEpoch = getChatEpoch()
      const seenExits = seenExitsFor(runChatDir, runChatEpoch)
      const runReads = seenExits.run()
      const runKills = trackRunKills()
      const runStateBeforeRun = previousRunStateRef.current
      let latestRunStateSnapshot: RunState = runStateBeforeRun ?? {
        traceSessionId: randomUUID(),
        output: {
          type: 'error',
          message: STATE_SNAPSHOT_INTERRUPTION_MESSAGE,
        },
      }
      /** Set once the SDK has checkpointed this run (`onStateSnapshot`). */
      let runSnapshotReceived = false
      /**
       * Esc (`user-interrupt`) keeps the interrupted turn in THIS chat, unlike a
       * chat switch, logout or exit, which share the abort but not the chat.
       * Sponsored turns never become part of the conversation.
       */
      const keepsInterruptedTurn = () =>
        !sponsored &&
        abortController.signal.reason === 'user-interrupt' &&
        runChatIsCurrent()
      /** The state Esc adopted, until the run's own returned state replaces it. */
      let interruptedRunState: RunState | null = runStateBeforeRun
      let streamingStarted = false
      /** The state this run saved, once it returned and was adopted. */
      let adoptedRunState: RunState | undefined

      setLiveChatStateProvider(runOwnerId, () => ({
        runState: latestRunStateSnapshot,
        messages: useChatStore.getState().messages,
      }))

      const releaseRunOwnership = () => {
        clearLiveChatStateProvider(runOwnerId)
        clearActiveRun(runOwnerId)
        forgetQuickStatus(aiMessageId)
      }

      registerActiveRun(runOwnerId, (reason) => {
        if (abortController.signal.aborted) return

        // Once streaming starts, setupStreamingContext's abort listener owns
        // message/timer cleanup. Preflight cancellation still needs to drop
        // the shared busy UI state synchronously.
        abortController.abort(reason)
        // The snapshot dates from the last step boundary. A long response
        // stopped now must not count its own running time as idle time.
        if (runSnapshotReceived)
          latestRunStateSnapshot = stoppedNow(latestRunStateSnapshot)
        // Esc: the next prompt resumes from this run's progress, told the user
        // interrupted it. The snapshot alone says the session ended, which
        // only a real exit (`process-exit`) should leave behind. Adopted here,
        // synchronously, because the next prompt can start before the aborted
        // run returns; the run's own state replaces this one when it does.
        if (runSnapshotReceived && keepsInterruptedTurn()) {
          const interrupted =
            toUserInterruptedRunState(latestRunStateSnapshot) ??
            latestRunStateSnapshot
          latestRunStateSnapshot = interrupted
          interruptedRunState = interrupted
          previousRunStateRef.current = interrupted
          setRunState(interrupted)
        }
        if (!streamingStarted) {
          setIsRetrying(false)
          setStreamStatus('idle')
          setStreamingAgents(() => new Set())
          updateChainInProgress(false)
          if (isProcessingQueueRef) isProcessingQueueRef.current = false
        }

        // Capture the old chat's array now. Context-changing callers reset the
        // store immediately after stopActiveRun returns.
        scheduleCheckpointSave(
          latestRunStateSnapshot,
          useChatStore.getState().messages,
          runChatDir,
        )
      })

      // The sponsor's own interrupt (the grant expiring, or the CLI exiting)
      // stops this run exactly as Esc would.
      if (sponsored) {
        const stop = () =>
          abortController.abort(sponsored.plan.signal.reason ?? 'sponsored')
        if (sponsored.plan.signal.aborted) stop()
        else
          sponsored.plan.signal.addEventListener('abort', stop, { once: true })
        // And Esc stops the sponsored run, so a tool it is waiting on stops too.
        abortController.signal.addEventListener(
          'abort',
          () => sponsored.plan.stop(abortController.signal.reason),
          { once: true },
        )
      }

      const releaseIfStopped = (): boolean => {
        if (!abortController.signal.aborted) return false
        releaseRunOwnership()
        settleSponsored(true)
        return true
      }

      // A refused message is final (no client retries the 403): queued copies
      // of it would each be refused again and count again. Dropped before the
      // run's completion reopens the queue.
      const dropCopiesIfRefused = (failure: unknown) => {
        if (sponsored || wake || !isPromptPolicyRefusal(failure)) return
        if (!runChatIsCurrent()) return
        dropQueuedCopies?.(content)
      }

      const finishPreflight = () => {
        resetEarlyReturnState({
          setCanProcessQueue,
          updateChainInProgress,
          isProcessingQueueRef,
          isQueuePausedRef,
        })
        releaseRunOwnership()
        settleSponsored(false)
      }

      // Prepare user message (bash context, images, text attachments, mode divider)
      let userMessageId: string
      let messageContent: MessageContent[] | undefined
      let bashContextForPrompt: string | undefined
      let finalContent: string

      if (sponsored) {
        // NO USER BUBBLE: the user did not say this. The anchor row marks
        // where the sponsor's stretch of the conversation begins, and the
        // prompt is ours plus the advertiser's reviewed procedure.
        setMessages((prev) => [...prev, sponsored.anchor])
        userMessageId = sponsored.anchor.id
        messageContent = undefined
        bashContextForPrompt = undefined
        finalContent = sponsored.plan.prompt
      } else if (wake) {
        // Not prepared as the user's message: that would take their draft's
        // attachments and bash output, and attach any image path the log names.
        setMessages((prev) => [...prev, wake.anchor])
        userMessageId = wake.anchor.id
        messageContent = undefined
        bashContextForPrompt = undefined
        finalContent = content
      } else {
        const firstPrompt = !useChatStore
          .getState()
          .messages.some((m) => m.variant === 'user')
        try {
          const prepared = await prepareUserMessage({
            content,
            postUserMessage,
            attachments,
            signal: abortController.signal,
          })
          userMessageId = prepared.userMessageId
          messageContent = prepared.messageContent
          bashContextForPrompt = prepared.bashContextForPrompt
          finalContent = prepared.finalContent
        } catch (error) {
          if (releaseIfStopped()) return
          logger.error(
            { error },
            '[send-message] prepareUserMessage failed with exception',
          )
          setMessages((prev) => [
            ...prev,
            createErrorChatMessage(
              '⚠️ Failed to prepare message. Please try again.',
            ),
          ])
          finishPreflight()
          return
        }
        // Named by the model, as on Desktop, which also leaves own-key
        // chats untitled: their prompts are not ours to send to our model.
        // A title that lands after the user has moved to another chat is
        // still saved with its own chat.
        if (firstPrompt && !shouldUseByok) {
          const messageId = userMessageId
          void titleChat({ chatDir: runChatDir, prompt: content }).then(
            (title) => {
              if (title) {
                useChatStore.getState().setChatTitle({ messageId, title })
              }
            },
          )
        }
      }

      if (releaseIfStopped()) return

      // Validate before sending (e.g., agent config checks). Not for a
      // sponsored turn: its agent is the pinned sponsored definition, not a
      // local one this check exists to validate.
      if (!sponsored)
        try {
          const validateStartedAt = performance.now()
          const validationResult = await onBeforeMessageSend()
          validateMs = Math.min(
            10 * 60 * 1000,
            Math.max(0, Math.round(performance.now() - validateStartedAt)),
          )

          if (releaseIfStopped()) return

          if (!validationResult.success) {
            const errorsToAttach =
              validationResult.errors.length === 0
                ? [
                    {
                      id: 'validation_error',
                      message:
                        'The validation check failed without an explanation.',
                    },
                  ]
                : validationResult.errors

            // Error-level telemetry retains details; warnings are summarized.
            logger.error(
              { errors: errorsToAttach },
              '[send-message] Validation failed',
            )
            setMessages((prev) => [
              ...prev.map((msg) => {
                if (msg.id !== userMessageId) {
                  return msg
                }
                return {
                  ...msg,
                  validationErrors: errorsToAttach,
                }
              }),
              createErrorChatMessage(
                wake
                  ? `${WAKE_TURN_FAILED_MESSAGE} Agent validation failed: ${errorsToAttach[0].message}`
                  : `Message not sent: agent validation failed. ${errorsToAttach[0].message} Check the error and try again.`,
              ),
            ])
            await yieldToEventLoop()
            if (releaseIfStopped()) return
            setTimeout(() => scrollToLatest(), 0)
            finishPreflight()
            return
          }
        } catch (error) {
          if (releaseIfStopped()) return
          logger.error(
            { error },
            '[send-message] Validation before message send failed with exception',
          )

          setMessages((prev) => [
            ...prev,
            createErrorChatMessage(
              wake
                ? WAKE_TURN_FAILED_MESSAGE
                : '⚠️ Agent validation failed unexpectedly. Please try again.',
            ),
          ])
          await yieldToEventLoop()
          if (releaseIfStopped()) return
          setTimeout(() => scrollToLatest(), 0)

          finishPreflight()
          return
        }

      // Reset UI focus state. An event turn never moves the user's focus.
      if (!wake) {
        setFocusedAgentId(null)
        setInputFocused(true)
        inputRef.current?.focus()
      }

      // Get SDK client
      let client: Awaited<ReturnType<typeof getCodebuffClient>>
      let byok: Awaited<ReturnType<typeof resolveByokConnection>> | undefined
      try {
        byok = selectedByok
          ? await resolveByokConnection(selectedByok)
          : undefined
        client = await getClient({ ...(byok ? { byok } : {}) })
      } catch (error) {
        if (releaseIfStopped()) return
        logger.error(
          { error },
          '[send-message] Failed to create Codebuff client',
        )
        setMessages((prev) => [
          ...prev,
          createErrorChatMessage(
            shouldUseByok
              ? byokLoadFailureMessage(error)
              : '⚠️ Unable to create the client. Please check your authentication and try again.',
          ),
        ])
        finishPreflight()
        return
      }

      if (releaseIfStopped()) return

      if (!client) {
        logger.error(
          {},
          '[send-message] No Codebuff client available. Please ensure you are authenticated.',
        )
        // Show error to user instead of silently failing
        const brandName = 'Freebuff'
        setMessages((prev) => [
          ...prev,
          createErrorChatMessage(
            `⚠️ Unable to connect to ${brandName}. Please check your authentication and try again.`,
          ),
        ])
        await yieldToEventLoop()
        if (releaseIfStopped()) return
        setTimeout(() => scrollToLatest(), 0)
        finishPreflight()
        return
      }

      // The session can end during the awaits above. An event turn must not
      // be the request that finds out: nobody asked for it.
      if (wake && !shouldUseByok && freebuffChatNeedsAdmission()) {
        setMessages((prev) => prev.filter((msg) => msg.id !== wake.anchor.id))
        finishPreflight()
        return
      }

      // Create AI message shell and setup streaming context
      const aiMessage = createAiMessageShell(aiMessageId)

      const { updater, hasReceivedContentRef } = setupStreamingContext({
        aiMessageId,
        timerController,
        setMessages,
        streamRefs,
        abortController,
        setStreamStatus,
        setCanProcessQueue,
        isQueuePausedRef,
        isProcessingQueueRef,
        updateChainInProgress,
        setIsRetrying,
        setStreamingAgents,
      })
      streamingStarted = true
      setStreamStatus('waiting')
      // Combine auto-collapse and AI message addition into single atomic update
      // to prevent flicker from intermediate render states
      setMessages((prev) => [
        ...autoCollapsePreviousMessages(prev, aiMessageId),
        aiMessage,
      ])
      // Note: updateChainInProgress(true) and setCanProcessQueue(false) are already
      // called at the start of sendMessage to ensure they happen synchronously
      // before any async work, so the router can correctly detect busy state.
      let actualCredits: number | undefined

      // Checkpoint the turn to disk immediately so that killing the process
      // (closed terminal, crash) can't lose the user's prompt, then keep the
      // checkpoint fresh from SDK run-state snapshots while the run streams.
      // The completion save below overwrites this with the final state.
      saveChatState(
        latestRunStateSnapshot,
        useChatStore.getState().messages,
        runChatDir,
      )

      // Execute SDK run with streaming handlers
      try {
        // A sponsored turn loads NO local agent definitions: a `.agents/`
        // definition is repository-authored content a sponsored run has no
        // business loading, and its agent is the pinned sponsored one.
        let agentDefinitions = sponsored ? [] : loadAgentDefinitions()
        let resolvedAgent = sponsored
          ? sponsored.plan.agent
          : getAgentIdForMode()

        const promptWithBashContext = bashContextForPrompt
          ? bashContextForPrompt + finalContent
          : finalContent
        // The conversation's own agent is told what a sponsored run did to
        // the files it remembers, once, on its next turn.
        const sponsoredBrief = sponsored ? null : takePendingSponsoredBrief()
        const compactRun = { started: false, compacted: false }
        const effectivePrompt = sponsoredBrief
          ? `${sponsoredBrief}\n\n${buildPromptWithContext(promptWithBashContext, messageContent)}`
          : buildPromptWithContext(promptWithBashContext, messageContent)

        const eventHandlerState = createEventHandlerState({
          isActive: () => !abortController.signal.aborted && runChatIsCurrent(),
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
          onTotalCost: (cost: number) => {
            // The sponsor's grant paid for a sponsored turn; it is not the
            // user's spend and is not shown as theirs.
            if (sponsored) return
            actualCredits = cost
            addSessionCredits(cost)
          },
        })

        const freebuffInstanceId = getFreebuffInstanceId()
        // The user's reasoning picker choice, when they made one. Read HERE rather
        // than captured earlier so a mid-session change lands on the very next
        // message without restarting the session. Null means "send nothing",
        // which is what makes the server fall back to the catalog default —
        // sending the default explicitly instead would make every turn look
        // like a deliberate user choice and would override an agent's own
        // declared reasoning (see applyFreebuffReasoningDefaults).
        const freebuffReasoningEffort = getSelectedFreebuffReasoningEffort()
        const priorByok = pinnedByokConnection(previousRunStateRef.current)
        if (
          priorByok &&
          (!selectedByok ||
            priorByok.id !== selectedByok.id ||
            priorByok.revision !== selectedByok.revision)
        ) {
          throw new Error(
            'This chat is pinned to a different BYOK connection. Run `/byok select <name>` to start a new chat with that connection.',
          )
        }
        const canResumePreviousRun = priorByok
          ? Boolean(
              selectedByok &&
              priorByok.id === selectedByok.id &&
              priorByok.revision === selectedByok.revision,
            )
          : !byok
        // Read once: a stale-handle retry below must resume from the same
        // state as the refused attempt, whose own snapshots may have landed
        // in the ref by then.
        const previousRunStateForTurn = canResumePreviousRun
          ? previousRunStateRef.current
          : null
        // A sponsored segment: the first one (`previous` null), or a step
        // driver fix of the SAME run, resumed from its own last state.
        const sponsoredRunConfig = (
          plan: SponsoredSend['plan'],
          prompt: string,
          previous: RunState | null,
        ) => ({
          // The turn's first model event reports `running` (COD-665 V5).
          ...withSponsoredModelEventTap(
            createRunConfig({
              logger,
              agent: resolvedAgent,
              prompt,
              content: undefined,
              // FRESH MEMORY. The sponsored run never sees the user's
              // conversation beyond the task context in its prompt, and its
              // own history is never written back (see below). A fix
              // segment resumes the sponsored run's own state, never the
              // conversation's.
              previousRunState: previous,
              agentDefinitions,
              eventHandlerState,
              signal: abortController.signal,
              extraCodebuffMetadata: plan.extraCodebuffMetadata,
            }),
            plan.onModelEvent,
          ),
          cwd: plan.cwd,
          // ONLY the run's own `report_friction`, never the user's
          // custom tools: stripping a custom tool from `toolNames` only
          // stops it being OFFERED -- the SDK dispatches a registered
          // custom tool by name ahead of every builtin branch.
          customToolDefinitions: plan.customToolDefinitions,
          overrideTools: plan.overrideTools,
        })
        const buildRunConfig = () => sponsored
          ? sponsoredRunConfig(sponsored.plan, effectivePrompt, null)
          : createRunConfig({
              logger,
              agent: resolvedAgent,
              prompt: effectivePrompt,
              content: messageContent,
              // A persisted run has a non-secret source pin. Never resume its
              // transcript after switching to Freebuff or another BYOK revision.
              previousRunState: previousRunStateForTurn,
              agentDefinitions,
              eventHandlerState,
              observeEvent: (event) => {
                runFunnel.event(event)
                runReads.event(event)
                runKills.event(event)
              },
              observeChunk: (chunk) => runFunnel.chunk(chunk),
              signal: abortController.signal,
              // BYOK never enters the Freebuff free-mode admission or budget path.
              costMode: byok ? 'normal' : AGENT_MODE_TO_COST_MODE[agentMode],
              ...(byok ? { byok } : {}),
              extraCodebuffMetadata:
                !byok && freebuffInstanceId
                  ? {
                      ...freebuffSessionMetadata(freebuffInstanceId),
                      ...(freebuffReasoningEffort
                        ? { freebuff_reasoning_effort: freebuffReasoningEffort }
                        : {}),
                      ...clientDescriptorMetadata(content),
                    }
                  : undefined,
              onStateSnapshot: (snapshot) => {
                const pinnedSnapshot = pinByokConnection(snapshot, selectedByok)
                if (abortController.signal.aborted) return
                latestRunStateSnapshot = pinnedSnapshot
                runSnapshotReceived = true
                // Don't persist once the run is aborted or the user has switched
                // chats: the store's messages then belong to a different
                // conversation, and checkpointing them into this run's directory
                // would overwrite that chat's transcript with foreign (possibly
                // empty) state — the chat would then be hidden from /history.
                if (abortController.signal.aborted || !runChatIsCurrent()) {
                  return
                }
                previousRunStateRef.current = pinnedSnapshot
                // Persist asynchronously and coalescing: the periodic snapshot
                // fires ~every 5s at step boundaries, and a synchronous save of the
                // (growing) transcript on the render/input thread is what stalls
                // long sessions. The authoritative synchronous saves below still
                // capture the final state.
                scheduleCheckpointSave(
                  pinnedSnapshot,
                  useChatStore.getState().messages,
                  runChatDir,
                )
              },
              // Usually arrives after the run returned. Only while this run's
              // state is still the chat's latest: a newer turn has the
              // summary in memory and saves it itself.
              onCompactionStart: () => {
                compactRun.started = true
              },
              onCompaction: () => {
                compactRun.compacted = true
              },
              onCompactionSummary: (summary) => {
                const saved = adoptedRunState
                if (
                  !saved ||
                  previousRunStateRef.current !== saved ||
                  !runChatIsCurrent()
                )
                  return
                const patched = withCompactionSummary(saved, summary)
                if (!patched) return
                adoptedRunState = patched
                previousRunStateRef.current = patched
                setRunState(patched)
                saveChatState(
                  patched,
                  useChatStore.getState().messages,
                  runChatDir,
                )
              },
              promptIsContinuation: wake ? true : undefined,
              onBackgroundCommandExit:
                !shouldUseByok &&
                onBackgroundWake &&
                freebuffBackgroundWakes()
                  ? (exit) => {
                      seenExits.exited(exit)
                      onBackgroundWake({
                        exit,
                        isCurrent: () =>
                          runChatIsCurrent() && getChatEpoch() === runChatEpoch,
                        isSeen: () => seenExits.saw(exit),
                      })
                    }
                  : undefined,
              // Mid-turn steering: the agent loop calls this at each step
              // boundary; texts pushed by the router since the last boundary are
              // injected into the running turn as user prompts. The transcript
              // bubble was already echoed at push time (router), so this only
              // hands over the texts. Returning [] on abort leaves the entries
              // in the buffer for the leftover handling below.
              drainSteeringMessages: () => {
                if (abortController.signal.aborted) return []
                return drainSteeringBuffer(runOwnerId).map(
                  (entry) => entry.text,
                )
              },
            })

        funnelDetails.model = shouldUseByok
          ? 'byok'
          : getSelectedFreebuffModel()
        let runConfig = buildRunConfig()

        // Log a summary only: the full run config contains the entire
        // conversation history and attachments, which bloats log.jsonl.
        logger.info(
          {
            runConfig: {
              agent:
                typeof resolvedAgent === 'string'
                  ? resolvedAgent
                  : resolvedAgent.id,
              promptLength: effectivePrompt.length,
              contentBlockCount: messageContent?.length ?? 0,
              previousMessageCount:
                previousRunStateRef.current?.sessionState?.mainAgentState
                  .messageHistory.length ?? 0,
              agentDefinitionCount: agentDefinitions.length,
              costMode: runConfig.costMode,
              maxAgentSteps: runConfig.maxAgentSteps,
              ...(byok
                ? { byok: { provider: byok.provider, model: byok.model } }
                : {}),
            },
          },
          '[send-message] Sending message with sdk run config',
        )
        // Open the steering mailbox for this run only once we're committed to
        // calling run(); the router falls back to the queue before this point.
        // NEVER for a sponsored turn: nothing the user types may steer the
        // sponsor's run, so with no mailbox open it waits in the queue.
        if (!sponsored) activateSteering(runOwnerId)
        let runState = pinByokConnection(
          await runWithFreebuffCatalogStaleRetry({
            run: (attempt) => {
              if (attempt > 0) {
                // The catalog was refetched: rebuild the root so the same
                // row goes out under its new handle.
                agentDefinitions = loadAgentDefinitions()
                resolvedAgent = getAgentIdForMode()
                funnelDetails.model = shouldUseByok
                  ? 'byok'
                  : getSelectedFreebuffModel()
                runConfig = buildRunConfig()
              }
              runFunnel.accept()
              return client.run(runConfig as Parameters<typeof client.run>[0])
            },
            canRetry: () =>
              !sponsored &&
              !byok &&
              !abortController.signal.aborted &&
              !hasReceivedContentRef.current &&
              runChatIsCurrent(),
          }),
          selectedByok,
        )
        // Before the completion below can dispatch a wake.
        runReads.settle(
          !abortController.signal.aborted &&
            Boolean(runState.output && runState.output.type !== 'error'),
        )
        runFunnel.finish(
          Boolean(runState.output && runState.output.type !== 'error'),
        )
        // THE CHECKS DECIDE WHEN A SPONSORED SKILL IS DONE (Desktop parity,
        // `docs/ads/agentic/step-checks.md`): a driven run's steps are
        // checked here, still inside this turn, and a failing step goes back
        // to the agent as another segment of the same run. A fix that fails
        // ends the walk on the last completed state; it never fails the turn.
        const driveSteps = sponsored?.plan.driveSteps
        if (
          sponsored &&
          driveSteps &&
          runState.output?.type !== 'error' &&
          !abortController.signal.aborted
        ) {
          runState = await driveSteps<RunState>(
            runState,
            async (prompt, previous) => {
              if (abortController.signal.aborted) return null
              try {
                const next = await client.run(
                  sponsoredRunConfig(
                    sponsored.plan,
                    prompt,
                    previous,
                  ) as Parameters<typeof client.run>[0],
                )
                return next.output?.type === 'error' ? null : next
              } catch (error) {
                logger.info(
                  {
                    error:
                      error instanceof Error ? error.message : String(error),
                  },
                  '[send-message] sponsored step fix did not complete',
                )
                return null
              }
            },
            abortController.signal,
          )
        }
        if (sponsored && runState.output?.type === 'error') {
          sponsoredErrorText =
            runState.output.message ??
            'The sponsored task stopped with an error.'
        }

        // Only adopt and persist the result while this run's chat is still
        // the active one. After a mid-run chat switch (/new, resuming from
        // /history) the store's messages and run state belong to the new
        // conversation: saving here would overwrite it with this run's
        // context, and previousRunStateRef/setRunState would leak this run's
        // agent state into the other chat. (A plain Esc interrupt keeps the
        // same chat, so the interrupted turn is still saved as before.)
        if (!abortController.signal.aborted && runChatIsCurrent()) {
          // Finalize: persist state and mark complete. A sponsored turn's run
          // state is NEVER adopted: the conversation's agent keeps its own
          // memory, and the sponsored run's history must not become part of it.
          if (!sponsored) {
            previousRunStateRef.current = runState
            setRunState(runState)
            adoptedRunState = runState
          }
          setIsRetrying(false)

          // Drop any queued/in-flight async checkpoint first so a stale write
          // can't land after this authoritative final save.
          await settleCheckpointSave()
        } else if (!sponsored && runChatIsCurrent()) {
          // The server already created this interrupted run's root run: move
          // the ad trace pointer past it, or the next prompt's offer and
          // display requests would name it as the run carrying that prompt.
          useChatStore.getState().noteFinishedRunForAdTrace(runState)
          // Esc: adopt the run's own state, which ends in the runtime's "User
          // interrupted the response" and holds every step the 5 s snapshot
          // may have missed (or, before any snapshot, the user's prompt). Only
          // while nothing newer has replaced what Esc adopted: the next prompt
          // may already have started, or finished, from it.
          const interrupted = keepsInterruptedTurn()
            ? toUserInterruptedRunState(runState)
            : undefined
          if (
            interrupted &&
            previousRunStateRef.current === interruptedRunState
          ) {
            previousRunStateRef.current = interrupted
            setRunState(interrupted)
            adoptedRunState = interrupted
            runReads.interrupted(
              interrupted.sessionState?.mainAgentState.messageHistory ?? [],
            )
            await settleCheckpointSave()
            saveChatState(
              interrupted,
              useChatStore.getState().messages,
              runChatDir,
            )
          }
        }
        if (
          runState.output?.type === 'error' &&
          !abortController.signal.aborted
        ) {
          dropCopiesIfRefused(runState.output)
        }
        // A compact streams nothing, so nothing else says what it did.
        if (
          isCloudCompactPrompt(content) &&
          runState.output?.type !== 'error' &&
          !abortController.signal.aborted &&
          runChatIsCurrent()
        )
          setMessages((prev) => [
            ...prev,
            getSystemMessage(compactOutcome(compactRun)),
          ])
        handleRunCompletion({
          runState,
          actualCredits,
          timerController,
          updater,
          aiMessageId,
          wasAbortedByUser: abortController.signal.aborted,
          // A sponsored turn is not billed to the user's Freebuff session, so
          // none of the session-gate errors that assume it was apply; they are
          // read exactly as a BYOK turn's are.
          isByokRun: shouldUseByok || Boolean(sponsored),
          hasReceivedContent: hasReceivedContentRef.current,
          isWake: wake !== undefined,
          setStreamStatus,
          setCanProcessQueue,
          updateChainInProgress,
          resumeQueue,
          isProcessingQueueRef,
          isQueuePausedRef,
        })
        if (!abortController.signal.aborted && runChatIsCurrent()) {
          // Completion flushes the last batched text and marks the message
          // finished. Persist that committed state, not the preceding frame --
          // and for a sponsored turn, the transcript with the CONVERSATION's
          // run state, which it never touched.
          saveChatState(
            // A summary that landed since adoption is already in it.
            sponsored ? latestRunStateSnapshot : (adoptedRunState ?? runState),
            useChatStore.getState().messages,
            runChatDir,
          )
        }
      } catch (error) {
        runFunnel.finish(false)
        if (sponsored) {
          sponsoredErrorText =
            error instanceof Error ? error.message : String(error)
        }
        // If this run was aborted, the abort handler already handled cleanup.
        // Don't run error handling to avoid interfering with any new run that
        // may have started. Uses per-run abortController.signal (not shared
        // streamRefs) so a newer run's reset() can't clear this flag.
        if (!abortController.signal.aborted) {
          dropCopiesIfRefused(error)
          handleRunError({
            error,
            timerController,
            updater,
            setIsRetrying,
            setStreamStatus,
            setCanProcessQueue,
            updateChainInProgress,
            isProcessingQueueRef,
            isQueuePausedRef,
            hasReceivedContent: hasReceivedContentRef.current,
            isWake: wake !== undefined,
            isByokRun: shouldUseByok || Boolean(sponsored),
          })
          // Persist the last checkpoint plus the error banner so a restart
          // after a failed run still shows this turn. Settle async checkpoints
          // first so a stale write can't clobber this one. Skipped after a
          // mid-run chat switch — the store's messages belong to the new chat.
          if (runChatIsCurrent()) {
            await settleCheckpointSave()
            saveChatState(
              latestRunStateSnapshot,
              useChatStore.getState().messages,
              runChatDir,
            )
          }
        } else {
          // Same as an interrupted run that returned: point past it, using
          // the last snapshot it reached (which carries its run id once the
          // runtime had started it).
          if (!sponsored && runChatIsCurrent()) {
            useChatStore
              .getState()
              .noteFinishedRunForAdTrace(latestRunStateSnapshot)
          }
          logger.debug({ error }, '[send-message] Ignoring error after abort')
        }
      } finally {
        // Close the steering mailbox. Anything the run never drained was
        // submitted after its last step boundary; retract its push-time
        // bubble (the requeued send mints its own at dequeue) and requeue it
        // at the front so it isn't lost. On Esc the queue is paused first,
        // matching the 'pause-if-pending' interrupt policy that ran while
        // this text was still in the buffer — without the pause, the
        // unblocked queue would immediately auto-start a new turn the user
        // just tried to stop. Skipped after a mid-run chat switch (the
        // message belongs to the old chat, whose queue was already cleared
        // by the stop policy) and after non-user aborts like logout, where
        // resurrecting input is wrong.
        const steeringLeftovers = deactivateSteering(runOwnerId)
        if (
          steeringLeftovers.length > 0 &&
          runChatIsCurrent() &&
          (!abortController.signal.aborted ||
            abortController.signal.reason === 'user-interrupt')
        ) {
          const leftoverIds = new Set(
            steeringLeftovers.map((entry) => entry.messageId),
          )
          setMessages((prev) => prev.filter((msg) => !leftoverIds.has(msg.id)))
          if (abortController.signal.aborted) {
            pauseQueue?.()
          }
          for (const entry of steeringLeftovers.reverse()) {
            requeueMessageAtFront?.({
              content: entry.text,
              attachments: [],
            })
          }
        }
        // Stop exit-flushing this run's checkpoint; the final state (or last
        // checkpoint, on error) has been saved above. Owner-guarded so an
        // aborted run resolving late can't clear a newer run's provider.
        releaseRunOwnership()
        // If this run was aborted, the abort handler already released the chain lock
        // and queue processing state. Don't touch shared state here to avoid
        // interfering with any new run that may have started after the abort.
        // Uses per-run abortController.signal (not shared streamRefs) so a newer
        // run's reset() can't clear this flag.
        if (!abortController.signal.aborted) {
          if (isChainInProgressRef.current) {
            logger.warn(
              {},
              '[send-message] Chain still in progress after try/catch, forcing reset',
            )
            updateChainInProgress(false)
            setStreamStatus('idle')
            setCanProcessQueue(!isQueuePausedRef?.current)
          }
          // Safety net: ensure lock is always released even if handleRunCompletion/handleRunError
          // didn't run (e.g., due to unexpected early return). Redundant releases are safe (idempotent).
          if (isProcessingQueueRef) {
            isProcessingQueueRef.current = false
          }
        }
        runKills.end()
        if (!sponsored && !wake && !abortController.signal.aborted)
          onUserTurnSettled?.()
        updater.dispose()
        // The verdict is the run service's, read off its own receipts; this
        // only says how the turn ended.
        settleSponsored(abortController.signal.aborted)
      }
    },
    [
      addActiveSubagent,
      addSessionCredits,
      inputRef,
      isChainInProgressRef,
      isProcessingQueueRef,
      isQueuePausedRef,
      mainAgentTimer,
      onBeforeMessageSend,
      onTimerEvent,
      prepareUserMessage,
      removeActiveSubagent,
      requeueMessageAtFront,
      resumeQueue,
      pauseQueue,
      dropQueuedCopies,
      onBackgroundWake,
      onUserTurnSettled,
      scrollToLatest,
      setCanProcessQueue,
      setFocusedAgentId,
      setInputFocused,
      setIsRetrying,
      setMessages,
      getClient,
      setRunState,
      setStreamStatus,
      setStreamingAgents,
      streamRefs,
      updateChainInProgress,
    ],
  )

  return {
    sendMessage,
    clearMessages,
  }
}

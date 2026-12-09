import {
  describe,
  expect,
  test,
  mock,
  beforeEach,
  afterEach,
  spyOn,
} from 'bun:test'
import { FREEBUFF_PROVIDER_USAGE_MESSAGE } from '@codebuff/common/constants/freebuff-errors'

import type { ChatMessage } from '../../../types/chat'
import type { SendMessageTimerController } from '../../../utils/send-message-timer'
import type { StreamStatus } from '../../use-message-queue'

// Ensure required env vars exist so logger/env parsing succeeds in tests
const ensureEnv = () => {
  process.env.NEXT_PUBLIC_CB_ENVIRONMENT =
    process.env.NEXT_PUBLIC_CB_ENVIRONMENT || 'test'
  process.env.NEXT_PUBLIC_CODEBUFF_APP_URL =
    process.env.NEXT_PUBLIC_CODEBUFF_APP_URL || 'https://app.codebuff.test'
  process.env.NEXT_PUBLIC_SUPPORT_EMAIL =
    process.env.NEXT_PUBLIC_SUPPORT_EMAIL || 'support@codebuff.test'
  process.env.NEXT_PUBLIC_POSTHOG_API_KEY =
    process.env.NEXT_PUBLIC_POSTHOG_API_KEY || 'phc_test_key'
  process.env.NEXT_PUBLIC_POSTHOG_HOST_URL =
    process.env.NEXT_PUBLIC_POSTHOG_HOST_URL || 'https://posthog.codebuff.test'
  process.env.NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY =
    process.env.NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY || 'pk_test_123'
  process.env.NEXT_PUBLIC_STRIPE_CUSTOMER_PORTAL =
    process.env.NEXT_PUBLIC_STRIPE_CUSTOMER_PORTAL ||
    'https://stripe.codebuff.test'
  process.env.NEXT_PUBLIC_WEB_PORT = process.env.NEXT_PUBLIC_WEB_PORT || '3000'
}

ensureEnv()

const { useChatStore } = await import('../../../state/chat-store')
const { createStreamController } = await import('../../stream-state')
const {
  setupStreamingContext,
  handleRunCompletion,
  handleRunError,
  finalizeQueueState,
  resetEarlyReturnState,
} = await import('../send-message')
const { createBatchedMessageUpdater } =
  await import('../../../utils/message-updater')
const freebuffSession = await import('../../use-freebuff-session')
const { FREEBUFF_MODEL_UNAVAILABLE_MESSAGE, FREEBUFF_REFUNDED_START_HINT } =
  await import('../../../utils/error-handling')
import { createPaymentRequiredError } from '@codebuff/sdk'
import type { RunState } from '@codebuff/sdk'

const createMockTimerController = (): SendMessageTimerController & {
  startCalls: string[]
  stopCalls: Array<'success' | 'error' | 'aborted'>
} => {
  const startCalls: string[] = []
  const stopCalls: Array<'success' | 'error' | 'aborted'> = []

  return {
    startCalls,
    stopCalls,
    start: (messageId: string) => {
      startCalls.push(messageId)
    },
    stop: (outcome: 'success' | 'error' | 'aborted') => {
      stopCalls.push(outcome)
      return { finishedAt: Date.now(), elapsedMs: 100 }
    },
    pause: () => {},
    resume: () => {},
    isActive: () => startCalls.length > stopCalls.length,
  }
}

const createBaseMessages = (): ChatMessage[] => [
  {
    id: 'ai-1',
    variant: 'ai',
    content: 'Partial streamed content',
    blocks: [{ type: 'text', content: 'Some text' }],
    timestamp: 'now',
  },
]

describe('setupStreamingContext', () => {
  describe('abort flow', () => {
    test('abort handler appends interruption notice, marks complete, and releases chain lock', () => {
      let messages = createBaseMessages()
      const streamRefs = createStreamController()
      const timerController = createMockTimerController()
      let streamStatus: StreamStatus = 'idle'
      let canProcessQueue = false
      let chainInProgress = true
      let isRetrying = true

      const { updater, abortController } = setupStreamingContext({
        aiMessageId: 'ai-1',
        timerController,
        setMessages: (fn: any) => {
          messages = fn(messages)
        },
        streamRefs,
        setStreamStatus: (status: StreamStatus) => {
          streamStatus = status
        },
        setCanProcessQueue: (can: boolean) => {
          canProcessQueue = can
        },
        updateChainInProgress: (value: boolean) => {
          chainInProgress = value
        },
        setIsRetrying: (value: boolean) => {
          isRetrying = value
        },
        setStreamingAgents: () => {},
      })

      // Trigger abort
      abortController.abort()

      // Verify wasAbortedByUser is set
      expect(streamRefs.state.wasAbortedByUser).toBe(true)

      // Verify stream status reset for UI feedback
      expect(streamStatus).toBe('idle')

      // Chain lock is released immediately so new messages can be sent directly
      expect(chainInProgress).toBe(false)
      expect(canProcessQueue).toBe(true)

      // Verify retrying reset
      expect(isRetrying).toBe(false)

      // Verify timer stopped with 'aborted' outcome
      expect(timerController.stopCalls).toContain('aborted')

      // Flush any pending updates to check interruption notice
      updater.flush()

      // Verify interruption notice appended (the message should have been updated)
      const aiMessage = messages.find((m: ChatMessage) => m.id === 'ai-1')
      expect(aiMessage).toBeDefined()

      // The interruption notice should be added to blocks
      const lastBlock = aiMessage!.blocks?.[aiMessage!.blocks.length - 1]
      expect(lastBlock?.type).toBe('text')
      const textBlock = lastBlock as { type: 'text'; content: string }
      expect(textBlock?.content).toContain('[response interrupted]')

      // Verify message marked complete
      expect(aiMessage!.isComplete).toBe(true)
    })

    test('abort sets canProcessQueue based on queue pause state', () => {
      let messages = createBaseMessages()
      const streamRefs = createStreamController()
      const timerController = createMockTimerController()
      const isQueuePausedRef = { current: true }
      let canProcessQueue = false
      let canProcessQueueCallCount = 0

      const { abortController } = setupStreamingContext({
        aiMessageId: 'ai-1',
        timerController,
        setMessages: (fn: any) => {
          messages = fn(messages)
        },
        streamRefs,
        setStreamStatus: () => {},
        setCanProcessQueue: (can: boolean) => {
          canProcessQueue = can
          canProcessQueueCallCount++
        },
        isQueuePausedRef,
        updateChainInProgress: () => {},
        setIsRetrying: () => {},
        setStreamingAgents: () => {},
      })

      // Trigger abort
      abortController.abort()

      // Abort handler sets canProcessQueue respecting queue pause state
      expect(canProcessQueueCallCount).toBe(1)
      // Queue was paused, so canProcessQueue stays false
      expect(canProcessQueue).toBe(false)
    })

    test('abort resets isProcessingQueueRef', () => {
      let messages = createBaseMessages()
      const streamRefs = createStreamController()
      const timerController = createMockTimerController()
      const isProcessingQueueRef = { current: true }

      const { abortController } = setupStreamingContext({
        aiMessageId: 'ai-1',
        timerController,
        setMessages: (fn: any) => {
          messages = fn(messages)
        },
        streamRefs,
        setStreamStatus: () => {},
        setCanProcessQueue: () => {},
        isProcessingQueueRef,
        updateChainInProgress: () => {},
        setIsRetrying: () => {},
        setStreamingAgents: () => {},
      })

      // Verify ref starts as true
      expect(isProcessingQueueRef.current).toBe(true)

      // Trigger abort
      abortController.abort()

      // isProcessingQueueRef is reset by abort handler so new messages can be sent
      expect(isProcessingQueueRef.current).toBe(false)
    })

    test('abort releases chain lock and processing state, respects queue pause', () => {
      let messages = createBaseMessages()
      const streamRefs = createStreamController()
      const timerController = createMockTimerController()
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: true }
      let streamStatus = 'streaming' as StreamStatus
      let canProcessQueue = true
      let chainInProgress = true
      let isRetrying = true

      const { abortController } = setupStreamingContext({
        aiMessageId: 'ai-1',
        timerController,
        setMessages: (fn: any) => {
          messages = fn(messages)
        },
        streamRefs,
        setStreamStatus: (status) => {
          streamStatus = status
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isQueuePausedRef,
        isProcessingQueueRef,
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setIsRetrying: (value) => {
          isRetrying = value
        },
        setStreamingAgents: () => {},
      })

      // Sanity check initial state
      expect(isProcessingQueueRef.current).toBe(true)
      expect(isQueuePausedRef.current).toBe(true)
      expect(streamStatus).toBe('streaming')
      expect(canProcessQueue).toBe(true)
      expect(chainInProgress).toBe(true)
      expect(isRetrying).toBe(true)

      // Trigger abort
      abortController.abort()

      // After abort, chain lock and processing lock are released immediately
      // so new messages can be sent directly instead of being queued.
      expect(isProcessingQueueRef.current).toBe(false)
      expect(canProcessQueue).toBe(false) // Respects isQueuePausedRef (true)
      expect(chainInProgress).toBe(false) // Released immediately
      expect(isRetrying).toBe(false)
      expect(streamStatus).toBe('idle')
    })

    test('uses the run controller supplied by the owner', () => {
      let messages = createBaseMessages()
      const streamRefs = createStreamController()
      const timerController = createMockTimerController()
      const ownedAbortController = new AbortController()

      const { abortController } = setupStreamingContext({
        aiMessageId: 'ai-1',
        timerController,
        setMessages: (fn: any) => {
          messages = fn(messages)
        },
        streamRefs,
        abortController: ownedAbortController,
        setStreamStatus: () => {},
        setCanProcessQueue: () => {},
        updateChainInProgress: () => {},
        setIsRetrying: () => {},
        setStreamingAgents: () => {},
      })

      expect(abortController).toBe(ownedAbortController)
    })

    test('setupStreamingContext resets streamRefs and starts timer', () => {
      let messages = createBaseMessages()
      const streamRefs = createStreamController()
      // Pre-populate some state
      streamRefs.state.rootStreamBuffer = 'some old content'
      streamRefs.state.rootStreamSeen = true

      const timerController = createMockTimerController()

      setupStreamingContext({
        aiMessageId: 'ai-1',
        timerController,
        setMessages: (fn: any) => {
          messages = fn(messages)
        },
        streamRefs,
        setStreamStatus: () => {},
        setCanProcessQueue: () => {},
        updateChainInProgress: () => {},
        setIsRetrying: () => {},
        setStreamingAgents: () => {},
      })

      // Verify streamRefs was reset
      expect(streamRefs.state.rootStreamBuffer).toBe('')
      expect(streamRefs.state.rootStreamSeen).toBe(false)

      // Verify timer was started with correct message ID
      expect(timerController.startCalls).toContain('ai-1')
    })
  })
})

describe('handleRunCompletion', () => {
  describe('abort path', () => {
    test('skips finalizeQueueState when wasAbortedByUser is true (abort handler already released locks)', () => {
      const timerController = createMockTimerController()
      let messages = createBaseMessages()
      const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
        messages = fn(messages)
      })

      // These simulate state that was already cleaned up by the abort handler
      let streamStatus: StreamStatus = 'idle'
      let canProcessQueue = true
      let chainInProgress = false
      const isProcessingQueueRef = { current: false }
      const isQueuePausedRef = { current: false }

      // Track if setters are called (they shouldn't be)
      let setStreamStatusCalled = false
      let setCanProcessQueueCalled = false
      let updateChainInProgressCalled = false

      const runState = {
        traceSessionId: 'trace-test',
        sessionState: undefined,
        output: { type: 'lastMessage' as const, value: [] },
      }

      handleRunCompletion({
        runState,
        actualCredits: undefined,
        timerController,
        updater,
        aiMessageId: 'ai-1',
        wasAbortedByUser: true,
        setStreamStatus: (status: StreamStatus) => {
          setStreamStatusCalled = true
          streamStatus = status
        },
        setCanProcessQueue: (can: boolean) => {
          setCanProcessQueueCalled = true
          canProcessQueue = can
        },
        updateChainInProgress: (value: boolean) => {
          updateChainInProgressCalled = true
          chainInProgress = value
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      // handleRunCompletion should NOT call finalizeQueueState for aborted runs
      // (the abort handler already released the locks)
      expect(setStreamStatusCalled).toBe(false)
      expect(setCanProcessQueueCalled).toBe(false)
      expect(updateChainInProgressCalled).toBe(false)
    })

    test('does not process server response when wasAbortedByUser is true', () => {
      const timerController = createMockTimerController()
      let messages = createBaseMessages()
      const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
        messages = fn(messages)
      })

      const runState = {
        traceSessionId: 'trace-test',
        sessionState: undefined,
        output: {
          type: 'lastMessage' as const,
          value: [
            {
              type: 'text' as const,
              text: 'Server response that should be ignored',
            },
          ],
        },
      }

      handleRunCompletion({
        runState,
        actualCredits: 42,
        timerController,
        updater,
        aiMessageId: 'ai-1',
        wasAbortedByUser: true,
        setStreamStatus: () => {},
        setCanProcessQueue: () => {},
        updateChainInProgress: () => {},
      })

      // Timer should NOT be stopped by handleRunCompletion (abort handler already stopped it)
      expect(timerController.stopCalls).not.toContain('success')
      expect(timerController.stopCalls).not.toContain('error')
    })

    test('does not call resumeQueue in abort path (abort handler already released locks)', () => {
      const timerController = createMockTimerController()
      let messages = createBaseMessages()
      const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
        messages = fn(messages)
      })

      let resumeQueueCalled = false
      let canProcessQueueCalled = false

      const runState = {
        traceSessionId: 'trace-test',
        sessionState: undefined,
        output: { type: 'lastMessage' as const, value: [] },
      }

      handleRunCompletion({
        runState,
        actualCredits: undefined,
        timerController,
        updater,
        aiMessageId: 'ai-1',
        wasAbortedByUser: true,
        setStreamStatus: () => {},
        setCanProcessQueue: () => {
          canProcessQueueCalled = true
        },
        updateChainInProgress: () => {},
        resumeQueue: () => {
          resumeQueueCalled = true
        },
      })

      // Neither should be called - abort handler already handled cleanup
      expect(resumeQueueCalled).toBe(false)
      expect(canProcessQueueCalled).toBe(false)
    })
  })

  test('provider credit wording follows the Freebuff client policy', () => {
    let messages = createBaseMessages()
    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    handleRunCompletion({
      runState: {
        traceSessionId: 'trace-test',
        sessionState: undefined,
        output: {
          type: 'error',
          statusCode: 401,
          message: 'Not Enough Credits',
        },
      },
      actualCredits: undefined,
      timerController,
      updater,
      aiMessageId: 'ai-1',
      wasAbortedByUser: false,
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })

    expect(messages[0]?.userError).toBe(
      FREEBUFF_PROVIDER_USAGE_MESSAGE,
    )
  })

  test('hosted completion 402 never opens a credits screen', () => {
    let messages = createBaseMessages()
    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })
    const originalGetState = useChatStore.getState
    const setInputModeMock = mock(() => {})
    useChatStore.getState = () => ({
      ...originalGetState(),
      setInputMode: setInputModeMock,
    })

    try {
      handleRunCompletion({
        runState: {
          traceSessionId: 'trace-test',
          sessionState: undefined,
          output: {
            type: 'error',
            statusCode: 402,
            message: 'Out of credits',
          },
        },
        actualCredits: undefined,
        timerController,
        updater,
        aiMessageId: 'ai-1',
        wasAbortedByUser: false,
        isByokRun: false,
        setStreamStatus: () => {},
        setCanProcessQueue: () => {},
        updateChainInProgress: () => {},
      })

      expect(setInputModeMock).not.toHaveBeenCalled()
    } finally {
      useChatStore.getState = originalGetState
    }
  })

  test('BYOK completion 429 preserves the provider message', () => {
    let messages = createBaseMessages()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    handleRunCompletion({
      runState: {
        traceSessionId: 'trace-test',
        sessionState: undefined,
        output: {
          type: 'error',
          statusCode: 429,
          message: 'Provider rate limit exceeded',
        },
      },
      actualCredits: undefined,
      timerController: createMockTimerController(),
      updater,
      aiMessageId: 'ai-1',
      wasAbortedByUser: false,
      isByokRun: true,
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })

    expect(messages[0]?.userError).toBe('Provider rate limit exceeded')
  })

  test('BYOK completion 402 preserves the provider message and leaves the composer usable', () => {
    let messages = createBaseMessages()
    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })
    const originalGetState = useChatStore.getState
    const setInputModeMock = mock(() => {})
    useChatStore.getState = () => ({
      ...originalGetState(),
      setInputMode: setInputModeMock,
    })

    try {
      handleRunCompletion({
        runState: {
          traceSessionId: 'trace-test',
          sessionState: undefined,
          output: {
            type: 'error',
            statusCode: 402,
            message: 'Provider quota exhausted',
          },
        },
        actualCredits: undefined,
        timerController,
        updater,
        aiMessageId: 'ai-1',
        wasAbortedByUser: false,
        isByokRun: true,
        setStreamStatus: () => {},
        setCanProcessQueue: () => {},
        updateChainInProgress: () => {},
      })

      expect(messages[0]?.userError).toBe('Provider quota exhausted')
      expect(setInputModeMock).not.toHaveBeenCalled()
    } finally {
      useChatStore.getState = originalGetState
    }
  })
})

describe('finalizeQueueState' , () => {
  test('sets stream status to idle and resets queue state', () => {
    let streamStatus = 'streaming' as StreamStatus
    let canProcessQueue = false
    let chainInProgress = true
    const isProcessingQueueRef = { current: true }

    finalizeQueueState({
      setStreamStatus: (status) => {
        streamStatus = status
      },
      setCanProcessQueue: (can) => {
        canProcessQueue = can
      },
      updateChainInProgress: (value) => {
        chainInProgress = value
      },
      isProcessingQueueRef,
    })

    expect(String(streamStatus)).toBe('idle')
    expect(canProcessQueue).toBe(true)
    expect(chainInProgress).toBe(false)
    expect(isProcessingQueueRef.current).toBe(false)
  })

  test('calls resumeQueue instead of setCanProcessQueue when provided', () => {
    let streamStatus = 'streaming' as StreamStatus
    let canProcessQueueCalled = false
    let resumeQueueCalled = false
    let chainInProgress = true

    finalizeQueueState({
      setStreamStatus: (status) => {
        streamStatus = status
      },
      setCanProcessQueue: () => {
        canProcessQueueCalled = true
      },
      updateChainInProgress: (value) => {
        chainInProgress = value
      },
      resumeQueue: () => {
        resumeQueueCalled = true
      },
    })

    expect(streamStatus).toBe('idle')
    expect(resumeQueueCalled).toBe(true)
    expect(canProcessQueueCalled).toBe(false)
    expect(chainInProgress).toBe(false)
  })

  test('respects isQueuePausedRef when no resumeQueue provided', () => {
    let canProcessQueue = true
    const isQueuePausedRef = { current: true }

    finalizeQueueState({
      setStreamStatus: () => {},
      setCanProcessQueue: (can) => {
        canProcessQueue = can
      },
      updateChainInProgress: () => {},
      isQueuePausedRef,
    })

    // When queue was paused before streaming, canProcessQueue should be false
    expect(canProcessQueue).toBe(false)
  })
})

describe('handleRunError', () => {
  let originalGetState: typeof useChatStore.getState

  beforeEach(() => {
    originalGetState = useChatStore.getState
  })

  afterEach(() => {
    useChatStore.getState = originalGetState
  })

  test('stores error in userError field for regular errors', () => {
    let messages: ChatMessage[] = [
      {
        id: 'ai-1',
        variant: 'ai',
        content: 'Partial streamed content',
        blocks: [],
        timestamp: 'now',
      },
    ]

    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    let streamStatus: StreamStatus = 'idle'
    let canProcessQueue = false
    let chainInProgress = true
    let isRetrying = true

    handleRunError({
      error: new Error('Network timeout'),
      timerController,
      updater,
      setIsRetrying: (value: boolean) => {
        isRetrying = value
      },
      setStreamStatus: (status: StreamStatus) => {
        streamStatus = status
      },
      setCanProcessQueue: (can: boolean) => {
        canProcessQueue = can
      },
      updateChainInProgress: (value: boolean) => {
        chainInProgress = value
      },
    })

    const aiMessage = messages.find((m) => m.id === 'ai-1')
    expect(aiMessage).toBeDefined()

    // Content should be preserved, error stored in userError
    expect(aiMessage!.content).toBe('Partial streamed content')
    expect(aiMessage!.userError).toBe('Network timeout')

    // Verify state resets
    expect(streamStatus).toBe('idle')
    expect(canProcessQueue).toBe(true)
    expect(chainInProgress).toBe(false)
    expect(isRetrying).toBe(false)

    // Verify timer stopped with error
    expect(timerController.stopCalls).toContain('error')

    // Verify message marked complete
    expect(aiMessage!.isComplete).toBe(true)
  })

  test('handles empty existing content gracefully', () => {
    let messages: ChatMessage[] = [
      {
        id: 'ai-1',
        variant: 'ai',
        content: '',
        blocks: [],
        timestamp: 'now',
      },
    ]

    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    handleRunError({
      error: new Error('Something failed'),
      timerController,
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })

    const aiMessage = messages.find((m) => m.id === 'ai-1')
    // Error should be in userError field
    expect(aiMessage!.userError).toBe('Something failed')
    expect(aiMessage!.isComplete).toBe(true)
  })

  test('handles regular errors without switching input mode', () => {
    let messages: ChatMessage[] = [
      {
        id: 'ai-1',
        variant: 'ai',
        content: '',
        blocks: [],
        timestamp: 'now',
      },
    ]

    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    const setInputModeMock = mock(() => {})
    useChatStore.getState = () => ({
      ...originalGetState(),
      setInputMode: setInputModeMock,
    })

    handleRunError({
      error: new Error('Regular error'),
      timerController,
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })

    // Should NOT switch input mode for regular errors
    expect(setInputModeMock).not.toHaveBeenCalled()
  })

  test('resets isProcessingQueueRef to false on error', () => {
    let messages: ChatMessage[] = [
      {
        id: 'ai-1',
        variant: 'ai',
        content: '',
        blocks: [],
        timestamp: 'now',
      },
    ]

    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })
    const isProcessingQueueRef = { current: true }

    // Verify ref starts as true
    expect(isProcessingQueueRef.current).toBe(true)

    handleRunError({
      error: new Error('Some error'),
      timerController,
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
      isProcessingQueueRef,
    })

    // Verify isProcessingQueueRef is reset to false
    expect(isProcessingQueueRef.current).toBe(false)
  })

  test('respects isQueuePausedRef when setting canProcessQueue on error', () => {
    let messages: ChatMessage[] = [
      {
        id: 'ai-1',
        variant: 'ai',
        content: '',
        blocks: [],
        timestamp: 'now',
      },
    ]

    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })
    const isQueuePausedRef = { current: true }
    let canProcessQueue = true

    handleRunError({
      error: new Error('Some error'),
      timerController,
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: (can: boolean) => {
        canProcessQueue = can
      },
      updateChainInProgress: () => {},
      isQueuePausedRef,
    })

    // When queue was paused before streaming, canProcessQueue should be false
    expect(canProcessQueue).toBe(false)
  })

  test('context length exceeded error (AI_APICallError) stores error in userError and preserves content', () => {
    let messages: ChatMessage[] = [
      {
        id: 'ai-1',
        variant: 'ai',
        content: 'Partial streamed content before error',
        blocks: [{ type: 'text', content: 'some block content' }],
        timestamp: 'now',
      },
    ]

    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    // Create an error that matches the real AI_APICallError structure
    const contextLengthError = Object.assign(
      new Error(
        'This endpoint\'s maximum context length is 200000 tokens. However, you requested about 201209 tokens (158536 of text input, 10673 of tool input, 32000 in the output). Please reduce the length of either one, or use the "middle-out" transform to compress your prompt automatically.',
      ),
      {
        name: 'AI_APICallError',
        statusCode: 400,
      },
    )

    let streamStatus = 'streaming' as StreamStatus
    let canProcessQueue = false
    let chainInProgress = true
    let isRetrying = true

    handleRunError({
      error: contextLengthError,
      timerController,
      updater,
      setIsRetrying: (value: boolean) => {
        isRetrying = value
      },
      setStreamStatus: (status: StreamStatus) => {
        streamStatus = status
      },
      setCanProcessQueue: (can: boolean) => {
        canProcessQueue = can
      },
      updateChainInProgress: (value: boolean) => {
        chainInProgress = value
      },
    })

    const aiMessage = messages.find((m) => m.id === 'ai-1')
    expect(aiMessage).toBeDefined()

    // Content should be preserved
    expect(aiMessage!.content).toBe('Partial streamed content before error')

    // Blocks should be preserved
    expect(aiMessage!.blocks).toEqual([
      { type: 'text', content: 'some block content' },
    ])

    // Error should be stored in userError (displayed in UserErrorBanner)
    expect(aiMessage!.userError).toContain(
      'maximum context length is 200000 tokens',
    )
    expect(aiMessage!.userError).toContain('201209 tokens')

    // Message should be marked complete
    expect(aiMessage!.isComplete).toBe(true)

    // State should be reset
    expect(streamStatus).toBe('idle')
    expect(canProcessQueue).toBe(true)
    expect(chainInProgress).toBe(false)
    expect(isRetrying).toBe(false)

    // Timer should be stopped with error
    expect(timerController.stopCalls).toContain('error')
  })

  test('BYOK thrown 429 preserves the provider message', () => {
    let messages = createBaseMessages()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    const providerRateLimitError = Object.assign(
      new Error('Provider rate limit exceeded'),
      { statusCode: 429 },
    )

    handleRunError({
      error: providerRateLimitError,
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
      isByokRun: true,
    })

    expect(messages[0]?.userError).toBe('Provider rate limit exceeded')
  })

  test('BYOK thrown 401 preserves the provider key guidance instead of Freebuff billing text', () => {
    let messages = createBaseMessages()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })
    const setInputModeMock = mock(() => {})
    useChatStore.getState = () => ({
      ...originalGetState(),
      setInputMode: setInputModeMock,
    })

    handleRunError({
      error: Object.assign(new Error('BYOK provider rejected the API key (HTTP 401). Check or replace the key.'), {
        statusCode: 401,
      }),
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
      isByokRun: true,
    })

    expect(messages[0]?.userError).toContain('Check or replace the key')
    expect(messages[0]?.userError).not.toBe(FREEBUFF_PROVIDER_USAGE_MESSAGE)
    expect(setInputModeMock).not.toHaveBeenCalled()
  })

  test('BYOK network failure restores the send state for a retry', () => {
    let messages = createBaseMessages()
    let streamStatus: StreamStatus = 'streaming'
    let canProcessQueue = false
    let chainInProgress = true
    let isRetrying = true
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    handleRunError({
      error: new Error('Could not connect to the BYOK provider. Check the provider URL and network connection, then retry.'),
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: (value) => { isRetrying = value },
      setStreamStatus: (value: StreamStatus) => { streamStatus = value },
      setCanProcessQueue: (value: boolean) => { canProcessQueue = value },
      updateChainInProgress: (value: boolean) => { chainInProgress = value },
      isByokRun: true,
    })

    expect(messages[0]?.userError).toContain('network connection')
    expect(String(streamStatus)).toBe('idle')
    expect(canProcessQueue).toBe(true)
    expect(chainInProgress).toBe(false)
    expect(isRetrying).toBe(false)
  })

  test('BYOK thrown 402 preserves the provider message and leaves the composer usable', () => {
    let messages = createBaseMessages()
    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })
    const setInputModeMock = mock(() => {})
    useChatStore.getState = () => ({
      ...originalGetState(),
      setInputMode: setInputModeMock,
    })

    handleRunError({
      error: createPaymentRequiredError('Provider quota exhausted'),
      timerController,
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
      isByokRun: true,
    })

    expect(messages[0]?.userError).toContain('Provider quota exhausted')
    expect(setInputModeMock).not.toHaveBeenCalled()
  })

  test('hosted thrown 402 never opens a credits screen', () => {
    let messages = createBaseMessages()
    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })
    const setInputModeMock = mock(() => {})
    useChatStore.getState = () => ({
      ...originalGetState(),
      setInputMode: setInputModeMock,
    })

    handleRunError({
      error: createPaymentRequiredError('Out of credits'),
      timerController,
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
      isByokRun: false,
    })

    expect(setInputModeMock).not.toHaveBeenCalled()
  })

  test('Payment required error (402) uses the billing policy for this client', () => {
    let messages: ChatMessage[] = [
      {
        id: 'ai-1',
        variant: 'ai',
        content: 'Partial streamed content',
        blocks: [{ type: 'text', content: 'some block' }],
        timestamp: 'now',
      },
    ]

    const timerController = createMockTimerController()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    const setInputModeMock = mock(() => {})
    useChatStore.getState = () => ({
      ...originalGetState(),
      setInputMode: setInputModeMock,
    })

    const paymentError = createPaymentRequiredError('Out of credits')

    handleRunError({
      error: paymentError,
      timerController,
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })

    const aiMessage = messages.find((m) => m.id === 'ai-1')
    expect(aiMessage).toBeDefined()

    // For PaymentRequiredError, setError sets userError (not content)
    // Content is preserved, error is stored in userError field
    expect(aiMessage!.content).toBe('Partial streamed content')
    expect(aiMessage!.userError).toContain(
      FREEBUFF_PROVIDER_USAGE_MESSAGE,
    )

    // Blocks should be preserved for debugging context
    expect(aiMessage!.blocks).toEqual([{ type: 'text', content: 'some block' }])

    // Message should be marked complete
    expect(aiMessage!.isComplete).toBe(true)

    expect(setInputModeMock).not.toHaveBeenCalled()

    // Timer should still be stopped with error
    expect(timerController.stopCalls).toContain('error')
  })
})

/**
 * CLI-level async race test: reproduces the exact bug scenario where aborting
 * run A and attempting run B before A resolves would lose message history.
 *
 * This test simulates the full lifecycle at the helper level:
 * 1. Start run A (setupStreamingContext)
 * 2. Abort run A mid-stream
 * 3. Attempt run B — verify it's blocked (chain lock held)
 * 4. Resolve run A (handleRunCompletion with updated state)
 * 5. Verify run B is now unblocked and can use state from A
 */
describe('CLI-level race condition: abort run A, attempt run B before A resolves', () => {
  /**
   * Simulates the queue-processing gate checks from useMessageQueue.processNextMessage.
   * Returns true if a queued message would be allowed to proceed.
   */
  const canQueueProcessNextMessage = (opts: {
    isChainInProgress: boolean
    canProcessQueue: boolean
    streamStatus: StreamStatus
    isProcessingQueue: boolean
    isQueuePaused: boolean
  }): boolean => {
    if (opts.isQueuePaused) return false
    if (!opts.canProcessQueue) return false
    if (opts.streamStatus !== 'idle') return false
    if (opts.isChainInProgress) return false
    if (opts.isProcessingQueue) return false
    return true
  }

  test('run B can proceed immediately after abort (chain lock released by abort handler)', () => {
    // --- Shared mutable state (simulates React refs and state in the CLI) ---
    let streamStatus: StreamStatus = 'idle'
    let canProcessQueue = false
    let chainInProgress = true // Set true at start of sendMessage
    const isProcessingQueueRef = { current: false }
    const isQueuePausedRef = { current: false }

    const setStreamStatus = (status: StreamStatus) => {
      streamStatus = status
    }
    const setCanProcessQueue = (can: boolean) => {
      canProcessQueue = can
    }
    const updateChainInProgress = (value: boolean) => {
      chainInProgress = value
    }

    // --- PHASE 1: Start run A (setupStreamingContext) ---
    let messagesA = createBaseMessages()
    const streamRefsA = createStreamController()
    const timerControllerA = createMockTimerController()

    const { updater: updaterA, abortController: abortControllerA } =
      setupStreamingContext({
        aiMessageId: 'ai-1',
        timerController: timerControllerA,
        setMessages: (fn: any) => {
          messagesA = fn(messagesA)
        },
        streamRefs: streamRefsA,
        setStreamStatus,
        setCanProcessQueue,
        isQueuePausedRef,
        isProcessingQueueRef,
        updateChainInProgress,
        setIsRetrying: () => {},
        setStreamingAgents: () => {},
      })

    // Simulate streaming has started
    streamStatus = 'streaming'

    // Verify run A is actively streaming
    expect(streamStatus).toBe('streaming')
    expect(chainInProgress).toBe(true)

    // --- PHASE 2: User aborts run A ---
    abortControllerA.abort()

    // Abort handler fires synchronously: UI is updated AND chain lock is released
    expect(streamRefsA.state.wasAbortedByUser).toBe(true)
    expect(streamStatus as StreamStatus).toBe('idle')
    expect(chainInProgress).toBe(false) // Chain lock released immediately!
    expect(canProcessQueue).toBe(true)

    // --- PHASE 3: User types run B — verify it's UNBLOCKED ---
    const canProcessRunB = canQueueProcessNextMessage({
      isChainInProgress: chainInProgress,
      canProcessQueue,
      streamStatus,
      isProcessingQueue: isProcessingQueueRef.current,
      isQueuePaused: isQueuePausedRef.current,
    })

    // Run B can proceed immediately — this is the core fix.
    // New messages are sent directly instead of being queued.
    expect(canProcessRunB).toBe(true)
  })

  test('handleRunCompletion does not interfere after abort (no-op for aborted runs)', () => {
    // After abort releases the chain lock, handleRunCompletion should be a no-op
    // to avoid interfering with any new run that may have started.

    let streamStatus: StreamStatus = 'idle'
    let canProcessQueue = true
    let chainInProgress = false // Already released by abort handler
    const isProcessingQueueRef = { current: false }
    const isQueuePausedRef = { current: false }

    const timerController = createMockTimerController()
    let messages = createBaseMessages()
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      messages = fn(messages)
    })

    // Track calls
    let setStreamStatusCallCount = 0
    let updateChainInProgressCallCount = 0

    const runState: RunState = {
      traceSessionId: 'trace-test',
      sessionState: {} as any,
      output: { type: 'lastMessage' as const, value: [] },
    }

    handleRunCompletion({
      runState,
      actualCredits: undefined,
      timerController,
      updater,
      aiMessageId: 'ai-1',
      wasAbortedByUser: true,
      setStreamStatus: () => {
        setStreamStatusCallCount++
      },
      setCanProcessQueue: (can: boolean) => {
        canProcessQueue = can
      },
      updateChainInProgress: () => {
        updateChainInProgressCallCount++
      },
      isProcessingQueueRef,
      isQueuePausedRef,
    })

    // handleRunCompletion should be a no-op for aborted runs
    expect(setStreamStatusCallCount).toBe(0)
    expect(updateChainInProgressCallCount).toBe(0)
    // State should be unchanged (still in the "released" state from abort handler)
    expect(chainInProgress).toBe(false)
    expect(canProcessQueue).toBe(true)
  })

  test('aborted run A finally block must not clear isProcessingQueueRef owned by run B', () => {
    // Regression test for overlap hazard: after abort releases the chain lock,
    // run B can start from the queue and set isProcessingQueueRef = true.
    // Run A's late-executing finally block must NOT clear it.
    //
    // This tests the pattern used in use-send-message.ts where the finally block
    // guards isProcessingQueueRef cleanup with !abortController.signal.aborted.

    const isProcessingQueueRef = { current: false }
    const isQueuePausedRef = { current: false }
    let chainInProgress = true
    let canProcessQueue = false
    let streamStatus: StreamStatus = 'idle'

    // --- Run A setup and abort ---
    let messagesA = createBaseMessages()
    const sharedStreamRefs = createStreamController()
    const timerA = createMockTimerController()

    const { abortController: abortA } = setupStreamingContext({
      aiMessageId: 'ai-run-a',
      timerController: timerA,
      setMessages: (fn: any) => {
        messagesA = fn(messagesA)
      },
      streamRefs: sharedStreamRefs,
      setStreamStatus: (status: StreamStatus) => {
        streamStatus = status
      },
      setCanProcessQueue: (can: boolean) => {
        canProcessQueue = can
      },
      isQueuePausedRef,
      isProcessingQueueRef,
      updateChainInProgress: (value: boolean) => {
        chainInProgress = value
      },
      setIsRetrying: () => {},
      setStreamingAgents: () => {},
    })

    // Abort run A
    abortA.abort()
    expect(chainInProgress).toBe(false)
    expect(isProcessingQueueRef.current).toBe(false)

    // --- Run B starts from queue, takes ownership of isProcessingQueueRef ---
    isProcessingQueueRef.current = true // Queue's processNextMessage sets this
    chainInProgress = true
    canProcessQueue = false

    // --- Simulate run A's finally block (late execution) ---
    // In use-send-message.ts, the finally block guards with !abortController.signal.aborted.
    // Verify abortA.signal.aborted is true so the guard would skip cleanup.
    expect(abortA.signal.aborted).toBe(true)

    // The finally block pattern: only clean up if NOT aborted
    if (!abortA.signal.aborted) {
      // This should NOT execute
      isProcessingQueueRef.current = false
    }

    // isProcessingQueueRef must still be true (owned by run B)
    expect(isProcessingQueueRef.current).toBe(true)
    // chainInProgress must still be true (owned by run B)
    expect(chainInProgress).toBe(true)
  })

  test('reject-after-abort must not run handleRunError cleanup that could clobber run B', () => {
    // Regression test: if client.run() rejects after abort (e.g., network teardown),
    // handleRunError should NOT run because it would reset shared queue/stream state
    // that run B may have already claimed.
    //
    // This tests the pattern used in use-send-message.ts where the catch block
    // guards handleRunError with !abortController.signal.aborted.

    let streamStatus: StreamStatus = 'idle'
    let canProcessQueue = true
    let chainInProgress = false // Released by abort handler
    const isProcessingQueueRef = { current: false }
    const isQueuePausedRef = { current: false }

    // --- Simulate run A was aborted ---
    const abortController = new AbortController()
    abortController.abort()
    expect(abortController.signal.aborted).toBe(true)

    // --- Run B has started and claimed shared state ---
    chainInProgress = true
    canProcessQueue = false
    isProcessingQueueRef.current = true
    streamStatus = 'streaming'

    // --- Simulate what happens if client.run() rejects after abort ---
    // The catch block pattern: only handle error if NOT aborted
    const error = new Error('AbortError: The operation was aborted')

    if (!abortController.signal.aborted) {
      // This should NOT execute — handleRunError would clobber run B's state
      handleRunError({
        error,
        timerController: createMockTimerController(),
        updater: createBatchedMessageUpdater('ai-1', () => {}),
        setIsRetrying: () => {},
        setStreamStatus: (status: StreamStatus) => {
          streamStatus = status
        },
        setCanProcessQueue: (can: boolean) => {
          canProcessQueue = can
        },
        updateChainInProgress: (value: boolean) => {
          chainInProgress = value
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })
    }

    // Run B's state must be untouched
    expect(chainInProgress).toBe(true) // Still owned by run B
    expect(canProcessQueue).toBe(false) // Still owned by run B
    expect(isProcessingQueueRef.current).toBe(true) // Still owned by run B
    expect(streamStatus).toBe('streaming') // Still owned by run B
  })

  test('handleRunError WOULD clobber run B state if called without abort guard (documents why guard is needed)', () => {
    // This test proves that handleRunError resets shared state, which is why
    // the catch block in use-send-message.ts MUST guard it with abort check.

    let streamStatus: StreamStatus = 'streaming'
    let canProcessQueue = false
    let chainInProgress = true
    const isProcessingQueueRef = { current: true }
    const isQueuePausedRef = { current: false }

    // Call handleRunError without guard (simulates the bug scenario)
    handleRunError({
      error: new Error('AbortError'),
      timerController: createMockTimerController(),
      updater: createBatchedMessageUpdater('ai-1', (fn: any) => {}),
      setIsRetrying: () => {},
      setStreamStatus: (status: StreamStatus) => {
        streamStatus = status
      },
      setCanProcessQueue: (can: boolean) => {
        canProcessQueue = can
      },
      updateChainInProgress: (value: boolean) => {
        chainInProgress = value
      },
      isProcessingQueueRef,
      isQueuePausedRef,
    })

    // handleRunError resets ALL shared state — this would clobber run B
    expect(chainInProgress).toBe(false) // Clobbered!
    expect(canProcessQueue).toBe(true) // Clobbered!
    expect(isProcessingQueueRef.current).toBe(false) // Clobbered!
    expect(streamStatus as StreamStatus).toBe('idle') // Clobbered!
  })

  test('full two-run lifecycle with shared streamRefs: run A abort → run B starts immediately', () => {
    // End-to-end test: two complete runs sharing the SAME streamRefs instance
    // (matching production behavior where streamRefs is reused across sends).
    // Verifies that run B can start immediately after abort, and that run A's
    // late-resolving handleRunCompletion does NOT interfere with run B.

    let streamStatus: StreamStatus = 'idle'
    let canProcessQueue = false
    let chainInProgress = true
    const isProcessingQueueRef = { current: false }
    const isQueuePausedRef = { current: false }
    let previousRunState: RunState | null = null

    const setStreamStatus = (status: StreamStatus) => {
      streamStatus = status
    }
    const setCanProcessQueue = (can: boolean) => {
      canProcessQueue = can
    }
    const updateChainInProgress = (value: boolean) => {
      chainInProgress = value
    }

    // CRITICAL: Use a single shared streamRefs instance, just like production.
    // In production, streamRefsRef is created once via useRef and reused.
    const sharedStreamRefs = createStreamController()

    // === RUN A ===
    let messagesA = createBaseMessages()
    const timerA = createMockTimerController()

    const { updater: updaterA, abortController: abortA } =
      setupStreamingContext({
        aiMessageId: 'ai-run-a',
        timerController: timerA,
        setMessages: (fn: any) => {
          messagesA = fn(messagesA)
        },
        streamRefs: sharedStreamRefs,
        setStreamStatus,
        setCanProcessQueue,
        isQueuePausedRef,
        isProcessingQueueRef,
        updateChainInProgress,
        setIsRetrying: () => {},
        setStreamingAgents: () => {},
      })

    streamStatus = 'streaming'

    // Abort run A
    abortA.abort()
    expect(chainInProgress).toBe(false) // Lock released immediately!
    expect(canProcessQueue).toBe(true)
    expect(sharedStreamRefs.state.wasAbortedByUser).toBe(true)

    // === RUN B starts immediately (before A's client.run() resolves) ===
    chainInProgress = true
    canProcessQueue = false

    let messagesB: ChatMessage[] = [
      {
        id: 'ai-run-b',
        variant: 'ai',
        content: '',
        blocks: [],
        timestamp: 'now',
      },
    ]
    const timerB = createMockTimerController()

    // Run B's setupStreamingContext calls sharedStreamRefs.reset(),
    // which clears wasAbortedByUser. This is the key race condition.
    const { updater: updaterB, abortController: abortB } =
      setupStreamingContext({
        aiMessageId: 'ai-run-b',
        timerController: timerB,
        setMessages: (fn: any) => {
          messagesB = fn(messagesB)
        },
        streamRefs: sharedStreamRefs,
        setStreamStatus,
        setCanProcessQueue,
        isQueuePausedRef,
        isProcessingQueueRef,
        updateChainInProgress,
        setIsRetrying: () => {},
        setStreamingAgents: () => {},
      })

    // After B starts, shared streamRefs.wasAbortedByUser is reset to false.
    // This is why we use per-run abortController.signal.aborted instead.
    expect(sharedStreamRefs.state.wasAbortedByUser).toBe(false)

    // Now run A's client.run() resolves (after B has already started and reset shared state).
    // handleRunCompletion uses the per-run wasAbortedByUser boolean (from abortA.signal.aborted),
    // NOT the shared streamRefs, so it correctly knows A was aborted.
    const runStateA: RunState = {
      traceSessionId: 'trace-test-a',
      sessionState: {
        id: 'session-abc',
        messages: [
          { role: 'user', content: 'first message' },
          { role: 'assistant', content: 'partial response before cancel' },
        ],
      } as any,
      output: { type: 'lastMessage' as const, value: [] },
    }
    previousRunState = runStateA

    handleRunCompletion({
      runState: runStateA,
      actualCredits: undefined,
      timerController: timerA,
      updater: updaterA,
      aiMessageId: 'ai-run-a',
      wasAbortedByUser: abortA.signal.aborted, // per-run flag, not shared state
      setStreamStatus,
      setCanProcessQueue,
      updateChainInProgress,
      isProcessingQueueRef,
      isQueuePausedRef,
    })

    // handleRunCompletion for aborted run A should be a no-op
    // (it should NOT interfere with run B's chain lock)
    expect(chainInProgress).toBe(true) // Still true from run B!

    // Simulate run B completing normally
    const runStateB: RunState = {
      traceSessionId: 'trace-test-b',
      sessionState: {
        id: 'session-abc',
        messages: [
          { role: 'user', content: 'first message' },
          { role: 'assistant', content: 'partial response before cancel' },
          { role: 'user', content: 'second message' },
          { role: 'assistant', content: 'full response to second message' },
        ],
      } as any,
      output: {
        type: 'lastMessage' as const,
        value: [{ type: 'text' as const, text: 'full response' }],
      },
    }
    previousRunState = runStateB

    handleRunCompletion({
      runState: runStateB,
      actualCredits: 5,
      timerController: timerB,
      updater: updaterB,
      aiMessageId: 'ai-run-b',
      wasAbortedByUser: abortB.signal.aborted, // per-run flag: false (B was not aborted)
      setStreamStatus,
      setCanProcessQueue,
      updateChainInProgress,
      isProcessingQueueRef,
      isQueuePausedRef,
    })

    // Final state: run B completed normally
    expect(previousRunState!.sessionState as any).toEqual({
      id: 'session-abc',
      messages: [
        { role: 'user', content: 'first message' },
        { role: 'assistant', content: 'partial response before cancel' },
        { role: 'user', content: 'second message' },
        { role: 'assistant', content: 'full response to second message' },
      ],
    })
    expect(chainInProgress).toBe(false)
    expect(canProcessQueue).toBe(true)
  })
})

/**
 * Tests for early return queue state reset in sendMessage.
 * These test the resetEarlyReturnState helper used across multiple early return paths:
 * - prepareUserMessage exception
 * - validation failure (success: false)
 * - validation exception
 */
describe('resetEarlyReturnState', () => {
  describe('prepareUserMessage exception path', () => {
    test('resets chain in progress to false', () => {
      let chainInProgress = true

      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: () => {},
      })

      expect(chainInProgress).toBe(false)
    })

    test('sets canProcessQueue to true when queue is not paused', () => {
      let canProcessQueue = false
      const isQueuePausedRef = { current: false }

      resetEarlyReturnState({
        updateChainInProgress: () => {},
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isQueuePausedRef,
      })

      expect(canProcessQueue).toBe(true)
    })

    test('sets canProcessQueue to false when queue is paused', () => {
      let canProcessQueue = true
      const isQueuePausedRef = { current: true }

      resetEarlyReturnState({
        updateChainInProgress: () => {},
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isQueuePausedRef,
      })

      expect(canProcessQueue).toBe(false)
    })

    test('resets isProcessingQueueRef to false', () => {
      const isProcessingQueueRef = { current: true }

      resetEarlyReturnState({
        updateChainInProgress: () => {},
        setCanProcessQueue: () => {},
        isProcessingQueueRef,
      })

      expect(isProcessingQueueRef.current).toBe(false)
    })

    test('handles missing isProcessingQueueRef gracefully', () => {
      // Should not throw when isProcessingQueueRef is undefined
      expect(() => {
        resetEarlyReturnState({
          updateChainInProgress: () => {},
          setCanProcessQueue: () => {},
        })
      }).not.toThrow()
    })

    test('handles missing isQueuePausedRef gracefully (defaults to canProcessQueue=true)', () => {
      let canProcessQueue = false

      resetEarlyReturnState({
        updateChainInProgress: () => {},
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        // No isQueuePausedRef - should default to !undefined = true
      })

      expect(canProcessQueue).toBe(true)
    })
  })

  describe('validation failure path (success: false)', () => {
    test('resets all queue state correctly when processing queued message', () => {
      let chainInProgress = true
      let canProcessQueue = false
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: false }

      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      expect(chainInProgress).toBe(false)
      expect(canProcessQueue).toBe(true)
      expect(isProcessingQueueRef.current).toBe(false)
    })

    test('respects queue paused state after validation failure', () => {
      let chainInProgress = true
      let canProcessQueue = true
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: true }

      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      expect(chainInProgress).toBe(false)
      expect(canProcessQueue).toBe(false) // Queue was paused, should stay paused
      expect(isProcessingQueueRef.current).toBe(false)
    })
  })

  describe('validation exception path', () => {
    test('resets all queue state correctly when validation throws', () => {
      let chainInProgress = true
      let canProcessQueue = false
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: false }

      // Simulating what happens after catching validation exception
      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      expect(chainInProgress).toBe(false)
      expect(canProcessQueue).toBe(true)
      expect(isProcessingQueueRef.current).toBe(false)
    })

    test('preserves queue pause state when validation throws', () => {
      let canProcessQueue = true
      const isQueuePausedRef = { current: true }
      const isProcessingQueueRef = { current: true }

      resetEarlyReturnState({
        updateChainInProgress: () => {},
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      // Queue was explicitly paused before, should remain paused after error
      expect(canProcessQueue).toBe(false)
      // But processing lock should be released to allow manual resume
      expect(isProcessingQueueRef.current).toBe(false)
    })
  })

  describe('complete early return scenarios', () => {
    test('queue can process next message after prepareUserMessage exception', () => {
      // Scenario: Message was being processed from queue, prepareUserMessage throws
      let chainInProgress = true
      let canProcessQueue = false
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: false }

      // After exception, reset is called
      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      // Queue should be able to process next message
      expect(chainInProgress).toBe(false)
      expect(canProcessQueue).toBe(true)
      expect(isProcessingQueueRef.current).toBe(false)
    })

    test('queue can process next message after validation returns success=false', () => {
      // Scenario: Message was being processed, validation returns failure
      let chainInProgress = true
      let canProcessQueue = false
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: false }

      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      // All locks released, queue can continue
      expect(chainInProgress).toBe(false)
      expect(canProcessQueue).toBe(true)
      expect(isProcessingQueueRef.current).toBe(false)
    })

    test('queue can process next message after validation throws exception', () => {
      // Scenario: Message was being processed, validation throws
      let chainInProgress = true
      let canProcessQueue = false
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: false }

      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      // All locks released, queue can continue
      expect(chainInProgress).toBe(false)
      expect(canProcessQueue).toBe(true)
      expect(isProcessingQueueRef.current).toBe(false)
    })

    test('queue remains blocked after error if user had paused it', () => {
      // Scenario: User paused queue, then an error occurred
      // Queue should remain paused after error recovery
      let chainInProgress = true
      let canProcessQueue = true
      const isProcessingQueueRef = { current: true }
      const isQueuePausedRef = { current: true } // User explicitly paused

      resetEarlyReturnState({
        updateChainInProgress: (value) => {
          chainInProgress = value
        },
        setCanProcessQueue: (can) => {
          canProcessQueue = can
        },
        isProcessingQueueRef,
        isQueuePausedRef,
      })

      // Chain is no longer in progress
      expect(chainInProgress).toBe(false)
      // But queue should remain blocked because user paused it
      expect(canProcessQueue).toBe(false)
      // Processing lock is released though
      expect(isProcessingQueueRef.current).toBe(false)
    })
  })
})

describe('freebuff gate errors', () => {
  const makeUpdater = (messages: ChatMessage[]) => {
    const updater = createBatchedMessageUpdater('ai-1', (fn: any) => {
      const next = fn(messages)
      messages.length = 0
      messages.push(...next)
    })
    return updater
  }

  const baseMessage = (): ChatMessage[] => [
    {
      id: 'ai-1',
      variant: 'ai',
      content: '',
      blocks: [],
      timestamp: 'now',
    },
  ]

  const gateError = (kind: string, statusCode: number) => ({
    error: kind,
    statusCode,
    message: 'server said so',
  })

  test('handleRunError maps 409 session_superseded to the restart-required message', () => {
    const messages = baseMessage()
    const updater = makeUpdater(messages)
    handleRunError({
      error: gateError('session_superseded', 409),
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })
    updater.flush()
    expect(messages[0].userError).toContain('released or taken over by another instance')
  })

  test('handleRunError explains a 410 session_expired that stops a run partway', () => {
    const messages = baseMessage()
    const updater = makeUpdater(messages)
    handleRunError({
      error: gateError('session_expired', 410),
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })
    updater.flush()
    // Chat-first Freebuff has no session-ended banner: without this line the
    // turn (e.g. one resumed by an ask_user answer) just stopped silently.
    expect(messages[0].userError).toBe(
      'Your free session ended, so the agent stopped here. Send a message to start a new session and continue.',
    )
  })

  test('handleRunError explains a 428 waiting_room_required that stops a run partway', () => {
    const messages = baseMessage()
    const updater = makeUpdater(messages)
    handleRunError({
      error: gateError('waiting_room_required', 428),
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
      hasReceivedContent: true,
    })
    updater.flush()
    expect(messages[0].userError).toContain('Your free session ended')
    expect(messages[0].userError).toContain('Send a message to start a new session')
  })

  test('handleRunError maps 429 waiting_room_queued to the session-pending message', () => {
    const messages = baseMessage()
    const updater = makeUpdater(messages)
    handleRunError({
      error: gateError('waiting_room_queued', 429),
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })
    updater.flush()
    expect(messages[0].userError).toContain('still being set up')
  })

  test('handleRunError ignores gate-shaped errors with non-matching status code', () => {
    // An error body with error: 'session_superseded' but a 500 status should
    // NOT be classified as a gate error (prevents generic 5xx from mimicking
    // the structured gate responses).
    const messages = baseMessage()
    const updater = makeUpdater(messages)
    const err = Object.assign(new Error('oops'), {
      error: 'session_superseded',
      statusCode: 500,
    })
    handleRunError({
      error: err,
      timerController: createMockTimerController(),
      updater,
      setIsRetrying: () => {},
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })
    updater.flush()
    expect(messages[0].userError).toBe('oops')
    expect(messages[0].userError).not.toContain('took over')
  })

  test('handleRunCompletion with gate error output routes through the gate handler', () => {
    const messages = baseMessage()
    const updater = makeUpdater(messages)
    const runState: RunState = {
      traceSessionId: 'trace-test',
      sessionState: undefined as any,
      output: {
        type: 'error',
        message: 'server said so',
        error: 'session_expired',
        statusCode: 410,
      } as any,
    }
    handleRunCompletion({
      runState,
      actualCredits: undefined,
      timerController: createMockTimerController(),
      updater,
      aiMessageId: 'ai-1',
      wasAbortedByUser: false,
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })
    updater.flush()
    // Routed via the gate handler (its own copy) rather than the generic
    // error path (which would set a userError from the message).
    expect(messages[0].userError).toContain('Your free session ended')
    expect(messages[0].userError).not.toContain('server said so')
  })

  const runCompletionWith = (output: Record<string, unknown>) => {
    const messages = baseMessage()
    const updater = makeUpdater(messages)
    handleRunCompletion({
      runState: {
        traceSessionId: 'trace-test',
        sessionState: undefined as any,
        output: output as any,
      },
      actualCredits: undefined,
      timerController: createMockTimerController(),
      updater,
      aiMessageId: 'ai-1',
      wasAbortedByUser: false,
      setStreamStatus: () => {},
      setCanProcessQueue: () => {},
      updateChainInProgress: () => {},
    })
    updater.flush()
    return messages
  }

  describe('model_unavailable', () => {
    let sessionSpies: Array<ReturnType<typeof spyOn>> = []
    beforeEach(() => {
      sessionSpies = [
        spyOn(freebuffSession, 'markFreebuffSessionEnded'),
        spyOn(freebuffSession, 'markFreebuffSessionSuperseded'),
        spyOn(freebuffSession, 'refreshFreebuffSession').mockResolvedValue(
          undefined,
        ),
      ]
    })
    afterEach(() => {
      for (const spy of sessionSpies) spy.mockRestore()
    })

    test('handleRunCompletion shows the server message and keeps the session', () => {
      const serverMessage =
        'DeepSeek V4 Pro has been withdrawn from Freebuff. Switch to GLM 5.3 Flash to continue.'
      const messages = runCompletionWith({
        type: 'error',
        message: serverMessage,
        error: 'model_unavailable',
        statusCode: 410,
      })
      expect(messages[0].userError).toBe(serverMessage)
      expect(messages[0].isComplete).toBe(true)
      for (const spy of sessionSpies) expect(spy).not.toHaveBeenCalled()
    })

    test('a session-ending code still ends the session (spy control)', () => {
      runCompletionWith({
        type: 'error',
        message: 'server said so',
        error: 'session_expired',
        statusCode: 410,
      })
      expect(sessionSpies[0]).toHaveBeenCalledTimes(1)
    })

    test('handleRunError falls back to a default when the server sent no message', () => {
      const messages = baseMessage()
      const updater = makeUpdater(messages)
      handleRunError({
        error: Object.assign(new Error(''), {
          error: 'model_unavailable',
          statusCode: 410,
        }),
        timerController: createMockTimerController(),
        updater,
        setIsRetrying: () => {},
        setStreamStatus: () => {},
        setCanProcessQueue: () => {},
        updateChainInProgress: () => {},
      })
      updater.flush()
      expect(messages[0].userError).toBe(FREEBUFF_MODEL_UNAVAILABLE_MESSAGE)
      for (const spy of sessionSpies) expect(spy).not.toHaveBeenCalled()
    })
  })
  // The run output the SDK resolves for each real `/api/v1/chat/completions`
  // refusal: `{error, message}` JSON parsed into `error` / `message`, plus the
  // HTTP status as `statusCode` (absent for an in-band SSE error chunk).
  describe('session_superseded and model_at_capacity (real server shapes)', () => {
    let ended: ReturnType<typeof spyOn>
    let superseded: ReturnType<typeof spyOn>
    beforeEach(() => {
      ended = spyOn(freebuffSession, 'markFreebuffSessionEnded')
      superseded = spyOn(freebuffSession, 'markFreebuffSessionSuperseded')
    })
    afterEach(() => {
      ended.mockRestore()
      superseded.mockRestore()
    })

    test('a refunded start shows the server message, suggests /model, and ends the session', () => {
      // _post.ts, when beginDesktopStart answers 'refunded' (CLI claims ride
      // the same multi-session path since #4017).
      const serverMessage =
        'This model purchase was refunded. Start a new session to try again.'
      const messages = runCompletionWith({
        type: 'error',
        message: serverMessage,
        error: 'session_superseded',
        statusCode: 409,
      })
      expect(messages[0].userError).toBe(
        `${serverMessage} ${FREEBUFF_REFUNDED_START_HINT}`,
      )
      expect(messages[0].userError).toContain('/model')
      expect(messages[0].userError).not.toContain('taken over')
      expect(messages[0].userError).not.toContain('Restart Freebuff')
      expect(messages[0].isComplete).toBe(true)
      // `ended`, not the terminal `superseded`: the next send admits anew.
      expect(ended).toHaveBeenCalledTimes(1)
      expect(superseded).not.toHaveBeenCalled()
    })

    test('an hour closed before the request started relays the server message and ends the session', () => {
      // RefundAdmissionClosedError, answered as 409 session_superseded.
      const serverMessage =
        'Your session ended before this request started. Send your message again to start a new one.'
      const messages = runCompletionWith({
        type: 'error',
        message: serverMessage,
        error: 'session_superseded',
        statusCode: 409,
      })
      expect(messages[0].userError).toBe(serverMessage)
      expect(ended).toHaveBeenCalledTimes(1)
      expect(superseded).not.toHaveBeenCalled()
    })

    test('a real takeover keeps the takeover message and terminal state', () => {
      // checkSessionAdmissible in public-api.ts.
      const messages = runCompletionWith({
        type: 'error',
        message:
          'Another instance of freebuff has taken over this session. Only one instance per account is allowed.',
        error: 'session_superseded',
        statusCode: 409,
      })
      expect(messages[0].userError).toContain(
        'released or taken over by another instance',
      )
      expect(superseded).toHaveBeenCalledTimes(1)
      expect(ended).not.toHaveBeenCalled()
    })

    test('a 503 model_at_capacity is shown as-is and leaves the session alone', () => {
      // ModelAtCapacityError: 503 {error:'model_at_capacity', message} + Retry-After.
      const serverMessage =
        'Space Bunny is at capacity right now. Please try again in a few minutes or pick another model.'
      const messages = runCompletionWith({
        type: 'error',
        message: serverMessage,
        error: 'model_at_capacity',
        statusCode: 503,
      })
      expect(messages[0].userError).toBe(serverMessage)
      expect(ended).not.toHaveBeenCalled()
      expect(superseded).not.toHaveBeenCalled()
    })

    test('an in-band model_at_capacity chunk is shown as-is and leaves the session alone', () => {
      // modelAtCapacityChunk: `data: {error:{message, code:'model_at_capacity',
      // type:'capacity_error'}}` after SSE headers, so no HTTP status.
      const serverMessage =
        'Space Bunny is at capacity right now. Please try again in a few minutes or pick another model.'
      const messages = runCompletionWith({
        type: 'error',
        message: serverMessage,
        error: 'model_at_capacity',
      })
      expect(messages[0].userError).toBe(serverMessage)
      expect(ended).not.toHaveBeenCalled()
      expect(superseded).not.toHaveBeenCalled()
    })
  })
})

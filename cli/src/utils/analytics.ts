import {
  createPostHogClient,
  type AnalyticsClientWithIdentify,
  type PostHogClientOptions,
} from '@codebuff/common/analytics-core'
import {
  env as defaultEnv,
  IS_PROD as defaultIsProd,
  DEBUG_ANALYTICS,
} from '@codebuff/common/env'
import { shouldTrackAnalyticsEvent } from '@codebuff/common/util/analytics-sampling'
import { shouldMirrorAnalyticsEvent } from '@codebuff/common/util/log-mirror'

import {
  getOrCreatePersistentAnonymousId,
  rotatePersistentAnonymousId,
} from './anonymous-id'
import { enqueueClientLog as defaultEnqueueClientLog } from './log-shipper'

import { AnalyticsEvent } from '@codebuff/common/constants/analytics-events'

import type { LogRecordInput } from '@codebuff/common/schemas/logs'

// Re-export types from core for backwards compatibility
export type { AnalyticsClientWithIdentify as AnalyticsClient } from '@codebuff/common/analytics-core'

export enum AnalyticsErrorStage {
  Init = 'init',
  Track = 'track',
  Identify = 'identify',
  Flush = 'flush',
  CaptureException = 'captureException',
}

type AnalyticsErrorContext = {
  stage: AnalyticsErrorStage
} & Record<string, unknown>

type AnalyticsErrorLogger = (
  error: unknown,
  context: AnalyticsErrorContext,
) => void

type ResolvedAnalyticsDeps = {
  env: AnalyticsDeps['env']
  isProd: boolean
  createClient: AnalyticsDeps['createClient']
  generateAnonymousId: NonNullable<AnalyticsDeps['generateAnonymousId']>
  rotateAnonymousId: NonNullable<AnalyticsDeps['rotateAnonymousId']>
  enqueueClientLog: NonNullable<AnalyticsDeps['enqueueClientLog']>
}

/** Dependencies that can be injected for testing */
export interface AnalyticsDeps {
  env: {
    NEXT_PUBLIC_POSTHOG_API_KEY?: string
    NEXT_PUBLIC_POSTHOG_HOST_URL?: string
  }
  isProd: boolean
  createClient: (
    apiKey: string,
    options: PostHogClientOptions,
  ) => AnalyticsClientWithIdentify
  generateAnonymousId?: () => string
  rotateAnonymousId?: () => string
  enqueueClientLog?: (record: LogRecordInput) => void
}

// Anonymous ID used before user identification (for PostHog alias)
let anonymousId: string | undefined
// Real user ID after identification
let currentUserId: string | undefined
let client: AnalyticsClientWithIdentify | undefined
let initializationState: 'not_started' | 'ready' | 'failed' = 'not_started'

// Store injected dependencies (for testing)
let injectedDeps: AnalyticsDeps | undefined

function resolveDeps(): ResolvedAnalyticsDeps {
  return {
    env: injectedDeps?.env ?? defaultEnv,
    isProd: injectedDeps?.isProd ?? defaultIsProd,
    createClient: injectedDeps?.createClient ?? createPostHogClient,
    generateAnonymousId:
      injectedDeps?.generateAnonymousId ?? getOrCreatePersistentAnonymousId,
    rotateAnonymousId:
      injectedDeps?.rotateAnonymousId ?? rotatePersistentAnonymousId,
    enqueueClientLog: injectedDeps?.enqueueClientLog ?? defaultEnqueueClientLog,
  }
}

let loggerModulePromise: Promise<{
  logger: { debug: (data: any, msg?: string, ...args: any[]) => void }
}> | null = null

const loadLogger = () => {
  if (!loggerModulePromise) {
    loggerModulePromise = import('./logger')
  }
  return loggerModulePromise
}

function logAnalyticsDebug(message: string, data: Record<string, unknown>) {
  if (!DEBUG_ANALYTICS) {
    return
  }
  loadLogger()
    .then(({ logger }) => {
      logger.debug(data, message)
    })
    .catch((error) => {
      try {
        console.debug(message, data)
      } catch {
        // Ignore console errors in restricted environments
      }
      // Log the error to help diagnose logger issues in debug mode
      console.debug('Failed to load logger for analytics:', error)
    })
}

/** Get current distinct ID (real user ID if identified, otherwise anonymous ID) */
function getDistinctId(): string | undefined {
  return currentUserId ?? anonymousId
}

/** Sign-out: stop sending as the signed-out user and start a new anonymous
 *  person, so the next account's pre-login events never join the old one. */
export function resetAnalyticsIdentity() {
  currentUserId = undefined
  identified = false
  anonymousId = resolveDeps().rotateAnonymousId()
}

/** Reset analytics state - for testing only */
export function resetAnalyticsState(deps?: AnalyticsDeps) {
  anonymousId = undefined
  currentUserId = undefined
  client = undefined
  initializationState = 'not_started'
  injectedDeps = deps
  identified = false
}

export let identified: boolean = false
let analyticsErrorLogger: AnalyticsErrorLogger | undefined

export function setAnalyticsErrorLogger(loggerFn: AnalyticsErrorLogger) {
  analyticsErrorLogger = loggerFn
}

function logAnalyticsError(error: unknown, context: AnalyticsErrorContext) {
  try {
    analyticsErrorLogger?.(error, context)
  } catch {
    // Never throw from error reporting
  }
}

export function initAnalytics() {
  const { env, isProd, createClient, generateAnonymousId } = resolveDeps()
  client = undefined

  if (!env.NEXT_PUBLIC_POSTHOG_API_KEY || !env.NEXT_PUBLIC_POSTHOG_HOST_URL) {
    initializationState = 'failed'
    const error = new Error(
      'NEXT_PUBLIC_POSTHOG_API_KEY or NEXT_PUBLIC_POSTHOG_HOST_URL is not set',
    )
    logAnalyticsError(error, {
      stage: AnalyticsErrorStage.Init,
      missingEnv: true,
    })
    throw error
  }

  // Generate anonymous ID for pre-login tracking
  // PostHog will merge this with the real user ID via alias() when user logs in
  anonymousId = generateAnonymousId()
  identified = false

  try {
    client = createClient(env.NEXT_PUBLIC_POSTHOG_API_KEY, {
      host: env.NEXT_PUBLIC_POSTHOG_HOST_URL,
      enableExceptionAutocapture: isProd,
    })
    initializationState = 'ready'
  } catch (error) {
    initializationState = 'failed'
    logAnalyticsError(error, { stage: AnalyticsErrorStage.Init })
    throw error
  }
}

export async function flushAnalytics() {
  if (!client) {
    return
  }
  try {
    await client.flush()
  } catch (error) {
    // Silently handle PostHog network errors - don't log to console or logger
    // This prevents PostHog errors from cluttering the user's console
    logAnalyticsError(error, { stage: AnalyticsErrorStage.Flush })
  }
}

export function trackEvent(
  event: AnalyticsEvent,
  properties?: Record<string, any>,
): boolean {
  const { isProd, generateAnonymousId, enqueueClientLog } = resolveDeps()
  let distinctId = getDistinctId()

  if (!client) {
    if (initializationState === 'failed') {
      if (!distinctId) {
        try {
          anonymousId = generateAnonymousId()
          distinctId = anonymousId
        } catch {
          return false
        }
      }
    } else if (isProd) {
      const error = new Error('Analytics client not initialized')
      logAnalyticsError(error, {
        stage: AnalyticsErrorStage.Track,
        event,
        properties,
      })
      throw error
    } else {
      return false
    }
  }

  if (!distinctId) {
    // This shouldn't happen if initAnalytics was called, but handle gracefully
    return false
  }

  if (!isProd) {
    if (DEBUG_ANALYTICS) {
      logAnalyticsDebug(`[analytics] ${event}`, {
        event,
        properties,
        distinctId,
      })
    }
    return false
  }

  if (!shouldTrackAnalyticsEvent({ event, distinctId, properties })) {
    return false
  }

  if (client) {
    try {
      client.capture({
        distinctId,
        event,
        properties,
      })
    } catch (error) {
      logAnalyticsError(error, {
        stage: AnalyticsErrorStage.Track,
        event,
        properties,
      })
    }
  }

  // Mirror analytics events into the Axiom logs sink too (PostHog stays the
  // product-analytics source of truth). The shipper batches and ships even
  // before login (anonymously), so pre-auth events like app_launched reach
  // Axiom — making install→login funnels queryable in APL. We correlate on the
  // anonymous/run id so pre- and post-login events join.
  if (shouldMirrorAnalyticsEvent(event)) {
    try {
      enqueueClientLog({
        level: 'info',
        event,
        message: event,
        client_session_id: anonymousId ?? currentUserId,
        data: properties,
      })
      return true
    } catch {
      // Best-effort mirror; never let it affect analytics or the app.
    }
  }
  return false
}

export function identifyUser(userId: string, properties?: Record<string, any>) {
  if (!client) {
    if (initializationState === 'failed') {
      currentUserId = userId
      identified = true
      return
    }
    const error = new Error('Analytics client not initialized')
    logAnalyticsError(error, {
      stage: AnalyticsErrorStage.Identify,
      properties,
    })
    throw error
  }

  const { isProd } = resolveDeps()
  const previousAnonymousId = anonymousId

  // Store the real user ID for future events
  currentUserId = userId
  identified = true

  if (!isProd) {
    if (DEBUG_ANALYTICS) {
      logAnalyticsDebug('[analytics] user identified', {
        userId,
        previousAnonymousId,
        properties,
      })
    }
    return
  }

  try {
    // If we had an anonymous ID, alias it FIRST to the real user ID
    // This must be called BEFORE identify to properly merge the event histories
    // See: https://posthog.com/docs/libraries/node
    if (previousAnonymousId) {
      client.alias({
        distinctId: userId,
        alias: previousAnonymousId,
      })
    }

    // Then identify the user with their properties
    client.identify({
      distinctId: userId,
      properties,
    })
  } catch (error) {
    logAnalyticsError(error, {
      stage: AnalyticsErrorStage.Identify,
      properties,
    })
  }
}

export function logError(
  error: any,
  userId?: string,
  properties?: Record<string, any>,
) {
  if (!client) {
    return
  }

  try {
    client.captureException(
      error,
      userId ?? currentUserId ?? 'unknown',
      properties,
    )
  } catch (postHogError) {
    // Silently handle PostHog errors - don't log them to console
    // This prevents PostHog connection issues from cluttering the user's console
    logAnalyticsError(postHogError, {
      stage: AnalyticsErrorStage.CaptureException,
      properties,
    })
  }
}

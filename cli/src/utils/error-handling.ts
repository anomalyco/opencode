import {
  CODEBUFF_OWN_CREDITS_ERROR_PATTERN,
  FREEBUFF_PROMPT_POLICY_REFUSED_ERROR_CODE,
  FREEBUFF_PROVIDER_USAGE_ERROR_PATTERN,
  FREEBUFF_TURN_SPEND_LIMIT_ERROR_CODE,
  FREEBUFF_TURN_SPEND_LIMIT_MESSAGE,
} from '@codebuff/common/constants/freebuff-errors'
import { extractApiErrorDetails } from '@codebuff/common/util/error'
import { formatFreebuffHardBlockedPrivacySignals } from '@codebuff/common/util/freebuff-privacy'
import { getFreebuffGateCode } from '@codebuff/common/types/freebuff-session'

import type { ChatMessage } from '../types/chat'
import type {
  FreebuffCountryBlockReason,
  FreebuffGateCode,
  FreebuffIpPrivacySignal,
} from '@codebuff/common/types/freebuff-session'


// Normalize unknown errors to a user-facing string.
const extractErrorMessage = (error: unknown, fallback: string): string => {
  if (typeof error === 'string') {
    return error
  }
  if (error instanceof Error && error.message) {
    return error.message + (error.stack ? `\n\n${error.stack}` : '')
  }
  if (error && typeof error === 'object' && 'message' in error) {
    const candidate = (error as { message: unknown }).message
    if (typeof candidate === 'string' && candidate.length > 0) {
      return candidate
    }
  }
  return fallback
}

/**
 * Check if an error indicates free mode is not available in the user's country.
 * Standardized on statusCode === 403 + error === 'free_mode_unavailable'.
 */
export const isFreeModeUnavailableError = (error: unknown): boolean => {
  const details = getCliApiErrorDetails(error)
  return (
    details.statusCode === 403 &&
    details.errorCode === 'free_mode_unavailable'
  )
}

const getTopLevelApiErrorDetails = (
  error: unknown,
): {
  statusCode?: number
  errorCode?: string
  message?: string
  countryCode?: string
  countryBlockReason?: string
  ipPrivacySignals?: string[]
} => {
  if (!error || typeof error !== 'object') return {}
  const statusCode = (error as { statusCode?: unknown }).statusCode
  const status = (error as { status?: unknown }).status
  const errorCode = (error as { error?: unknown }).error
  const message = (error as { message?: unknown }).message
  const countryCode = (error as { countryCode?: unknown }).countryCode
  const countryBlockReason = (error as { countryBlockReason?: unknown })
    .countryBlockReason
  const ipPrivacySignals = (error as { ipPrivacySignals?: unknown })
    .ipPrivacySignals
  const resolvedStatusCode =
    typeof statusCode === 'number'
      ? statusCode
      : typeof status === 'number'
        ? status
        : undefined

  return {
    ...(resolvedStatusCode !== undefined && { statusCode: resolvedStatusCode }),
    ...(typeof errorCode === 'string' && { errorCode }),
    ...(typeof message === 'string' && message.length > 0 && { message }),
    ...(typeof countryCode === 'string' &&
      countryCode.length > 0 && { countryCode }),
    ...(typeof countryBlockReason === 'string' && { countryBlockReason }),
    ...(Array.isArray(ipPrivacySignals) && {
      ipPrivacySignals: ipPrivacySignals.filter(
        (signal): signal is string => typeof signal === 'string',
      ),
    }),
  }
}

/**
 * The server refused the message under the usage policy before any model saw
 * it. Final: the same text is refused again and counts again, so the client
 * never sends a copy of it on its own.
 */
export const isPromptPolicyRefusal = (error: unknown): boolean =>
  getCliApiErrorDetails(error).errorCode ===
  FREEBUFF_PROMPT_POLICY_REFUSED_ERROR_CODE

const getCliApiErrorDetails = (error: unknown) => {
  const parsed = extractApiErrorDetails(error)
  const topLevel = getTopLevelApiErrorDetails(error)

  return {
    statusCode: topLevel.statusCode ?? parsed.statusCode,
    errorCode: topLevel.errorCode ?? parsed.errorCode,
    // Prefer responseBody messages over top-level HTTP status text.
    message: parsed.message ?? topLevel.message,
    countryCode: topLevel.countryCode ?? parsed.countryCode,
    countryBlockReason:
      topLevel.countryBlockReason ?? parsed.countryBlockReason,
    ipPrivacySignals: topLevel.ipPrivacySignals ?? parsed.ipPrivacySignals,
  }
}

/** What a failed event turn shows. A usage-policy refusal counts as a strike,
 *  so the server's own words are shown, marked as not the user's message. */
export const getWakeFailureMessage = (error: unknown): string => {
  const message = isPromptPolicyRefusal(error)
    ? getCliApiErrorDetails(error).message?.trim()
    : undefined
  return message
    ? `Automatic turn for a finished background command: ${message}`
    : WAKE_TURN_FAILED_MESSAGE
}

export const getFreebuffRateLimitErrorMessage = (
  error: unknown,
): string | null => {
  const details = getCliApiErrorDetails(error)
  if (details.statusCode !== 429) return null
  if (details.errorCode === 'free_mode_rate_limited') {
    // Our own rate limiter's message is already user-facing and includes the
    // retry countdown — show it verbatim.
    return details.message ?? FREEBUFF_RATE_LIMIT_MESSAGE
  }
  if (details.errorCode === FREEBUFF_TURN_SPEND_LIMIT_ERROR_CODE) {
    // The per-turn spend breaker. Its copy already says what happened and
    // what to do (send a new message); a rate-limit framing would be wrong.
    return details.message ?? FREEBUFF_TURN_SPEND_LIMIT_MESSAGE
  }
  // Other 429s (e.g. relayed upstream capacity errors) keep the branded
  // message but include the server detail so users aren't left guessing.
  // Only trust messages parsed from a server response body, or the curated
  // message on an agent-run output object — top-level messages on raw thrown
  // errors are HTTP status text or retry-wrapper noise.
  const isRunOutputObject =
    !!error &&
    typeof error === 'object' &&
    (error as { type?: unknown }).type === 'error'
  const detail =
    extractApiErrorDetails(error).message ??
    (isRunOutputObject ? details.message : undefined)
  if (detail && !/^too many requests\.?$/i.test(detail)) {
    return `${FREEBUFF_RATE_LIMIT_MESSAGE} (${detail})`
  }
  return FREEBUFF_RATE_LIMIT_MESSAGE
}

/**
 * Provider billing failures are an operator problem in Freebuff, not a reason
 * to send a free user to Codebuff's credit-purchase flow. Upstreams disagree
 * on the status (observed as both 401 and 402), so retain the status check but
 * also recognize the provider wording that can survive into an agent output.
 */
export const isFreebuffProviderUsageError = (error: unknown): boolean => {
  const details = getCliApiErrorDetails(error)
  const message = details.message ?? extractErrorMessage(error, '')
  // The user's own Codebuff balance, not our provider: leave it to the
  // out-of-credits flow.
  if (CODEBUFF_OWN_CREDITS_ERROR_PATTERN.test(message)) return false
  return (
    details.statusCode === 402 ||
    FREEBUFF_PROVIDER_USAGE_ERROR_PATTERN.test(message)
  )
}

export const getCountryBlockFromFreeModeError = (
  error: unknown,
): {
  countryCode: string
  countryBlockReason?: FreebuffCountryBlockReason
  ipPrivacySignals?: FreebuffIpPrivacySignal[]
} | null => {
  if (!isFreeModeUnavailableError(error)) return null
  const errorDetails = getCliApiErrorDetails(error)
  const countryCode =
    typeof errorDetails.countryCode === 'string' &&
    errorDetails.countryCode.length > 0
      ? errorDetails.countryCode
      : 'UNKNOWN'

  return {
    countryCode,
    countryBlockReason:
      typeof errorDetails.countryBlockReason === 'string'
        ? (errorDetails.countryBlockReason as FreebuffCountryBlockReason)
        : undefined,
    ipPrivacySignals: errorDetails.ipPrivacySignals as
      | FreebuffIpPrivacySignal[]
      | undefined,
  }
}

export const getFreeModeUnavailableErrorMessage = (
  error: unknown,
): string => {
  const details = getCliApiErrorDetails(error)
  const block = getCountryBlockFromFreeModeError(error)
  if (block?.countryBlockReason === 'anonymous_network') {
    return `Freebuff cannot be used from ${formatFreebuffHardBlockedPrivacySignals(
      block.ipPrivacySignals,
    )} traffic. Please disable it and try again.`
  }
  return details.message ?? FREE_MODE_UNAVAILABLE_MESSAGE
}

/**
 * The subset of the session gate the CLI has a recovery for. The codes and
 * their statuses come from FREEBUFF_GATE_CODES (the shared wire contract, see
 * docs/freebuff-session-admission.md); the narrowing is deliberate —
 * `session_limit_reached` is the Desktop concurrent-tab cap, and the CLI runs
 * one session per user, so it can never earn it and has no banner for it.
 *
 * The names keep their legacy waiting-room spelling for wire compatibility.
 */
export type FreebuffGateErrorKind = Exclude<
  FreebuffGateCode,
  'session_limit_reached'
>

export const getFreebuffGateErrorKind = (
  error: unknown,
): FreebuffGateErrorKind | null => {
  if (!error || typeof error !== 'object') return null
  const { error: errorCode, statusCode } = error as {
    error?: unknown
    statusCode?: unknown
  }
  if (typeof errorCode !== 'string') return null
  const code = getFreebuffGateCode({
    error: errorCode,
    statusCode: typeof statusCode === 'number' ? statusCode : undefined,
  })
  return code && code !== 'session_limit_reached' ? code : null
}

/**
 * What a `session_superseded` refusal actually means. The server sends that
 * one code for three different things, and only its message tells them apart:
 *  - a model start that failed and was REFUNDED ("This model purchase was
 *    refunded. ..."), usually because the model is busy or down;
 *  - an hour that had already closed when the request arrived ("Your session
 *    ended before this request started. ...", RefundAdmissionClosedError);
 *  - another instance TAKING OVER the session ("Another instance of freebuff
 *    has taken over this session. ...").
 * Only the last is a takeover. Desktop draws the same refund line
 * (isRefundedStart in freebuff-desktop's session-errors.ts). A message that
 * names neither keeps the takeover reading, as before.
 */
export type FreebuffSupersededReason =
  | 'refunded_start'
  | 'session_closed'
  | 'taken_over'

export const getFreebuffSupersededReason = (
  serverMessage: string | undefined,
): FreebuffSupersededReason => {
  const message = serverMessage ?? ''
  if (/refund/i.test(message)) return 'refunded_start'
  if (/ended before this request started/i.test(message)) return 'session_closed'
  return 'taken_over'
}

/** Appended to the server's refund message: retrying the same model may only
 *  fail again, so name the way out. */
export const FREEBUFF_REFUNDED_START_HINT =
  'The model may be busy or unavailable right now: send your message again to retry, or pick another model with /model.'

/** Event turns (`WakeSend`): the user wrote nothing, so there is nothing for
 *  them to send again, rephrase or retry. */
export const WAKE_TURN_FAILED_MESSAGE =
  'The automatic turn for a finished background command did not complete.'
export const WAKE_SESSION_ENDED_MESSAGE =
  'Your free session ended, so the automatic turn for a finished background command stopped here.'

export const FREEBUFF_RATE_LIMIT_MESSAGE =
  'Freebuff is temporarily busy. Please try again in a moment.'

/** Fallback for a `model_unavailable` gate refusal without a server message. */
export const FREEBUFF_MODEL_UNAVAILABLE_MESSAGE =
  'This model is no longer available in Freebuff. Pick another model with /model and send your message again.'

export const FREE_MODE_UNAVAILABLE_MESSAGE =
  'Freebuff is not available in your country.'

export const createErrorMessage = (
  error: unknown,
  aiMessageId: string,
): Partial<ChatMessage> => {
  const message = extractErrorMessage(error, 'Unknown error occurred')

  return {
    id: aiMessageId,
    content: `**Error:** ${message}`,
    blocks: undefined,
    isComplete: true,
  }
}

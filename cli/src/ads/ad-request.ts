/**
 * The one place an ad auction request is built.
 *
 * The rotating dock, the lazy inline slots and the partner rows all ask the
 * same route for an ad and differ only in which placement they name. They
 * used to differ in more than that by accident: the shared request fields --
 * the ad user agent, the device info, the message history, the dock arm --
 * lived inside `useGravityAd`'s closure, so a second caller was a second body,
 * free to omit one of them and be quietly mistargeted.
 */
import { WEBSITE_URL } from '@codebuff/sdk'
import { getAdUserAgent } from '@codebuff/common/util/ad-user-agent'
import { COMPOSER_INTENT_MAX_DRAFT_CHARS } from '@codebuff/common/ads/composer-intent-scheduler'

import { collectCliAdClientContext } from './ad-client-context'
import { getSessionDockArm } from '../hooks/use-dock-panel'
import { FREEBUFF_WEB_URL } from '../login/constants'
import { tryGetProjectRoot } from '../project-files'
import { useChatStore } from '../state/chat-store'
import {
  getAdDeviceInfo,
  getCliAdRequestUserAgent,
} from '../utils/ad-client-identity'
import { clientEnvironmentHeaders } from '../utils/client-environment'
import { getAuthToken } from '../utils/auth'
import { logger } from '../utils/logger'
import { cachedSponsoredCliCapability } from '../utils/sponsored-cli-capability'

import type { Message } from '@codebuff/sdk'
import type { AdProvider, AdSurface } from '../hooks/use-gravity-ad'

type AdMessage = {
  role: 'user' | 'assistant'
  content: string
  /**
   * The runtime's source tags on a USER-role message (COD-692), so the server
   * can tell what the developer typed (`USER_PROMPT`) from the user-role
   * messages the runtime injects itself (`STEP_PROMPT`, `TOOL_CALL_ERROR`).
   * Only these three are forwarded, and only the tag names: never more text.
   * The ad routes' schemas strip unknown keys, so an older server ignores it.
   */
  tags?: AdMessageTag[]
}

export const AD_MESSAGE_TAGS = [
  'USER_PROMPT',
  'STEP_PROMPT',
  'TOOL_CALL_ERROR',
] as const
type AdMessageTag = (typeof AD_MESSAGE_TAGS)[number]
const AD_MESSAGE_TAG_SET: ReadonlySet<string> = new Set(AD_MESSAGE_TAGS)

/** The runtime's tag on a prompt the host wrote (`promptIsContinuation`). In
 *  the CLI that is only a background wake, which nobody typed. */
const CONTINUATION_PROMPT_TAG = 'CONTINUATION_PROMPT'

/**
 * Drops wake prompts and the user-role messages the runtime injects into a
 * wake's turn (a tool-call error can quote program output, and as the newest
 * user-role message it would make the last typed one look new again). What
 * the user steers into that turn is theirs and stays.
 */
function withoutWakePrompts(messages: Message[]): Message[] {
  let inWakeTurn = false
  return messages.filter((message) => {
    if (message.role !== 'user') return true
    if (message.tags?.includes('USER_PROMPT'))
      inWakeTurn = message.tags.includes(CONTINUATION_PROMPT_TAG)
    return !inWakeTurn
  })
}

/**
 * Convert LLM message history to ad API format.
 * Includes only user and assistant messages.
 */
export const convertToAdMessages = (messages: Message[]): AdMessage[] => {
  const adMessages: AdMessage[] = withoutWakePrompts(messages)
    .filter(
      (message) => message.role === 'assistant' || message.role === 'user',
    )
    .filter(
      (message) =>
        !message.tags || !message.tags.includes('INSTRUCTIONS_PROMPT'),
    )
    .map((message) => {
      const tags =
        message.role === 'user'
          ? (message.tags ?? []).filter((tag): tag is AdMessageTag =>
              AD_MESSAGE_TAG_SET.has(tag),
            )
          : []
      return {
        role: message.role,
        content: message.content
          .filter((c) => c.type === 'text')
          .map((c) => c.text.trim())
          .filter((c) => c !== '')
          .join('\n\n')
          .trim(),
        ...(tags.length > 0 ? { tags } : {}),
      }
    })
    .filter((message) => message.content !== '')

  return adMessages
}

/**
 * The conversation as the auction sees it: the run state's history, plus the
 * latest user message from the UI when the run has not caught up to it yet.
 *
 * `runState.messageHistory` only gains a turn once the LLM has answered, and
 * the most valuable targeting signal is exactly the message that has just
 * been typed -- so the UI's copy is appended when the history does not
 * already contain it.
 */
function adMessagesForRequest(): AdMessage[] {
  const { runState, messages: uiMessages } = useChatStore.getState()
  const adMessages = convertToAdMessages(
    runState?.sessionState?.mainAgentState?.messageHistory ?? [],
  )
  const lastUIMessage = [...uiMessages]
    .reverse()
    .find((msg) => msg.variant === 'user')
  if (lastUIMessage?.content) {
    const lastAdUserMessage = [...adMessages]
      .reverse()
      .find((m) => m.role === 'user')
    if (
      !lastAdUserMessage ||
      !lastAdUserMessage.content.includes(lastUIMessage.content)
    ) {
      adMessages.push({
        role: 'user',
        content: `<user_message>${lastUIMessage.content}</user_message>`,
        // Typed in the UI this turn; the run has not recorded it yet.
        tags: ['USER_PROMPT'],
      })
    }
  }
  return adMessages
}

export interface AdAuctionRequest {
  url: string
  init: RequestInit
}

/**
 * Build one auction request, or `null` when this session cannot make one.
 *
 * `null` for a missing auth token only. Everything else on the request is
 * best-effort: a missing project root, an unresolved dock arm and an absent
 * trace context each simply omit their field, because the server's fallback
 * for each is better than no ad at all.
 */
export async function buildAdAuctionRequest(params: {
  /**
   * Omitted for a partner slot. `/api/v1/ads` accepts only the paid networks
   * here and answers anything else with a 400, and a partner request runs no
   * provider chain for it to choose between.
   */
  provider?: AdProvider
  surface?: AdSurface
  placementId?: string
  placementIds?: string[]
  /**
   * Whether this request may be routed to Freebuff Web's sponsored-capable
   * `/api/ads` when the project supports a sponsored run.
   *
   * FALSE FOR A PARTNER SLOT. That route resolves a placement against the
   * operator `ad_placement` table rather than the static registry, so a
   * partner id it has not been seeded with is refused -- and a partner slot
   * has no sponsored proposal to offer in the first place.
   */
  allowSponsoredRoute?: boolean
  /**
   * The composer draft, sent as the newest user message of a composer intent
   * request (`CLI-Intent`).
   */
  draft?: string
  /**
   * The other main slot already holds an ad-network ad (one ad on screen at
   * a time): the server may fill this request only from the network. Sent
   * only when true; an older server ignores it.
   */
  networkAdInView?: boolean
}): Promise<AdAuctionRequest | null> {
  const authToken = getAuthToken()
  if (!authToken) {
    logger.warn('[ads] No auth token available')
    return null
  }

  const { adTraceContext, chatSessionId } = useChatStore.getState()
  const projectRoot = params.allowSponsoredRoute ? tryGetProjectRoot() : null
  const capability = projectRoot
    ? await cachedSponsoredCliCapability(projectRoot)
    : null
  const capabilityRoute = capability !== null
  const dockArm = getSessionDockArm()
  const clientContext = collectCliAdClientContext()

  return {
    url: `${capabilityRoute ? FREEBUFF_WEB_URL : WEBSITE_URL}${capabilityRoute ? '/api/ads' : '/api/v1/ads'}`,
    init: {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${authToken}`,
        'User-Agent': getCliAdRequestUserAgent(),
        ...clientEnvironmentHeaders(),
      },
      body: JSON.stringify({
        ...(params.provider ? { provider: params.provider } : {}),
        messages: params.draft
          ? [
              ...adMessagesForRequest(),
              {
                role: 'user',
                content: params.draft.slice(-COMPOSER_INTENT_MAX_DRAFT_CHARS),
              },
            ]
          : adMessagesForRequest(),
        sessionId: chatSessionId,
        device: getAdDeviceInfo(),
        // Pointer ids to the last finished run's trace, never its text,
        // so a served ad can later be joined to the prompt behind it.
        ...(adTraceContext ? { traceContext: adTraceContext } : {}),
        ...(capability?.sponsoredCapability
          ? { sponsoredCapability: capability.sponsoredCapability }
          : {}),
        ...(capability
          ? { capabilityInspection: capability.capabilityInspection }
          : {}),
        ...(params.surface ? { surface: params.surface } : {}),
        ...(params.placementId ? { placementId: params.placementId } : {}),
        ...(params.placementIds?.length
          ? { placementIds: params.placementIds }
          : {}),
        // The ad request carries the shared ad user agent (getAdUserAgent).
        userAgent: getAdUserAgent(),
        // The dock arm THIS session cached (COD-457). Omitted until the
        // policy resolves, so the server falls back to its own assignment
        // rather than being handed a guess.
        ...(dockArm ? { cliDockArm: dockArm } : {}),
        ...(params.networkAdInView ? { networkAdInView: true } : {}),
        // Bucketed terminal/attention/session facts (COD-757), training
        // features only. Synchronous and total: `undefined` drops the key.
        ...(clientContext ? { clientContext } : {}),
      }),
    },
  }
}

import {
  QUICK_STATUS_PREVIOUS_MAX_CHARS,
  QUICK_STATUS_PROMPT_MAX_CHARS,
  type QuickStatusResponse,
} from '@codebuff/common/constants/quick-status'
import { isCloudCompactPrompt } from '@codebuff/common/desktop-cloud/compact'
import { WEBSITE_URL } from '@codebuff/sdk'
import { useSyncExternalStore } from 'react'

import { AI_MESSAGE_ID_PREFIX } from './ai-message-id'
import { getAuthToken } from './auth'
import { logger } from './logger'

import type { ChatMessage, ContentBlock } from '../types/chat'

/**
 * The quick status line (docs/freebuff-quick-status.md): one sentence on what
 * a turn is about to do, drawn as the first line of its reply about a second
 * after the send, from the same route Desktop's hosted workspace asks.
 *
 * Held in this process's memory only. It is never written to the chat's saved
 * messages, never part of the run state the next turn resumes from, and never
 * seen by the turn's model. It is drawn while the turn works and taken down
 * when the turn finishes, so a finished or restored turn shows only what the
 * model wrote.
 */

export const QUICK_STATUS_PATH = '/api/v1/cloud/quick-status'
/** Past this the turn's own output has usually started, and the line is no use. */
const REQUEST_TIMEOUT_MS = 6_000
/** Replies remembered, so a long session does not grow without bound. */
const MAX_REPLIES = 64

/** By reply message id. `null`: asked, and no line (yet, or ever). */
const lines = new Map<string, string | null>()
const listeners = new Set<() => void>()

const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

const notify = () => {
  for (const listener of listeners) listener()
}

/**
 * The words a send asks for its line with, or undefined when it asks for none.
 * Only a message the user sent to a Freebuff model asks: never an own-key
 * (BYOK) send, whose words are not ours to send to another model, nor a
 * sponsored run, an event (wake) turn or `/compact`.
 */
export function quickStatusPrompt(send: {
  content: string
  byok: boolean
  sponsored: boolean
  wake: boolean
}): string | undefined {
  if (send.byok || send.sponsored || send.wake) return undefined
  const prompt = send.content.trim()
  if (!prompt || isCloudCompactPrompt(send.content)) return undefined
  return prompt
}

/** The reply's own words have started: a root text block that is not thinking. */
export function replyStarted(blocks: readonly ContentBlock[] | undefined): boolean {
  return (blocks ?? []).some(
    (block) =>
      block.type === 'text' &&
      block.textType !== 'reasoning' &&
      block.content.trim() !== '',
  )
}

/**
 * The end of the chat's last reply, for the line's context: the trailing run
 * of its root text, as the transcript already holds it. Only a streamed reply
 * counts, not a bash result or a notice.
 */
export function lastReplyText(
  messages: readonly ChatMessage[],
): string | undefined {
  const reply = messages.findLast(
    (message) =>
      message.id.startsWith(AI_MESSAGE_ID_PREFIX) &&
      replyStarted(message.blocks),
  )
  const texts: string[] = []
  const blocks = reply?.blocks ?? []
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index]
    if (block.type !== 'text' || block.textType === 'reasoning') {
      if (texts.length) break
      continue
    }
    texts.unshift(block.content)
  }
  const text = texts.join('').trim()
  return text ? text.slice(-QUICK_STATUS_PREVIOUS_MAX_CHARS) : undefined
}

export type QuickStatusRequest = {
  /** The reply the line is drawn in. */
  messageId: string
  prompt: string
  /** The selected Freebuff model; the route refuses an own-key or agent model. */
  model: string
  previous: string | undefined
  /**
   * The reply as the transcript holds it when the line arrives: undefined
   * before it is drawn at all. A line that arrives after its words started is
   * dropped, so it never pushes them down; one after it finished is not drawn.
   */
  readReply: () => Pick<ChatMessage, 'blocks' | 'isComplete'> | undefined
  fetch?: typeof fetch
  authToken?: string
}

/**
 * Asks once for a reply's line. Never throws and never delays the send: any
 * failure, refusal or late answer leaves the ordinary wait, with no message.
 */
export async function requestQuickStatus(
  request: QuickStatusRequest,
): Promise<void> {
  const { messageId } = request
  if (lines.has(messageId)) return
  const authToken = request.authToken ?? getAuthToken()
  if (!authToken) return
  lines.set(messageId, null)
  for (const id of lines.keys()) {
    if (lines.size <= MAX_REPLIES) break
    lines.delete(id)
  }
  const startedAt = Date.now()
  try {
    const response = await (request.fetch ?? fetch)(
      `${WEBSITE_URL}${QUICK_STATUS_PATH}`,
      {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `Bearer ${authToken}`,
        },
        body: JSON.stringify({
          prompt: request.prompt.slice(0, QUICK_STATUS_PROMPT_MAX_CHARS),
          model: request.model,
          previous: request.previous?.slice(-QUICK_STATUS_PREVIOUS_MAX_CHARS),
          surface: 'cli',
        }),
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      },
    )
    if (!response.ok) return
    const answer = (await response.json()) as Partial<QuickStatusResponse> | null
    const text = typeof answer?.text === 'string' ? answer.text.trim() : ''
    // Forgotten: the turn ended (or the chat moved on) while it was asked.
    if (!text || !lines.has(messageId)) return
    const reply = request.readReply()
    if (reply?.isComplete) return
    if (reply && replyStarted(reply.blocks)) {
      logger.info(
        { event: 'cli.quick_status_dropped', latencyMs: Date.now() - startedAt },
        'Quick status line arrived after the reply started',
      )
      return
    }
    lines.set(messageId, text)
    notify()
  } catch (error) {
    logger.debug(
      { error: error instanceof Error ? error.message : String(error) },
      'Quick status line failed',
    )
  }
}

/** Takes the reply's line down, and drops one still on its way. */
export function forgetQuickStatus(messageId: string): void {
  const line = lines.get(messageId)
  lines.delete(messageId)
  if (line) notify()
}

/** The reply's line, once it has one. */
export function quickStatusLine(messageId: string): string | null {
  return lines.get(messageId) ?? null
}

/** The reply's line while its turn works, else null. */
export function useQuickStatusLine(
  messageId: string,
  isComplete: boolean | undefined,
): string | null {
  const read = () => quickStatusLine(messageId)
  const line = useSyncExternalStore(subscribe, read, read)
  return isComplete ? null : line
}

/** For tests: forget every line. */
export function resetQuickStatusForTests(): void {
  lines.clear()
  notify()
}

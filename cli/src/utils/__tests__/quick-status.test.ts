import { afterEach, describe, expect, test } from 'bun:test'

import {
  QUICK_STATUS_PREVIOUS_MAX_CHARS,
  QUICK_STATUS_PROMPT_MAX_CHARS,
} from '@codebuff/common/constants/quick-status'
import { CLOUD_COMPACT_PROMPT } from '@codebuff/common/desktop-cloud/compact'

import { generateAiMessageId } from '../ai-message-id'
import {
  forgetQuickStatus,
  lastReplyText,
  QUICK_STATUS_PATH,
  quickStatusLine,
  quickStatusPrompt,
  replyStarted,
  requestQuickStatus,
  resetQuickStatusForTests,
  type QuickStatusRequest,
} from '../quick-status'

import type { ChatMessage, ContentBlock } from '../../types/chat'

const LINE = 'Looking into why the login test fails on CI'

const send = (over: Partial<Parameters<typeof quickStatusPrompt>[0]> = {}) =>
  quickStatusPrompt({
    content: '  why does the login test fail on CI?  ',
    byok: false,
    sponsored: false,
    wake: false,
    ...over,
  })

const reply = (blocks: ContentBlock[], id = generateAiMessageId()): ChatMessage => ({
  id,
  variant: 'ai',
  content: '',
  blocks,
  timestamp: '12:00',
})

function harness(
  answer: { status?: number; body?: unknown } = { body: { text: LINE } },
) {
  const calls: { url: string; init: RequestInit }[] = []
  let current: Pick<ChatMessage, 'blocks' | 'isComplete'> | undefined
  const fetch = (async (url: string, init: RequestInit) => {
    calls.push({ url, init })
    return new Response(JSON.stringify(answer.body ?? null), {
      status: answer.status ?? 200,
    })
  }) as unknown as typeof globalThis.fetch
  const ask = (over: Partial<QuickStatusRequest> = {}) =>
    requestQuickStatus({
      messageId: 'reply-1',
      prompt: 'why does the login test fail on CI?',
      model: 'deepseek/deepseek-v4-flash',
      previous: 'Done. The suite passes locally.',
      readReply: () => current,
      fetch,
      authToken: 'token-1',
      ...over,
    })
  return {
    ask,
    calls,
    setReply: (value: typeof current) => {
      current = value
    },
  }
}

afterEach(() => resetQuickStatusForTests())

describe('quickStatusPrompt', () => {
  test('a message the user sends to a Freebuff model asks with its words', () => {
    expect(send()).toBe('why does the login test fail on CI?')
  })

  test('own-key, sponsored, event and compact turns and empty sends never ask', () => {
    expect(send({ byok: true })).toBeUndefined()
    expect(send({ sponsored: true })).toBeUndefined()
    expect(send({ wake: true })).toBeUndefined()
    expect(send({ content: CLOUD_COMPACT_PROMPT })).toBeUndefined()
    expect(send({ content: '   ' })).toBeUndefined()
  })
})

describe('replyStarted', () => {
  test('only the reply’s own words start it, not thinking or steps', () => {
    expect(replyStarted(undefined)).toBe(false)
    expect(
      replyStarted([{ type: 'text', content: 'Hmm…', textType: 'reasoning' }]),
    ).toBe(false)
    expect(replyStarted([{ type: 'text', content: '\n' }])).toBe(false)
    expect(
      replyStarted([{ type: 'mode-divider', mode: 'DEFAULT' } as ContentBlock]),
    ).toBe(false)
    expect(replyStarted([{ type: 'text', content: 'The test' }])).toBe(true)
  })
})

describe('lastReplyText', () => {
  test('is the end of the last streamed reply’s closing text', () => {
    const messages: ChatMessage[] = [
      reply([{ type: 'text', content: 'An older reply.' }]),
      reply([
        { type: 'text', content: 'Earlier words.' },
        { type: 'text', content: 'Thinking', textType: 'reasoning' },
        { type: 'text', content: 'Done. ' },
        { type: 'text', content: 'The suite passes locally.' },
      ]),
      // A bash result or a notice is not the agent's reply.
      reply([{ type: 'text', content: 'ls output' }], 'bash-1'),
      { id: 'u1', variant: 'user', content: 'thanks', timestamp: '12:01' },
    ]
    expect(lastReplyText(messages)).toBe('Done. The suite passes locally.')
  })

  test('is capped from its end, and undefined with no reply yet', () => {
    const long = `${'a'.repeat(QUICK_STATUS_PREVIOUS_MAX_CHARS)}END`
    expect(lastReplyText([reply([{ type: 'text', content: long }])])).toBe(
      long.slice(-QUICK_STATUS_PREVIOUS_MAX_CHARS),
    )
    expect(lastReplyText([])).toBeUndefined()
  })
})

describe('requestQuickStatus', () => {
  test('asks the Cloud route as the CLI, and the line is the reply’s until it is forgotten', async () => {
    const { ask, calls } = harness()
    await ask({ prompt: `x${'y'.repeat(QUICK_STATUS_PROMPT_MAX_CHARS)}` })
    expect(calls).toHaveLength(1)
    expect(calls[0].url.endsWith(QUICK_STATUS_PATH)).toBe(true)
    expect(calls[0].init.method).toBe('POST')
    expect(
      (calls[0].init.headers as Record<string, string>).Authorization,
    ).toBe('Bearer token-1')
    const body = JSON.parse(String(calls[0].init.body))
    expect(body).toMatchObject({
      model: 'deepseek/deepseek-v4-flash',
      previous: 'Done. The suite passes locally.',
      surface: 'cli',
    })
    expect(body.prompt).toHaveLength(QUICK_STATUS_PROMPT_MAX_CHARS)
    expect(quickStatusLine('reply-1')).toBe(LINE)

    forgetQuickStatus('reply-1')
    expect(quickStatusLine('reply-1')).toBeNull()
  })

  test('asks once per reply', async () => {
    const { ask, calls } = harness()
    await ask()
    await ask()
    expect(calls).toHaveLength(1)
  })

  test('a line is taken while the reply shows only thinking or steps', async () => {
    const { ask, setReply } = harness()
    setReply({
      blocks: [{ type: 'text', content: 'Hmm', textType: 'reasoning' }],
    })
    await ask()
    expect(quickStatusLine('reply-1')).toBe(LINE)
  })

  test('a line that arrives after the reply’s words started, or after it finished, is not drawn', async () => {
    const started = harness()
    started.setReply({ blocks: [{ type: 'text', content: 'The test fails' }] })
    await started.ask()
    expect(quickStatusLine('reply-1')).toBeNull()

    resetQuickStatusForTests()
    const finished = harness()
    finished.setReply({ blocks: [], isComplete: true })
    await finished.ask()
    expect(quickStatusLine('reply-1')).toBeNull()
  })

  test('a turn that ends while the line is asked for drops it', async () => {
    let answer!: (response: Response) => void
    const fetch = (() =>
      new Promise<Response>((resolve) => {
        answer = resolve
      })) as unknown as typeof globalThis.fetch
    const { ask } = harness()
    const pending = ask({ fetch })
    forgetQuickStatus('reply-1')
    answer(new Response(JSON.stringify({ text: LINE })))
    await pending
    expect(quickStatusLine('reply-1')).toBeNull()
  })

  test('no line, a refusal or a failure shows nothing and never throws', async () => {
    await harness({ body: { text: null } }).ask({ messageId: 'a' })
    await harness({ status: 503, body: { error: 'down' } }).ask({ messageId: 'b' })
    await harness({ body: 'not json' }).ask({ messageId: 'c' })
    await harness().ask({
      messageId: 'd',
      fetch: (async () => {
        throw new Error('offline')
      }) as unknown as typeof globalThis.fetch,
    })
    for (const id of ['a', 'b', 'c', 'd']) expect(quickStatusLine(id)).toBeNull()
  })

  test('a signed-out CLI asks nothing', async () => {
    const { ask, calls } = harness()
    await ask({ authToken: '' })
    expect(calls).toHaveLength(0)
  })
})

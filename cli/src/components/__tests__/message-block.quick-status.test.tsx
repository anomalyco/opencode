import { afterEach, beforeEach, describe, expect, test } from 'bun:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { initializeThemeStore } from '../../hooks/use-theme'
import {
  requestQuickStatus,
  resetQuickStatusForTests,
} from '../../utils/quick-status'
import { chatThemes, createMarkdownPalette } from '../../utils/theme-system'
import { MessageBlock } from '../message-block'

const theme = chatThemes.dark
const palette = createMarkdownPalette(theme)
const LINE = 'Looking into why the login test fails on CI'

const props = {
  messageId: 'reply-1',
  blocks: [],
  content: '',
  isUser: false,
  isAi: true,
  isLoading: true,
  isComplete: false,
  timestamp: '12:00',
  timerStartTime: null,
  textColor: theme.foreground,
  timestampColor: theme.muted,
  markdownOptions: { codeBlockWidth: 72, palette },
  availableWidth: 80,
  markdownPalette: palette,
  onToggleCollapsed: () => {},
}

beforeEach(async () => {
  await requestQuickStatus({
    messageId: 'reply-1',
    prompt: 'why does the login test fail on CI?',
    model: 'deepseek/deepseek-v4-flash',
    previous: undefined,
    readReply: () => undefined,
    authToken: 'token-1',
    fetch: (async () =>
      new Response(
        JSON.stringify({ text: LINE }),
      )) as unknown as typeof globalThis.fetch,
  })
})

afterEach(() => resetQuickStatusForTests())

describe('MessageBlock quick status line', () => {
  test('is the first line of a reply while its turn works', () => {
    const markup = renderToStaticMarkup(
      <MessageBlock
        {...props}
        blocks={[{ type: 'text', content: 'The test fails because' }]}
      />,
    )
    expect(markup).toContain(LINE)
    expect(markup.indexOf(LINE)).toBeLessThan(
      markup.indexOf('The test fails because'),
    )
  })

  test('is taken down when the turn finishes', () => {
    expect(
      renderToStaticMarkup(<MessageBlock {...props} isComplete />),
    ).not.toContain(LINE)
  })

  test('belongs only to its own reply', () => {
    expect(
      renderToStaticMarkup(<MessageBlock {...props} messageId="reply-2" />),
    ).not.toContain(LINE)
  })
})
initializeThemeStore()

import { describe, expect, test } from 'bun:test'

import { convertToAdMessages } from '../ad-request'

import type { Message } from '@codebuff/sdk'

const text = (value: string) => [{ type: 'text' as const, text: value }]

describe('convertToAdMessages source tags (COD-692)', () => {
  test('a messageHistory with STEP_PROMPT and TOOL_CALL_ERROR forwards those tags, so none reads as typed', () => {
    const history = [
      {
        role: 'user',
        content: text('<user_message>add auth</user_message>'),
        tags: ['USER_PROMPT'],
      },
      { role: 'assistant', content: text('On it.') },
      {
        role: 'user',
        content: text('Continue with the next step.'),
        tags: ['STEP_PROMPT'],
      },
      {
        role: 'user',
        content: text('<system>Error during tool call: nope.</system>'),
        tags: ['TOOL_CALL_ERROR', 'SOMETHING_ELSE'],
      },
      {
        role: 'user',
        content: text('instructions'),
        tags: ['INSTRUCTIONS_PROMPT'],
      },
      { role: 'user', content: text('no tags at all') },
    ] as unknown as Message[]

    expect(convertToAdMessages(history)).toEqual([
      {
        role: 'user',
        content: '<user_message>add auth</user_message>',
        tags: ['USER_PROMPT'],
      },
      { role: 'assistant', content: 'On it.' },
      {
        role: 'user',
        content: 'Continue with the next step.',
        tags: ['STEP_PROMPT'],
      },
      {
        role: 'user',
        content: '<system>Error during tool call: nope.</system>',
        tags: ['TOOL_CALL_ERROR'],
      },
      { role: 'user', content: 'no tags at all' },
    ])
  })

  test('assistant messages never carry tags', () => {
    const history = [
      { role: 'assistant', content: text('x'), tags: ['STEP_PROMPT'] },
    ] as unknown as Message[]
    expect(convertToAdMessages(history)).toEqual([
      { role: 'assistant', content: 'x' },
    ])
  })

  // A wake carries a command and file paths nobody typed, and its turn's
  // injected messages can quote program output. Neither may reach an ad
  // network, and the typed prompt before it must stay the newest one.
  test('a background wake and what the runtime injects into its turn are dropped', () => {
    const history = [
      { role: 'user', content: text('typed'), tags: ['USER_PROMPT'] },
      { role: 'assistant', content: text('Started.') },
      {
        role: 'user',
        content: text('wake: command and paths'),
        tags: ['USER_PROMPT', 'CONTINUATION_PROMPT'],
      },
      {
        role: 'user',
        content: text('error quoting program output'),
        tags: ['TOOL_CALL_ERROR'],
      },
      { role: 'assistant', content: text('Fixed.') },
      { role: 'user', content: text('steered'), tags: ['USER_PROMPT'] },
      { role: 'user', content: text('step'), tags: ['STEP_PROMPT'] },
    ] as unknown as Message[]
    expect(convertToAdMessages(history)).toEqual([
      { role: 'user', content: 'typed', tags: ['USER_PROMPT'] },
      { role: 'assistant', content: 'Started.' },
      { role: 'assistant', content: 'Fixed.' },
      { role: 'user', content: 'steered', tags: ['USER_PROMPT'] },
      { role: 'user', content: 'step', tags: ['STEP_PROMPT'] },
    ])
  })
})

/**
 * The reader yields a tool call's argument text as it streams, so clients can
 * paint it, and the call itself only once its arguments are complete
 * (COD-1820). Old readers dropped the deltas, freezing the transcript while
 * the model wrote a long call.
 */
import { afterEach, expect, it } from 'bun:test'

import { promptAiSdkStream } from '../llm'

import type { StreamChunk } from '@codebuff/common/types/contracts/llm'

const sse = (...events: unknown[]) =>
  events.map((event) => `data: ${JSON.stringify(event)}\n\n`).join('')

const chunk = (delta: Record<string, unknown>, finish: string | null = null) => ({
  id: 'chatcmpl-1',
  object: 'chat.completion.chunk',
  created: 1,
  model: 'test-model',
  choices: [{ index: 0, delta, finish_reason: finish }],
})

const args = (text: string, first = false) =>
  chunk({
    tool_calls: [
      {
        index: 0,
        ...(first
          ? { id: 'call_1', type: 'function', function: { name: 'write_file', arguments: text } }
          : { function: { arguments: text } }),
      },
    ],
  })

const noop = () => {}
const logger = { debug: noop, info: noop, warn: noop, error: noop, fatal: noop, trace: noop, child() { return this } }

const originalFetch = globalThis.fetch
afterEach(() => {
  globalThis.fetch = originalFetch
})

it('yields the arguments as they stream, then the finished call once', async () => {
  globalThis.fetch = (async () =>
    new Response(
      `${sse(
        chunk({ content: 'Writing it.' }),
        args('', true),
        args('{"path":"a.ts",'),
        args('"content":"x'),
        args('y"}'),
        chunk({}, 'tool_calls'),
        {
          id: 'chatcmpl-1',
          object: 'chat.completion.chunk',
          created: 1,
          model: 'test-model',
          choices: [],
          usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
        },
      )}data: [DONE]\n\n`,
      { headers: { 'Content-Type': 'text/event-stream' } },
    )) as unknown as typeof fetch

  const stream = promptAiSdkStream({
    apiKey: 'test-key',
    runId: 'run-1',
    messages: [{ role: 'user', content: 'hello' }],
    clientSessionId: 'session-1',
    fingerprintId: 'fingerprint-1',
    model: 'openai/gpt-5.6-luna',
    userId: 'user-1',
    userInputId: 'input-1',
    sendAction: async () => undefined,
    logger,
    trackEvent: async () => undefined,
    signal: new AbortController().signal,
  } as unknown as Parameters<typeof promptAiSdkStream>[0])

  const chunks: StreamChunk[] = []
  for (;;) {
    const next = await stream.next()
    if (next.done) break
    chunks.push(next.value)
  }

  const tool = chunks.filter((c) => c.type === 'tool-input' || c.type === 'tool-call')
  expect(
    tool.map((c) => (c.type === 'tool-input' ? `input ${c.toolName} ${c.delta}`.trim() : `call ${c.toolName}`)),
  ).toEqual([
    'input write_file',
    'input write_file {"path":"a.ts",',
    'input write_file "content":"x',
    'input write_file y"}',
    'call write_file',
  ])
  const call = tool.at(-1) as Extract<StreamChunk, { type: 'tool-call' }>
  const inputs = tool.filter((c) => c.type === 'tool-input')
  expect(inputs.every((c) => c.type === 'tool-input' && c.id === call.toolCallId)).toBe(true)
})

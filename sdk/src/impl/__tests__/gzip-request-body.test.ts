import { gunzipSync } from 'node:zlib'

import { afterEach, beforeEach, describe, expect, mock, test } from 'bun:test'
import { streamText } from 'ai'

import { getAgentRuntimeImpl } from '../agent-runtime'
import {
  getModelForRequest,
  resetGzipRequestBodyRefusalForTests,
  withGzipRequestBody,
} from '../model-provider'

import type { CodebuffRequestHeadersProvider } from '../model-provider'

const originalFetch = globalThis.fetch

beforeEach(() => resetGzipRequestBodyRefusalForTests())
afterEach(() => {
  globalThis.fetch = originalFetch
  mock.restore()
})

const sse = () =>
  new Response(
    'data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n',
    { headers: { 'content-type': 'text/event-stream' } },
  )

type Call = { url: string; headers: Headers; body: BodyInit | null | undefined }

function captureFetch(respond: (call: Call) => Response = sse) {
  const calls: Call[] = []
  globalThis.fetch = mock(async (input: unknown, init?: RequestInit) => {
    const call = {
      url: String(input),
      headers: new Headers(init?.headers),
      body: init?.body,
    }
    calls.push(call)
    return respond(call)
  }) as unknown as typeof fetch
  return calls
}

/** The JSON text a call carried, decoded when it was gzipped. */
function bodyText(call: Call): string {
  if (call.headers.get('content-encoding') === 'gzip')
    return gunzipSync(call.body as Uint8Array).toString('utf8')
  return String(call.body)
}

const BYOK = {
  id: 'conn',
  revision: 1,
  name: 'local',
  provider: 'openai-compatible' as const,
  baseUrl: 'http://127.0.0.1:9876/v1',
  model: 'selected/model',
  credentialRef: 'connection:conn',
  createdAt: 'x',
  updatedAt: 'x',
  apiKey: 'byok-key',
}

// Well past the 1 KB floor, like any real completions body.
const longPrompt = 'Summarize this file.\n' + 'const x = 1\n'.repeat(500)

async function complete(
  options: Partial<Parameters<typeof getModelForRequest>[0]>,
) {
  await streamText({
    model: getModelForRequest({ apiKey: 'tok', model: 'a/model', ...options }),
    messages: [{ role: 'user', content: longPrompt }],
  }).text
}

describe('compressRequestBodies', () => {
  test('off by default: the backend body goes plain', async () => {
    const calls = captureFetch()
    await complete({})
    expect(calls).toHaveLength(1)
    expect(calls[0]!.headers.get('content-encoding')).toBeNull()
    expect(typeof calls[0]!.body).toBe('string')
  })

  test('on: the backend body is gzip of the JSON the AI SDK serialized', async () => {
    const calls = captureFetch()
    await complete({ compressRequestBodies: true })
    expect(calls).toHaveLength(1)
    const call = calls[0]!
    expect(new URL(call.url).pathname).toBe('/api/v1/chat/completions')
    expect(call.headers.get('content-encoding')).toBe('gzip')
    expect(call.headers.get('content-length')).toBeNull()
    expect(call.headers.get('authorization')).toBe('Bearer tok')
    expect(call.body).toBeInstanceOf(Uint8Array)
    const json = JSON.parse(bodyText(call))
    expect(JSON.stringify(json.messages)).toContain('const x = 1')
    expect((call.body as Uint8Array).byteLength).toBeLessThan(
      bodyText(call).length / 5,
    )
  })

  test('a signing hook sees the plain body the backend will decode', async () => {
    const calls = captureFetch()
    const seen: unknown[] = []
    const requestHeaders: CodebuffRequestHeadersProvider = (request) => {
      seen.push(request.body)
      return { 'x-signed-length': String(String(request.body).length) }
    }
    await complete({ compressRequestBodies: true, requestHeaders })
    expect(typeof seen[0]).toBe('string')
    expect(seen[0]).toBe(bodyText(calls[0]!))
    expect(calls[0]!.headers.get('x-signed-length')).toBe(
      String((seen[0] as string).length),
    )
    expect(calls[0]!.headers.get('content-encoding')).toBe('gzip')
  })

  test('a BYOK request is never compressed', async () => {
    const calls = captureFetch()
    await complete({ compressRequestBodies: true, byok: BYOK })
    expect(calls).toHaveLength(1)
    expect(new URL(calls[0]!.url).host).toBe('127.0.0.1:9876')
    expect(calls[0]!.headers.get('content-encoding')).toBeNull()
    expect(typeof calls[0]!.body).toBe('string')
  })

  test('a backend without gzip support gets the request again plain, and later ones plain', async () => {
    const calls = captureFetch((call) =>
      call.headers.get('content-encoding') === 'gzip'
        ? Response.json(
            { message: 'Invalid JSON in request body' },
            { status: 400 },
          )
        : sse(),
    )
    await complete({ compressRequestBodies: true })
    expect(calls.map((c) => c.headers.get('content-encoding'))).toEqual([
      'gzip',
      null,
    ])
    expect(bodyText(calls[1]!)).toBe(bodyText(calls[0]!))

    await complete({ compressRequestBodies: true })
    expect(calls.map((c) => c.headers.get('content-encoding'))).toEqual([
      'gzip',
      null,
      null,
    ])
  })
})

describe('withGzipRequestBody', () => {
  const body = 'x'.repeat(4096)
  const ok = () =>
    mock(async (_input: unknown, _init?: RequestInit) => new Response('ok'))

  test('leaves a body under 1 KB plain', async () => {
    const send = ok()
    await withGzipRequestBody(send as any)('http://h/x', {
      method: 'POST',
      body: 'small',
    })
    expect(send.mock.calls[0]![1]!.body).toBe('small')
  })

  test('leaves a body that already names a coding alone', async () => {
    const send = ok()
    await withGzipRequestBody(send as any)('http://h/x', {
      method: 'POST',
      body,
      headers: { 'Content-Encoding': 'identity' },
    })
    expect(send.mock.calls[0]![1]!.body).toBe(body)
  })

  test('leaves a stream body alone', async () => {
    const send = ok()
    const stream = new Blob([body]).stream()
    await withGzipRequestBody(send as any)('http://h/x', {
      method: 'POST',
      body: stream,
    })
    expect(send.mock.calls[0]![1]!.body).toBe(stream)
  })

  test('compresses a byte body', async () => {
    const send = ok()
    await withGzipRequestBody(send as any)('http://h/x', {
      method: 'POST',
      body: new TextEncoder().encode(body),
    })
    const sent = send.mock.calls[0]![1]!
    expect(new Headers(sent.headers).get('content-encoding')).toBe('gzip')
    expect(gunzipSync(sent.body as Uint8Array).toString()).toBe(body)
  })

  test('an ordinary 400 is returned as is, not resent', async () => {
    const send = mock(async () =>
      Response.json(
        { message: 'No runId found in request body' },
        { status: 400 },
      ),
    )
    const response = await withGzipRequestBody(send as any)('http://h/x', {
      method: 'POST',
      body,
    })
    expect(response.status).toBe(400)
    expect(send).toHaveBeenCalledTimes(1)
  })

  test('tries gzip again once the refusal cooldown has passed', async () => {
    let clock = 1_000_000
    const send = mock(async (_input: unknown, init?: RequestInit) =>
      new Headers(init?.headers).get('content-encoding') === 'gzip'
        ? Response.json(
            { message: 'Invalid JSON in request body' },
            { status: 400 },
          )
        : new Response('ok'),
    )
    const wrapped = withGzipRequestBody(send as any, () => clock)
    await wrapped('http://h/x', { method: 'POST', body })
    expect(send).toHaveBeenCalledTimes(2)
    clock += 9 * 60_000
    await wrapped('http://h/x', { method: 'POST', body })
    expect(send).toHaveBeenCalledTimes(3) // still plain
    clock += 2 * 60_000
    await wrapped('http://h/x', { method: 'POST', body })
    expect(send).toHaveBeenCalledTimes(5) // gzip tried, refused, resent
  })
})

describe('compressRequestBodies through the agent runtime', () => {
  test('a non-BYOK runtime gzips its completions requests', async () => {
    const calls = captureFetch()
    const noop = (() => {}) as any
    const impl = getAgentRuntimeImpl({
      apiKey: 'tok',
      compressRequestBodies: true,
      handleStepsLogChunk: noop,
      requestToolCall: noop,
      requestMcpToolData: noop,
      requestFiles: noop,
      requestImageFile: noop,
      requestOptionalFile: noop,
      sendAction: noop,
      sendSubagentChunk: noop,
    })
    const logger = { debug: noop, info: noop, warn: noop, error: noop }
    for await (const _chunk of impl.promptAiSdkStream({
      apiKey: 'tok',
      model: 'a/model',
      messages: [
        { role: 'user', content: [{ type: 'text', text: longPrompt }] },
      ],
      logger,
      signal: new AbortController().signal,
      userId: 'u',
      userInputId: 'input',
      clientSessionId: 's',
      fingerprintId: 'f',
      runId: 'r',
      agentId: 'a',
      includeCacheControl: false,
      sendAction: noop,
      liveUserInputRecord: { userInputId: 'input' },
      sessionConnections: {},
      trackEvent: noop,
    } as any)) {
      // drain
    }
    const completions = calls.filter((c) => c.url.includes('/chat/completions'))
    expect(completions.length).toBeGreaterThan(0)
    expect(completions.at(-1)!.headers.get('content-encoding')).toBe('gzip')
  })
})

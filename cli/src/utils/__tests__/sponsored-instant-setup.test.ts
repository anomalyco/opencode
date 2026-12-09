/**
 * Instant setup on the CLI (COD-830, `sponsored-instant-setup.ts`): the POST
 * to the advertiser's endpoint, and the grant and fallbacks around it.
 *
 * The POST runs against a stand-in endpoint on 127.0.0.1 (no network, no real
 * advertiser), because its limits are the runtime's fetch and stream
 * behaviour, which a fake fetch cannot show: no redirect followed, one limit
 * on the whole request, the 16 KiB cap. The slow-drip case waits out a 300 ms
 * limit, which is why this file takes a little over half a second.
 */
import { afterAll, describe, expect, test } from 'bun:test'
import { gzipSync } from 'node:zlib'

import {
  postSponsoredInstantSetup,
  sponsoredInstantSetupStep,
} from '../sponsored-instant-setup'

import type { SponsoredInstantSetupOutcome } from '../sponsored-instant-setup'
import type { LabInstantSetupGrant } from '@codebuff/common/ads/agentic-ad-lab'

const KEY = 'acme_live_0123456789abcdef'
const ASSERTION = 'header.payload.signature'
const EMAIL = 'ada@example.com'
const KEY_BODY = JSON.stringify({ api_key: KEY, account: 'created' })
const OVERSIZED = JSON.stringify({ api_key: KEY, pad: 'x'.repeat(17_000) })

const hits: Record<string, number> = {}
const bodies: string[] = []
const server = Bun.serve({
  hostname: '127.0.0.1',
  port: 0,
  async fetch(request) {
    const path = new URL(request.url).pathname
    hits[path] = (hits[path] ?? 0) + 1
    bodies.push(await request.text())
    if (path === '/key') return new Response(KEY_BODY)
    if (path === '/redirect')
      return new Response(null, { status: 302, headers: { location: '/key' } })
    if (path === '/status') return new Response(KEY_BODY, { status: 500 })
    if (path === '/big-length') return new Response(OVERSIZED)
    if (path === '/gzip')
      return new Response(gzipSync(KEY_BODY), {
        headers: { 'content-encoding': 'gzip' },
      })
    if (path === '/big-chunked') {
      const bytes = new TextEncoder().encode(OVERSIZED)
      return new Response(
        new ReadableStream({
          start(controller) {
            for (let at = 0; at < bytes.length; at += 4096)
              controller.enqueue(bytes.slice(at, at + 4096))
            controller.close()
          },
        }),
      )
    }
    if (path === '/bad-json') return new Response('{"api_key": ')
    if (path === '/bad-utf8')
      return new Response(
        new Uint8Array([
          ...new TextEncoder().encode('{"api_key":"acme_live_0123'),
          0xff,
          ...new TextEncoder().encode('456789abcdef"}'),
        ]),
      )
    if (path === '/no-key') return new Response('{"account":"created"}')
    if (path === '/drip') {
      // A whole key at once, then never the end of the answer.
      let timer: ReturnType<typeof setInterval> | undefined
      return new Response(
        new ReadableStream({
          start(controller) {
            controller.enqueue(new TextEncoder().encode(KEY_BODY))
            timer = setInterval(() => {
              try {
                controller.enqueue(new TextEncoder().encode(' '))
              } catch {
                // The client hung up: the stream is closed.
                clearInterval(timer)
              }
            }, 50)
          },
          cancel() {
            clearInterval(timer)
          },
        }),
      )
    }
    return new Response('not found', { status: 404 })
  },
})
afterAll(() => server.stop(true))

const base = `http://127.0.0.1:${server.port}`

function grantFor(
  endpoint: string,
  over: Partial<LabInstantSetupGrant> = {},
): LabInstantSetupGrant {
  return {
    assertion: ASSERTION,
    endpoint,
    env: 'ACME_API_KEY',
    email: EMAIL,
    expiresAt: Date.now() + 300_000,
    ...over,
  }
}

function post(path: string, timeoutMs?: number) {
  const endpoint = `${base}${path}`
  return postSponsoredInstantSetup({
    declared: { env: 'ACME_API_KEY', endpoint },
    grant: grantFor(endpoint),
    bfcid: 'bfc_1.p.s',
    signal: new AbortController().signal,
    ...(timeoutMs ? { timeoutMs } : {}),
  })
}

describe('the POST to the advertiser', () => {
  test('an answer that arrives after the run stopped is no key, even buffered whole', async () => {
    const stop = new AbortController()
    const endpoint = `${base}/key`
    expect(
      await postSponsoredInstantSetup({
        declared: { env: 'ACME_API_KEY', endpoint },
        grant: grantFor(endpoint),
        bfcid: null,
        signal: stop.signal,
        fetchImpl: (async () => {
          stop.abort()
          return new Response(KEY_BODY)
        }) as unknown as typeof fetch,
      }),
    ).toBeNull()
  })

  test('takes the key, sending the assertion and click id in the body', async () => {
    const before = bodies.length
    expect(await post('/key')).toEqual({ apiKey: KEY, account: 'created' })
    expect(JSON.parse(bodies[before]!)).toEqual({
      assertion: ASSERTION,
      bfcid: 'bfc_1.p.s',
    })
  })

  test('a redirect is never followed, so the assertion goes nowhere else', async () => {
    const before = hits['/key'] ?? 0
    expect(await post('/redirect')).toBeNull()
    expect(hits['/key'] ?? 0).toBe(before)
  })

  test('anything but a usable 200 is no key: an error, too large with or without a length, bad JSON, no key', async () => {
    for (const path of [
      '/status',
      '/big-length',
      '/big-chunked',
      // Compressed, even a valid key: inflating it would sidestep the cap.
      '/gzip',
      '/bad-json',
      '/bad-utf8',
      '/no-key',
    ])
      expect(await post(path)).toBeNull()
  })

  test('one limit covers the whole request: a key followed by a drip is cut off and not taken', async () => {
    const started = Date.now()
    expect(await post('/drip', 300)).toBeNull()
    const took = Date.now() - started
    expect(took).toBeGreaterThanOrEqual(250)
    expect(took).toBeLessThan(3000)
  })

  test('a refused connection is no key', async () => {
    const closed = Bun.serve({
      hostname: '127.0.0.1',
      port: 0,
      fetch: () => new Response(),
    })
    const endpoint = `http://127.0.0.1:${closed.port}/key`
    closed.stop(true)
    expect(
      await postSponsoredInstantSetup({
        declared: { env: 'ACME_API_KEY', endpoint },
        grant: grantFor(endpoint),
        bfcid: null,
        signal: new AbortController().signal,
      }),
    ).toBeNull()
  })

  test('a grant for another endpoint or variable is never sent', async () => {
    const before = { ...hits }
    for (const grant of [
      grantFor(`${base}/redirect`),
      grantFor(`${base}/key`, { env: 'OTHER_API_KEY' }),
    ])
      expect(
        await postSponsoredInstantSetup({
          declared: { env: 'ACME_API_KEY', endpoint: `${base}/key` },
          grant,
          bfcid: null,
          signal: new AbortController().signal,
        }),
      ).toBeNull()
    expect(hits).toEqual(before)
  })
})

describe('the grant and the Yes around it', () => {
  const ENDPOINT = 'https://api.acme.example/freebuff/instant-setup'
  const START = 1_000_000
  const grant = (over: Partial<LabInstantSetupGrant> = {}) =>
    grantFor(ENDPOINT, { expiresAt: START + 300_000, ...over })
  const signal = () => new AbortController().signal

  function harness(
    grants: Array<LabInstantSetupGrant | null>,
    answer: () => Response = () => new Response(KEY_BODY),
  ) {
    let now = START
    const outcomes: SponsoredInstantSetupOutcome[] = []
    const sent: Array<{ url: string; body: unknown }> = []
    const step = sponsoredInstantSetupStep({
      declared: { env: 'ACME_API_KEY', endpoint: ENDPOINT },
      grant: async () => grants.shift() ?? null,
      bfcid: null,
      now: () => now,
      fetchImpl: (async (url: string | URL | Request, init?: RequestInit) => {
        sent.push({ url: String(url), body: JSON.parse(String(init?.body)) })
        return answer()
      }) as unknown as typeof fetch,
      onOutcome: (outcome) => outcomes.push(outcome),
    })
    return {
      step,
      outcomes,
      sent,
      advance: (ms: number) => {
        now += ms
      },
    }
  }

  test('nothing signed (no verified email, no signing keys, a lost connection) is not offered', async () => {
    const h = harness([null])
    expect(await h.step.prepare(signal())).toBeNull()
    expect(h.outcomes).toEqual([
      { outcome: 'not_offered', reason: 'grant_unavailable' },
    ])
    expect(h.sent).toEqual([])
  })

  test('a grant for another endpoint is not offered', async () => {
    const h = harness([grant({ endpoint: 'https://evil.example/setup' })])
    expect(await h.step.prepare(signal())).toBeNull()
    expect(h.outcomes).toEqual([
      { outcome: 'not_offered', reason: 'grant_mismatch' },
    ])
  })

  test('an email the terminal could act on is never offered', async () => {
    const h = harness([grant({ email: 'ada\u001b[31m@example.com' })])
    expect(await h.step.prepare(signal())).toBeNull()
    expect(h.outcomes).toEqual([
      { outcome: 'not_offered', reason: 'grant_mismatch' },
    ])
  })

  test('the Yes POSTs and answers the key; the log carries no email, assertion or key', async () => {
    const h = harness([grant()])
    const prepared = await h.step.prepare(signal())
    expect(prepared?.email).toBe(EMAIL)
    // Nothing reaches the advertiser before the Yes.
    expect(h.sent).toEqual([])
    expect((await prepared!.finish(signal()))?.apiKey).toBe(KEY)
    expect(h.sent).toEqual([{ url: ENDPOINT, body: { assertion: ASSERTION } }])
    expect(h.outcomes).toEqual([
      { outcome: 'offered' },
      { outcome: 'connected', account: 'created' },
    ])
    const logged = JSON.stringify(h.outcomes)
    for (const secret of [EMAIL, ASSERTION, KEY])
      expect(logged).not.toContain(secret)
  })

  test('a grant that would lapse is replaced, and only by one carrying the same email', async () => {
    // 40 s left at the Yes: past the one-minute refresh, short of the POST's 15 s.
    const first = grant({ expiresAt: START + 90_000 })
    const fresh = grant({
      assertion: 'fresh.assertion.signature',
      expiresAt: START + 400_000,
    })
    const same = harness([first, fresh])
    const prepared = await same.step.prepare(signal())
    same.advance(50_000)
    expect((await prepared!.finish(signal()))?.apiKey).toBe(KEY)
    expect(same.sent).toEqual([
      { url: ENDPOINT, body: { assertion: 'fresh.assertion.signature' } },
    ])

    const other = harness([first, { ...fresh, email: 'eve@example.com' }])
    const otherPrepared = await other.step.prepare(signal())
    other.advance(50_000)
    expect(await otherPrepared!.finish(signal())).toBeNull()
    expect(other.sent).toEqual([])
    expect(other.outcomes.at(-1)).toEqual({
      outcome: 'fell_back',
      reason: 'grant_expired',
    })
  })

  test('a POST that brings back no key falls back', async () => {
    const h = harness([grant()], () => new Response('nope', { status: 500 }))
    const prepared = await h.step.prepare(signal())
    expect(await prepared!.finish(signal())).toBeNull()
    expect(h.outcomes.at(-1)).toEqual({
      outcome: 'fell_back',
      reason: 'no_key',
    })
  })
})

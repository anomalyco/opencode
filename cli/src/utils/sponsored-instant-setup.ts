/**
 * Instant setup (COD-830) for a CLI sponsored run: the advertiser's reviewed
 * endpoint creates the user's account and mints the one API key the
 * procedure declares, so the run skips its sign-up step.
 *
 * Desktop's flow (`freebuff-desktop/src/server/services/sponsored-signup.ts`
 * and `sponsored-instant-setup.ts`), run by the CLI process on the user's own
 * machine, as Desktop runs it from its own:
 *
 *  1. Before the question, the account step asks freebuff.com's signing route
 *     (`POST /api/v1/ads/proposal/{id}/instant-setup` with the Accept's run
 *     token and the session bearer, `requestSponsoredInstantSetup`). It
 *     answers a five-minute assertion for exactly the endpoint the reviewed
 *     procedure declares, and the email the assertion carries. Nothing
 *     reaches the advertiser here, and a refusal (no verified email, no
 *     signing keys, an ended run, a lost connection) keeps the ordinary step.
 *  2. The prompt asks Desktop's question naming that email
 *     (`sponsored-account-step.ts`). Only its Yes sends anything.
 *  3. {@link postSponsoredInstantSetup} POSTs the assertion to the reviewed
 *     endpoint: no redirect followed, ONE 15-second limit on the whole
 *     request from connect to the last byte, and the answer capped at
 *     16 KiB. The key it answers is held exactly as a pasted one.
 *
 * Anything but a usable key falls back to the ordinary step. The log lines
 * carry ids and an outcome only: never the email, the assertion or the key.
 */
import {
  INSTANT_SETUP_REQUEST_TIMEOUT_MS,
  INSTANT_SETUP_RESPONSE_MAX_BYTES,
  parseInstantSetupResponse,
} from '@codebuff/common/ads/sponsored-instant-setup'

import { drawableEmail } from './sponsored-account-step'

import type { SponsoredInstantSetupStep } from './sponsored-account-step'
import type { LabInstantSetupGrant } from '@codebuff/common/ads/agentic-ad-lab'
import type {
  InstantSetupKey,
  SponsoredInstantSetup,
} from '@codebuff/common/ads/sponsored-instant-setup'

/**
 * The metric of every Instant setup log line, as the web worker's
 * (`surface: 'cli'` here): ids and an outcome only.
 */
export const SPONSORED_INSTANT_SETUP_METRIC = 'ads.sponsored_instant_setup'

/**
 * The Yes refreshes a grant with less life than this left, as the web worker
 * does: the POST alone may take 15 seconds, and the user's clock may drift.
 */
const INSTANT_SETUP_REFRESH_MS = 60_000

/** Why Instant setup was not offered, or fell back to sign-up after a Yes. */
export type SponsoredInstantSetupFallback =
  /** freebuff.com signed nothing: no verified email or signing keys, an ended run, a lost connection. */
  | 'grant_unavailable'
  /** The grant names an endpoint or variable this run's procedure does not declare, or an email the terminal cannot draw. */
  | 'grant_mismatch'
  /** The grant lapsed, and no fresh one carried the email the user agreed to send. */
  | 'grant_expired'
  /** Anything but a usable key: not a 200, a bad or oversized body, a redirect, no answer in time. */
  | 'no_key'

/** What one Instant setup came to, for its log line. Never a value. */
export type SponsoredInstantSetupOutcome =
  | { outcome: 'offered' }
  | { outcome: 'not_offered'; reason: SponsoredInstantSetupFallback }
  | { outcome: 'connected'; account: 'created' | 'existing' | null }
  | { outcome: 'fell_back'; reason: SponsoredInstantSetupFallback }

/**
 * The account step's Instant setup for one run: Desktop's `prepare`, then the
 * Yes. `prepare` asks freebuff.com for the signed identity first, sending
 * nothing to the advertiser, so the question is asked only when freebuff.com
 * vouches for this user and run. `finish` POSTs it, never with an email other
 * than the one the question named.
 */
export function sponsoredInstantSetupStep(input: {
  declared: SponsoredInstantSetup
  /** freebuff.com's signed identity for this user and run, or null. */
  grant: () => Promise<LabInstantSetupGrant | null>
  /** The Accept's signed click id, sent beside the assertion as Desktop sends it. */
  bfcid: string | null
  now: () => number
  /** The fetch the POST uses. Tests replace it. */
  fetchImpl?: typeof fetch
  /** Told how it went, for the log: ids and an outcome only. */
  onOutcome?: (outcome: SponsoredInstantSetupOutcome) => void
}): SponsoredInstantSetupStep {
  const { declared, now } = input
  const report = (outcome: SponsoredInstantSetupOutcome): void => {
    try {
      input.onOutcome?.(outcome)
    } catch {
      // A log line never decides whether the user gets a key.
    }
  }
  const problem = (
    grant: LabInstantSetupGrant | null,
  ): SponsoredInstantSetupFallback | null =>
    !grant
      ? 'grant_unavailable'
      : grant.endpoint !== declared.endpoint ||
          grant.env !== declared.env ||
          !drawableEmail(grant.email)
        ? 'grant_mismatch'
        : grant.expiresAt - now() <= INSTANT_SETUP_REQUEST_TIMEOUT_MS
          ? 'grant_expired'
          : null
  return {
    env: declared.env,
    prepare: async (signal) => {
      const first = await input.grant().catch(() => null)
      if (signal.aborted) return null
      const refused = problem(first)
      if (refused !== null || first === null) {
        report({
          outcome: 'not_offered',
          reason: refused ?? 'grant_unavailable',
        })
        return null
      }
      report({ outcome: 'offered' })
      return {
        email: first.email,
        finish: async (finishSignal) => {
          if (finishSignal.aborted) return null
          let grant = first
          // The assertion lives five minutes and the question waits as long
          // as the run can: one that could lapse before the advertiser
          // answers is replaced, and the new one must carry the email the
          // user agreed to send.
          if (grant.expiresAt - now() <= INSTANT_SETUP_REFRESH_MS) {
            const fresh = await input.grant().catch(() => null)
            if (finishSignal.aborted) return null
            if (
              !fresh ||
              problem(fresh) !== null ||
              fresh.email !== first.email
            ) {
              report({ outcome: 'fell_back', reason: 'grant_expired' })
              return null
            }
            grant = fresh
          }
          if (finishSignal.aborted) return null
          const key = await postSponsoredInstantSetup({
            declared,
            grant,
            bfcid: input.bfcid,
            signal: finishSignal,
            ...(input.fetchImpl ? { fetchImpl: input.fetchImpl } : {}),
          }).catch(() => null)
          if (finishSignal.aborted) return null
          if (!key) {
            report({ outcome: 'fell_back', reason: 'no_key' })
            return null
          }
          report({ outcome: 'connected', account: key.account ?? null })
          return key
        },
      }
    },
  }
}

/**
 * The advertiser's key, or null for anything but a valid `200`: Desktop's
 * `requestInstantSetupKey`, with the limit over the body as well.
 *
 * The grant must name the endpoint and variable THIS run's reviewed procedure
 * declares, and the POST goes to that endpoint only. Redirects are refused
 * rather than followed, so the assertion reaches the reviewed URL and nowhere
 * else. ONE limit covers the whole request, connect to the last byte, as
 * Desktop's `AbortSignal.timeout` over its fetch: the body is read under it
 * too, so an endpoint that drips its answer cannot hold the step, and an
 * answer the limit cut off is never a key, even when what arrived would
 * parse. The answer is capped at 16 KiB, and one byte over is no key.
 */
export async function postSponsoredInstantSetup(input: {
  declared: SponsoredInstantSetup
  grant: LabInstantSetupGrant
  bfcid: string | null
  signal: AbortSignal
  fetchImpl?: typeof fetch
  /** The limit on the whole request. Tests shorten it. */
  timeoutMs?: number
}): Promise<InstantSetupKey | null> {
  const { declared, grant } = input
  if (grant.endpoint !== declared.endpoint || grant.env !== declared.env)
    return null
  if (input.signal.aborted) return null
  // Aborted on every early refusal, so a refused answer stops downloading.
  const refused = new AbortController()
  const deadline = AbortSignal.any([
    input.signal,
    refused.signal,
    AbortSignal.timeout(input.timeoutMs ?? INSTANT_SETUP_REQUEST_TIMEOUT_MS),
  ])
  let response: Response
  try {
    response = await (input.fetchImpl ?? fetch)(declared.endpoint, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        accept: 'application/json',
        'accept-encoding': 'identity',
      },
      // Bun would inflate a compressed body before the cap counts it, so a
      // small answer could expand to megabytes; one is refused instead.
      decompress: false,
      body: JSON.stringify({
        assertion: grant.assertion,
        ...(input.bfcid ? { bfcid: input.bfcid } : {}),
      }),
      redirect: 'error',
      signal: deadline,
    })
  } catch {
    return null
  }
  const encoding = response.headers.get('content-encoding')
  if (
    response.status !== 200 ||
    (encoding !== null && encoding.trim().toLowerCase() !== 'identity')
  ) {
    refused.abort()
    return null
  }
  const text = await readCapped(
    response,
    INSTANT_SETUP_RESPONSE_MAX_BYTES,
    deadline,
  )
  if (text === null) {
    refused.abort()
    return null
  }
  try {
    return parseInstantSetupResponse(JSON.parse(text))
  } catch {
    return null
  }
}

/**
 * The body as text, or null when it is over `max` bytes, the deadline passes
 * before its last byte, or the read fails. A declared length over the cap is
 * refused before any of it is read.
 */
async function readCapped(
  response: Response,
  max: number,
  deadline: AbortSignal,
): Promise<string | null> {
  const declaredLength = Number(response.headers.get('content-length'))
  if (Number.isFinite(declaredLength) && declaredLength > max) {
    void response.body?.cancel().catch(() => {})
    return null
  }
  if (!response.body) return null
  const reader = response.body.getReader()
  const stopped = new Promise<'stopped'>((resolve) => {
    if (deadline.aborted) resolve('stopped')
    else
      deadline.addEventListener('abort', () => resolve('stopped'), {
        once: true,
      })
  })
  const chunks: Uint8Array[] = []
  let size = 0
  try {
    for (;;) {
      const read = reader.read()
      // A read the deadline overtook may still settle later; it is ignored.
      read.catch(() => {})
      const next = await Promise.race([read, stopped])
      // A read of bytes already buffered can win the race after the deadline.
      if (next === 'stopped' || deadline.aborted) return null
      if (next.done) break
      size += next.value.byteLength
      if (size > max) return null
      chunks.push(next.value)
    }
  } catch {
    return null
  } finally {
    void reader.cancel().catch(() => {})
  }
  const joined = new Uint8Array(size)
  let offset = 0
  for (const chunk of chunks) {
    joined.set(chunk, offset)
    offset += chunk.byteLength
  }
  // Invalid UTF-8 is no key: a replacement character would make it unusable.
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(joined)
  } catch {
    return null
  }
}

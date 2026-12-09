import {
  AD_EVENT_SAMPLE_RATE,
  FREEBUFF_EVENT_ID_HEADER,
  FREEBUFF_RENDER_DELAY_HEADER,
} from './ad-event-hygiene'

/** The only acknowledgement outcomes permitted in privacy-safe telemetry. */
export const FIRST_PARTY_VIEW_ACK_OUTCOMES = [
  'accepted',
  'deduped',
  'client_error',
  'server_error',
  'timeout',
  'network_error',
] as const

export const FIRST_PARTY_VIEW_ACK_CLIENT_FAMILIES = [
  'cli',
  'desktop',
  'web',
  'chat',
] as const

export type FirstPartyViewAckOutcome =
  (typeof FIRST_PARTY_VIEW_ACK_OUTCOMES)[number]
export type FirstPartyViewAckClientFamily =
  (typeof FIRST_PARTY_VIEW_ACK_CLIENT_FAMILIES)[number]

export type FirstPartyViewAckObservation = {
  surface: string
  placement_id: string
  outcome: FirstPartyViewAckOutcome
  attempt: 1 | 2 | 3
  duration_ms: number
  client_family: FirstPartyViewAckClientFamily
  /**
   * The `X-Freebuff-Event-Id` every attempt of this sequence carried
   * (COD-365). Axiom-only client telemetry is deduped at read on
   * (client_event_id, attempt). Absent only on observations from a build
   * that predates the header.
   */
  client_event_id?: string
  /** Always 1 today; see `AD_EVENT_SAMPLE_RATE`. Absent from old builds. */
  sample_rate?: number
  /**
   * COD-2257. The app the unit was shown in: `desktop` inside the installed
   * Desktop app's hosted workspace, `web` in a browser, so the ads board can
   * count hybrid Desktop's displays as Desktop. Absent from older builds and
   * native callers. A reporting label only.
   */
  client_app?: FirstPartyViewAckClientApp
}

export const FIRST_PARTY_VIEW_ACK_CLIENT_APPS = ['desktop', 'web'] as const
export type FirstPartyViewAckClientApp =
  (typeof FIRST_PARTY_VIEW_ACK_CLIENT_APPS)[number]

export type FirstPartyViewAckRequest = {
  /** Stable, opaque impression identity used to coalesce remounts. */
  token: string
  url: string
  surface: string
  placementId: string
  clientFamily: FirstPartyViewAckObservation['client_family']
  /** `client_app` on every attempt's observation; omit when unknown. */
  clientApp?: FirstPartyViewAckClientApp
  init?: RequestInit
  /**
   * The id minted for this logical event. Omit and the transport mints one;
   * either way it is captured once and sent as `X-Freebuff-Event-Id` on every
   * attempt, so the server can tell the retry that lost a race from a fresh
   * event. Pass it only to coordinate with a client-side event you already
   * emitted under the same id.
   */
  clientEventId?: string
  /**
   * Milliseconds from auction-response receipt to card mount on the client's
   * monotonic clock. Sent as `X-Freebuff-Render-Delay-Ms`; omitted when the
   * caller could not measure (the server stores NULL, never a derived value).
   */
  renderDelayMs?: number
  /** Browser callers opt in; native fetch implementations simply omit this. */
  keepalive?: boolean
  fetch?: FirstPartyAckFetch
  onAttempt?: (observation: FirstPartyViewAckObservation) => void
  /** Injectable only for deterministic focused tests. */
  sleep?: (ms: number) => Promise<void>
  /** Injectable only for deterministic focused tests. */
  now?: () => number
  /** Injectable only for deterministic focused tests. */
  attemptTimeoutMs?: number
}

export type FirstPartyAckFetch = (
  input: RequestInfo | URL,
  init?: RequestInit,
) => Promise<Response>

export const FIRST_PARTY_VIEW_ACK_TIMEOUT_MS = 2_000
/** Three two-second attempts and their bounded delays fit below this ceiling. */
export const FIRST_PARTY_VIEW_ACK_MAX_DURATION_MS = 10_000
/**
 * Completed tokens only need to suppress immediate StrictMode/remount repeats.
 * Bound the module-lifetime registry so a long-lived native process cannot
 * retain unbounded opaque token strings.
 */
export const MAX_COMPLETED_FIRST_PARTY_VIEW_ACK_TOKENS = 1_024
const RETRY_DELAYS_MS = [250, 1_000] as const
const completedTokens = new Set<string>()
const inFlightTokens = new Map<string, Promise<void>>()

function timeoutSignal(timeoutMs: number): {
  signal: AbortSignal
  cancel: () => void
} {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), timeoutMs)
  return { signal: controller.signal, cancel: () => clearTimeout(timer) }
}

function isDedupedResponse(response: Response, body: unknown): boolean {
  return (
    response.status === 208 ||
    response.headers.get('X-Freebuff-Ack-Outcome') === 'deduped' ||
    (typeof body === 'object' &&
      body !== null &&
      ((body as { acknowledgement?: unknown }).acknowledgement === 'deduped' ||
        (body as { alreadyRecorded?: unknown }).alreadyRecorded === true))
  )
}

async function responseBody(response: Response): Promise<unknown> {
  const contentType = response.headers.get('content-type') ?? ''
  if (!contentType.includes('application/json')) return null
  return response.json().catch(() => null)
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function markTokenCompleted(token: string): void {
  completedTokens.delete(token)
  while (completedTokens.size >= MAX_COMPLETED_FIRST_PARTY_VIEW_ACK_TOKENS) {
    const oldest = completedTokens.values().next().value
    if (oldest === undefined) break
    completedTokens.delete(oldest)
  }
  completedTokens.add(token)
}

/**
 * Best-effort acknowledgement transport for first-party ad views.
 *
 * The request's token, URL, headers and body are captured once. One
 * acknowledgement sequence is started while its token remains in the bounded
 * module-lifetime registry; each sequence makes up to three HTTP attempts.
 * Concurrent mounts share in-flight work. Callers deliberately do not await
 * this from render or navigation paths.
 */
export function acknowledgeFirstPartyView(
  request: FirstPartyViewAckRequest,
): Promise<void> {
  if (!request.token || completedTokens.has(request.token)) {
    return Promise.resolve()
  }
  const existing = inFlightTokens.get(request.token)
  if (existing) return existing

  const fetchImpl = request.fetch ?? globalThis.fetch
  // Captured ONCE, so all three attempts share the id (and the delay) for
  // free -- a retry is the same logical event, and the header says so.
  const clientEventId = request.clientEventId ?? crypto.randomUUID()
  const headers = new Headers(request.init?.headers)
  headers.set(FREEBUFF_EVENT_ID_HEADER, clientEventId)
  if (
    typeof request.renderDelayMs === 'number' &&
    Number.isFinite(request.renderDelayMs)
  ) {
    headers.set(
      FREEBUFF_RENDER_DELAY_HEADER,
      String(Math.max(0, Math.round(request.renderDelayMs))),
    )
  }
  const init = {
    ...request.init,
    headers,
    ...(request.keepalive ? { keepalive: true } : {}),
  }
  const run = (async () => {
    const now = request.now ?? Date.now
    const firstStartedAt = now()
    for (const index of [0, 1, 2] as const) {
      const attempt = (index + 1) as 1 | 2 | 3
      const timeout = timeoutSignal(
        request.attemptTimeoutMs ?? FIRST_PARTY_VIEW_ACK_TIMEOUT_MS,
      )
      let outcome: FirstPartyViewAckOutcome
      try {
        const response = await fetchImpl(request.url, {
          ...init,
          signal: timeout.signal,
        })
        const body = response.ok ? await responseBody(response) : null
        if (response.ok) {
          outcome = isDedupedResponse(response, body) ? 'deduped' : 'accepted'
        } else {
          outcome = response.status >= 500 ? 'server_error' : 'client_error'
        }
      } catch {
        outcome = timeout.signal.aborted ? 'timeout' : 'network_error'
      } finally {
        timeout.cancel()
      }

      try {
        request.onAttempt?.({
          surface: request.surface,
          placement_id: request.placementId,
          outcome,
          attempt,
          duration_ms: Math.min(
            FIRST_PARTY_VIEW_ACK_MAX_DURATION_MS,
            Math.max(0, now() - firstStartedAt),
          ),
          client_family: request.clientFamily,
          client_event_id: clientEventId,
          sample_rate: AD_EVENT_SAMPLE_RATE,
          ...(request.clientApp ? { client_app: request.clientApp } : {}),
        })
      } catch {
        // Observability is best-effort; a telemetry client must never alter
        // acknowledgement delivery or its retries.
      }
      const retryable =
        outcome === 'server_error' ||
        outcome === 'timeout' ||
        outcome === 'network_error'
      if (!retryable || attempt === 3) return
      await (request.sleep ?? delay)(
        attempt === 1 ? RETRY_DELAYS_MS[0] : RETRY_DELAYS_MS[1],
      )
    }
  })().finally(() => {
    markTokenCompleted(request.token)
    inFlightTokens.delete(request.token)
  })
  inFlightTokens.set(request.token, run)
  return run
}

/**
 * The longest a click report waits behind its own view ack: one full first
 * attempt plus margin. Past it the click goes anyway, and a view that lands
 * later is still inside the refund sweep's grace window.
 */
export const FIRST_PARTY_VIEW_BEFORE_CLICK_WAIT_MS = 2_500

/**
 * Resolve once this token's in-flight view ack has settled, or after
 * `maxWaitMs`, whichever comes first; at once when none is in flight.
 *
 * A click report awaits this before it is sent, so the server sees the view
 * first and does not score a real click `view_pending` or `view_after_click`
 * (ad click IVT). Only the REPORT waits: callers open the click URL without
 * waiting on it, so a slow network never delays the user's click.
 */
export function firstPartyViewAckSettled(
  token: string,
  maxWaitMs: number = FIRST_PARTY_VIEW_BEFORE_CLICK_WAIT_MS,
): Promise<void> {
  const inFlight = token ? inFlightTokens.get(token) : undefined
  if (!inFlight || maxWaitMs <= 0) return Promise.resolve()
  return new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, maxWaitMs)
    // A pending wait must never keep a CLI or server process alive.
    ;(timer as { unref?: () => void }).unref?.()
    const settle = () => {
      clearTimeout(timer)
      resolve()
    }
    void inFlight.then(settle, settle)
  })
}

/** Focused unit-test seam for the module-lifetime registry. */
export function resetFirstPartyViewAckRegistryForTests(): void {
  completedTokens.clear()
  inFlightTokens.clear()
}

/** Focused unit-test seam for asserting the completed-token bound. */
export function getCompletedFirstPartyViewAckTokenCountForTests(): number {
  return completedTokens.size
}

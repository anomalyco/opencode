import { nextFreebucksPriceChange } from '@codebuff/common/util/freebuff-price-changes'
import {
  getLimitedModelOffers,
  getRateLimitsByModel,
  getReferralInfo,
  getFreebucksInfo,
  getSubscriptionInfo,
} from '@codebuff/common/types/freebuff-session'
import { useEffect } from 'react'

import { startNewChat } from '../project-files'
import {
  getFreebuffModelDirectory,
  useFreebuffCatalogStore,
} from '../state/freebuff-catalog-store'
import {
  freebuffDefaultModelForSession,
  getSelectedFreebuffModel,
  persistFreebuffModelPick,
  useFreebuffModelStore,
} from '../state/freebuff-model-store'
import { useChatStore } from '../state/chat-store'
import { useFreebuffSessionStore } from '../state/freebuff-session-store'
import { getAuthTokenDetails } from '../utils/auth'
import { stopActiveRun } from '../utils/active-run'
import {
  deadLegacyFreebuffOwner,
  forgetFreebuffInstanceOwner,
  isFreebuffInstanceOwnedByDeadLocalProcess,
  recordFreebuffInstanceOwner,
} from '../utils/freebuff-instance-owner'
import { logger } from '../utils/logger'
import {
  consumeCrashedFreebuffSession,
  consumeFreebuffSessionRelaunch,
  forgetCrashRecordsFor,
  forgetLiveFreebuffSession,
  recordLiveFreebuffSession,
} from '../utils/freebuff-session-relaunch'
import {
  freebuffCliAttemptId,
  newFreebuffCliInstanceId,
} from '../utils/freebuff-session-identity'
import { getSystemMessage } from '../utils/message-history'
import {
  clearReferralCache,
  getCachedReferral,
  rememberReferral,
} from '../utils/freebuff-referral-cache'
import {
  callFreebuffSession,
  classifyFreebuffSessionRequestFailure,
  FreebuffSessionRequestError,
  holdsLiveFreebuffSlot,
  isFreebuffSessionTimeoutError,
  mergeCompactActiveSession,
} from '../utils/freebuff-session-api'
import {
  freebuffModelCatalogInitialLoad,
  noteFreebuffCatalogViewer,
} from '../utils/freebuff-model-catalog'
import {
  failedPollDelayMs,
  jitterPollIntervalMs,
} from '../utils/polling-backoff'

import type { FreebuffSessionResponse } from '../types/freebuff-session'
import type {
  FreebuffCountryBlockReason,
  FreebuffIpPrivacySignal,
} from '@codebuff/common/types/freebuff-session'

const POLL_INTERVAL_ACTIVE_MS = 30_000

/** Play the terminal bell so users get an audible notification on admission. */
const playAdmissionSound = () => {
  try {
    process.stdout.write('\x07')
  } catch {
    // Silent fallback — some terminals/pipes disallow writing to stdout.
  }
}

/** Picks the poll delay after a successful tick. Returns null when the state
 *  is terminal (no further polling). */
function nextDelayMs(next: FreebuffSessionResponse): number | null {
  const activeCadenceMs = jitterPollIntervalMs({
    intervalMs: POLL_INTERVAL_ACTIVE_MS,
  })
  switch (next.status) {
    case 'active':
      // Poll at the normal cadence, but ensure we land just after
      // `expires_at` so the transition shows up promptly instead of leaving
      // the countdown stuck at 0 for up to a full interval.
      return Math.max(
        1_000,
        Math.min(activeCadenceMs, next.remainingMs + 1_000),
      )
    case 'ended':
      // Inside the grace window we keep checking so the post-grace transition
      // (server returns `none`, we synthesize ended-no-instanceId) is prompt.
      return next.instanceId ? activeCadenceMs : null
    case 'none':
    case 'superseded':
    case 'takeover_prompt':
    case 'country_blocked':
    case 'banned':
    case 'model_locked':
    case 'rate_limited':
    case 'spend_limited':
    case 'ip_capped':
    case 'model_unavailable':
    case 'premium_slot_taken':
    case 'purchase_claim_released':
    case 'purchase_in_use':
    case 'purchase_capacity':
      return null
  }
}

// --- Poll-loop control surface ---------------------------------------------
//
// The hook below registers a controller object here on mount; module-level
// imperative functions (restart / mark superseded / mark ended / etc.) talk
// to it without going through React. Non-React callers (chat-completions
// gate, exit paths) hit those functions directly.

/** How the next tick should behave after a forced restart.
 *   - 'rejoin'  → POST: claim/rotate a seat (used after explicit end-and-rejoin
 *                 or when the chat gate kicks us back to the queue).
 *   - 'landing' → GET: drop to the model-picker (status 'none') so the user
 *                 reconfirms a model before rejoining. */
type RestartMode = 'rejoin' | 'landing'

interface PollController {
  refreshMetadata: () => Promise<void>
  /** Cancel the in-flight tick + timer and start a fresh one in `mode`. */
  restart: (mode: RestartMode, rotateClaim?: boolean) => Promise<void>
  apply: (next: FreebuffSessionResponse) => void
  abort: () => void
}

let controller: PollController | null = null

/**
 * The model of the most recent EXPLICIT user pick (startFreebuffSession),
 * consumed by the first server response that follows it. Lets the
 * `model_locked` branch tell a deliberate pick apart from a background
 * rejoin/race: only the former deserves a visible explanation. Cleared on
 * every response so a stale pick can never annotate a later, unrelated lock.
 */
let pendingExplicitPickModel: string | null = null

/** Read the current instance id for outgoing chat requests. Defined via
 *  `holdsLiveFreebuffSlot` so the two can't drift: an id exists exactly while
 *  we hold a live slot (active, or `ended` inside the server-side grace
 *  window where the row stays alive until `expires_at + grace`). */
export function getFreebuffInstanceId(): string | undefined {
  const current = useFreebuffSessionStore.getState().session
  if (!current || !holdsLiveFreebuffSlot(current)) return undefined
  return 'instanceId' in current ? current.instanceId : undefined
}

/** True when the session represents a server-side slot the caller is
 *  holding (active, or in the post-expiry grace window with a live
 *  instance id). Chat requests are only admissible in these states — once
 *  the slot is gone, `getFreebuffInstanceId` returns undefined and the
 *  server rejects the request — so the message queue gates on this before
 *  firing queued work. Same predicate gates DELETE on exit: outside these
 *  states there is no server row to release. */
export function toLandingSession(
  current: FreebuffSessionResponse | null,
): Extract<FreebuffSessionResponse, { status: 'none' }> {
  const accessTier =
    current && 'accessTier' in current ? current.accessTier : undefined
  const rateLimitsByModel = getRateLimitsByModel(current)
  const referral = accessTier
    ? (getReferralInfo(current) ?? getCachedReferral(accessTier))
    : undefined
  const countryCode =
    current && 'countryCode' in current ? current.countryCode : undefined
  const countryBlockReason =
    current && 'countryBlockReason' in current
      ? current.countryBlockReason
      : undefined
  const ipPrivacySignals =
    current && 'ipPrivacySignals' in current
      ? current.ipPrivacySignals
      : undefined
  // Carried over so the picker doesn't lose the limited-offer row for the one
  // frame between synthesizing this state and the GET that refreshes it. The
  // GET is authoritative: if the wave has since been spent, the next response
  // simply omits the offer and the row disappears.
  const limitedModelOffers = getLimitedModelOffers(current)
  // Same carry as rateLimitsByModel: the plan panel must not blink out
  // between dropping to the picker and the refreshing GET.
  const subscription = getSubscriptionInfo(current)
  // And the meter itself, for the same reason and with more at stake: without
  // this the picker falls back to session rings for the frame between the
  // synthesized state and the GET, which on a metered account is a different
  // product flickering into view.
  const freebucks = getFreebucksInfo(current)

  return {
    status: 'none',
    ...(accessTier ? { accessTier } : {}),
    ...(rateLimitsByModel ? { rateLimitsByModel } : {}),
    ...(referral ? { referral } : {}),
    ...(subscription ? { subscription } : {}),
    ...(freebucks !== undefined ? { freebucks } : {}),
    ...(limitedModelOffers.length > 0 ? { limitedModelOffers } : {}),
    ...(countryCode ? { countryCode } : {}),
    ...(countryBlockReason ? { countryBlockReason } : {}),
    ...(ipPrivacySignals ? { ipPrivacySignals } : {}),
  }
}

interface RestartOpts {
  /** Send-time admission owns a queued prompt and has already waited for the run to finish. */
  preserveQueue?: boolean
  resetChat?: boolean
  /** DELETE the held slot before restarting so the next POST starts clean. */
  releaseSlot?: boolean
}

async function restartFreebuffSession(
  mode: RestartMode,
  opts: RestartOpts = {},
): Promise<void> {
  // A reset changes chat ownership. Stop and checkpoint the old run before
  // resetting its store so late deltas cannot land in the next session.
  if (opts.resetChat || (opts.releaseSlot && !opts.preserveQueue)) {
    stopActiveRun('session-transition')
  }
  // Halt the running poll loop before we touch local stores or DELETE the
  // slot. Otherwise an in-flight GET could land mid-reset and overwrite
  // state, or the next scheduled tick could fire between DELETE and
  // restart() with stale assumptions. restart() re-aborts and re-arms
  // below; the extra abort here is cheap.
  const currentController = controller
  const currentToken = getAuthTokenDetails().token
  const currentSession = useFreebuffSessionStore.getState().session
  const currentAttempt = useFreebuffSessionStore.getState().pendingAdmission
  const stillCurrent = () =>
    controller === currentController &&
    getAuthTokenDetails().token === currentToken &&
    useFreebuffSessionStore.getState().session === currentSession
  currentController?.abort()
  if (opts.releaseSlot) {
    try {
      await useFreebuffSessionStore.getState().releaseSlot()
    } catch (error) {
      if (!stillCurrent()) throw error
      // Keep the chat and held instance: the server may already have credited
      // the refund. A retry must use that same instance to recover its receipt.
      useChatStore
        .getState()
        .setMessages((messages) => [
          ...messages,
          getSystemMessage(
            `Could not confirm the session ended. Retry /end-session. ${error instanceof Error ? error.message : String(error)}`,
          ),
        ])
      throw error
    }
  }
  if (!stillCurrent()) return
  // DELETE confirmed that the old slot is gone. Do not leave it looking live
  // while the replacement POST runs: if that reply is lost, cancellation must
  // target the NEW pending attempt, not the already-released old instance.
  if (opts.releaseSlot) currentController?.apply(toLandingSession(currentSession))
  if (opts.resetChat) {
    useChatStore.getState().reset()
    // Rotate the chat id like /new does, so the next session saves to its own
    // directory instead of overwriting this conversation in /history.
    startNewChat()
  }
  await currentController?.restart(
    mode,
    Boolean(
      opts.releaseSlot &&
      (holdsLiveFreebuffSlot(currentSession) || currentAttempt),
    ),
  )
}

/**
 * Re-POST to the server (rejoining the queue / rotating the instance id).
 * Pass `resetChat: true` to also wipe local chat history — used when
 * rejoining after a session ended so the next admitted session starts fresh.
 */
export function refreshFreebuffSession(
  opts: { resetChat?: boolean } = {},
): Promise<void> {
  return restartFreebuffSession('rejoin', {
    resetChat: opts.resetChat,
    releaseSlot: useFreebuffSessionStore.getState().session?.status === 'ended',
  })
}

/**
 * Drop back to the pre-join landing state (model picker) instead of auto
 * re-queuing. Used after a session ends: the user lands on the picker so
 * they consciously choose a model and hit Enter to join, rather than being
 * silently re-queued for whatever model they last used.
 */
export function returnToFreebuffLanding(
  opts: { resetChat?: boolean; preserveQueue?: boolean } = {},
): Promise<void> {
  return restartFreebuffSession('landing', {
    resetChat: opts.resetChat,
    preserveQueue: opts.preserveQueue,
    releaseSlot: true,
  })
}

/** Read-only refresh for the chat picker and first-send pricing check. */
export function refreshFreebuffSessionMetadata(): Promise<void> {
  return controller?.refreshMetadata() ?? Promise.resolve()
}

/** Resolve the model an explicit picker action will send to session admission. */
export function resolveFreebuffModelPickForSession(
  model: string,
  session: FreebuffSessionResponse | null,
) {
  const accessTier =
    session && 'accessTier' in session ? session.accessTier : 'full'
  // `subscription.tierId` is the server's authoritative entitlement verdict.
  // The picker uses the same signal to show plan models at limited access, so
  // the explicit-pick path must preserve those models instead of coercing them
  // back to MiMo before the session POST.
  const hasPaidSubscription = Boolean(getSubscriptionInfo(session)?.tierId)
  // In catalog mode the rows are already this viewer's, so this only maps a
  // stray id onto its row (or the recommendation).
  return getFreebuffModelDirectory().resolveForAccessTier(
    model,
    accessTier,
    hasPaidSubscription,
  )
}

/** Reconcile the picker selection when fresh session state arrives. */
export function resolveFreebuffModelSelectionForSession(
  selectedModel: string,
  session: FreebuffSessionResponse,
  hasExplicitPick: boolean,
) {
  if (session.status === 'active') return session.model
  if (session.status === 'none' && !hasExplicitPick) {
    return freebuffDefaultModelForSession(session)
  }
  if (session.status === 'none' && session.accessTier === 'limited') {
    return resolveFreebuffModelPickForSession(selectedModel, session)
  }
  return selectedModel
}

/**
 * Admit the requested model. Chat calls this on send after any spending/switch
 * confirmation; legacy picker callers may still admit directly. A deliberate
 * model_locked response is handled by the poll controller below.
 */
export function startFreebuffSession(
  model: string,
  opts: { preserveQueue?: boolean; persistSelection?: boolean } = {},
): Promise<void> {
  // Chat already persists explicit picker choices. Its send path opts out of
  // persistence so an automatic access-tier fallback cannot replace that choice.
  const current = useFreebuffSessionStore.getState().session
  const resolved = resolveFreebuffModelPickForSession(model, current)
  // Remember that the next POST is a deliberate pick, so a `model_locked`
  // rejection explains itself in chat instead of reverting silently.
  pendingExplicitPickModel = resolved
  useFreebuffModelStore.getState().setSelectedModel(resolved)
  if (opts.persistSelection !== false) persistFreebuffModelPick(resolved)
  return restartFreebuffSession('rejoin', {
    preserveQueue: opts.preserveQueue,
    releaseSlot: current?.status === 'active' && current.model !== resolved,
  })
}

let takeoverInFlight: Promise<void> | null = null

export function takeOverFreebuffSession(): Promise<void> {
  if (takeoverInFlight) return takeoverInFlight

  const { session } = useFreebuffSessionStore.getState()
  if (session?.status !== 'takeover_prompt') {
    return Promise.resolve()
  }

  useFreebuffModelStore.getState().setSelectedModel(session.model)
  takeoverInFlight = restartFreebuffSession('rejoin').finally(() => {
    takeoverInFlight = null
  })
  return takeoverInFlight
}

export function markFreebuffSessionSuperseded(): void {
  controller?.abort()
  controller?.apply({ status: 'superseded' })
}

/** Flip into the terminal `country_blocked` state from outside the poll loop.
 *  Used when the chat-completions gate rejects on country even though the
 *  session-level country check did not catch the request first.
 *  Transitioning the session state here unmounts the Chat surface in favor of
 *  the landing screen's country_blocked message, so the user can't keep typing
 *  and sending doomed requests. */
export function markFreebuffSessionCountryBlocked(params: {
  countryCode: string
  countryBlockReason?: FreebuffCountryBlockReason
  ipPrivacySignals?: FreebuffIpPrivacySignal[]
}): void {
  controller?.abort()
  controller?.apply({ status: 'country_blocked', ...params })
  // Best-effort DELETE so we don't hold a session row the server is already
  // refusing to serve at chat time.
  useFreebuffSessionStore
    .getState()
    .releaseSlot()
    .catch(() => {})
}

/** Flip into the local `ended` state without an instanceId (server has lost
 *  our row). The chat surface stays mounted with the rejoin banner.
 *  Preserves any `rateLimitsByModel` snapshot from the prior session so the
 *  banner can show today's session count without an extra fetch. */
export function markFreebuffSessionEnded(): void {
  controller?.abort()
  const current = useFreebuffSessionStore.getState().session
  const rateLimitsByModel = getRateLimitsByModel(current)
  controller?.apply({
    status: 'ended',
    accessTier:
      current && 'accessTier' in current ? current.accessTier : undefined,
    rateLimitsByModel,
    subscription: getSubscriptionInfo(current),
    // The post-session banner and the picker behind it both read the meter.
    freebucks: getFreebucksInfo(current),
  })
}

interface UseFreebuffSessionResult {
  session: FreebuffSessionResponse | null
  failure: ReturnType<typeof useFreebuffSessionStore.getState>['failure']
  /** The last ended hour's refund: a settled amount, or null when unknown. */
  lastRefund: number | null
  refundPending: boolean
}

/**
 * Manages the freebuff session lifecycle:
 *   - GET on mount to probe state; chat admits only when the user sends
 *   - ordinary sessions use a private multi-session claim, sharing Desktop's
 *     account capacity; limited-offer campaigns retain their single-session path
 *   - polls GET while active to keep state fresh
 *   - re-POSTs on explicit refresh (chat gate rejected us, user switched
 *     models, user rejoined after ending)
 *   - DELETE on unmount so the slot frees up for the next user
 *   - plays a bell on admission to an active session
 */
export function useFreebuffSession({
  enabled = true,
}: { enabled?: boolean } = {}): UseFreebuffSessionResult {
  const session = useFreebuffSessionStore((s) => s.session)
  const failure = useFreebuffSessionStore((s) => s.failure)
  const lastRefund = useFreebuffSessionStore((s) => s.lastRefund)
  const pendingRefund = useFreebuffSessionStore((s) => s.pendingRefund)
  useEffect(() => {
    if (!enabled || !pendingRefund) return
    let cancelled = false
    let timer: ReturnType<typeof setTimeout>
    const poll = async () => {
      try {
        await useFreebuffSessionStore.getState().refreshRefund()
      } catch {
        /* Keep the pending receipt for a later retry. */
      }
      if (!cancelled) timer = setTimeout(poll, 3000)
    }
    timer = setTimeout(poll, 3000)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [enabled, pendingRefund])

  useEffect(() => {
    const { setSession, setFailure } = useFreebuffSessionStore.getState()

    if (!enabled) {
      // BYOK never gates on a free session; leave the store empty.
      setSession(null)
      return
    }

    const { token } = getAuthTokenDetails()
    if (!token) {
      logger.warn(
        {},
        '[freebuff-session] No auth token; skipping free-session admission',
      )
      setFailure({
        type: 'other',
        message: 'Not authenticated',
        retry: null,
        outcomeUnknown: false,
      })
      return
    }

    let cancelled = false
    let abortController = new AbortController()
    let timer: ReturnType<typeof setTimeout> | null = null
    let previousStatus: FreebuffSessionResponse['status'] | null = null
    // A compact response for an unexpected session identity has no safe quota
    // snapshot to retain, so force exactly one rich poll to restore it.
    let needsFullActivePoll = false
    let restartGeneration = 0
    let consecutiveFailures = 0
    let protocolRefreshPending = false
    // An update restart hands its claim over explicitly; a crash leaves only
    // the dead process's record. Either way the hour already bought resumes.
    const updateHandoff = consumeFreebuffSessionRelaunch(token)
    if (updateHandoff) forgetCrashRecordsFor(updateHandoff.instanceId)
    const relaunch = updateHandoff ?? consumeCrashedFreebuffSession(token)
    if (relaunch) {
      logger.info(
        { model: relaunch.model, via: updateHandoff ? 'update' : 'crash' },
        '[freebuff-session] resuming the hour a previous CLI left behind',
      )
    }
    // The first request waits (bounded) for the first catalog, so it goes out
    // in the protocol this process will keep speaking and the relaunch record
    // (a key or an id, whichever mode wrote it) resolves in the right one.
    // Null when there is nothing to wait for, which keeps this synchronous.
    const catalogLoad = freebuffModelCatalogInitialLoad()
    const afterCatalog = (run: () => void) => {
      if (!catalogLoad) {
        run()
        return
      }
      void catalogLoad.then(() => {
        if (!cancelled) run()
      })
    }
    let claimId = relaunch?.instanceId ?? newFreebuffCliInstanceId()
    let attemptedModel: string | undefined = relaunch?.model
    let claimRetired = false
    if (relaunch)
      afterCatalog(() => {
        useFreebuffModelStore.getState().setSelectedModel(relaunch.model)
        // A record written before the catalog names its model by id; the
        // claim's model is that id's row now, or a rejoin of the same model
        // would read as a switch and end the hour being resumed.
        const directory = getFreebuffModelDirectory()
        if (directory.catalog)
          attemptedModel = directory.row(relaunch.model)?.key ?? relaunch.model
      })
    // Cross-protocol update restart: an old launcher replaced a pre-multi-
    // session binary (0.0.196 and earlier), which kept its LEGACY hour for the
    // relaunch but could leave no `cli:` handoff. The first tick probes that
    // instance with a legacy GET; if this account holds it, active, the
    // startup takeover below rotates it on the same expiry (no purchase) and
    // the session stays legacy until a restart (end, rejoin, model switch)
    // returns this process to ordinary `cli:` claims. Anything else falls back
    // to the fresh-claim startup.
    let legacyProbe: string | undefined = relaunch
      ? undefined
      : deadLegacyFreebuffOwner(token)
    let legacyHour = false
    // Method for the NEXT tick. GET is read-only; POST claims/rotates a seat.
    // Startup is GET (probe before committing). After any POST completes we
    // flip back to GET. refresh() sets it to 'POST' for explicit join/rejoin;
    // the startup takeover branch does the same when the probe finds a seat.
    let nextMethod: 'GET' | 'POST' = 'GET'

    const apply = (next: FreebuffSessionResponse) => {
      rememberReferral(next)
      // A new access tier or plan changes which rows the catalog lists.
      noteFreebuffCatalogViewer(next)
      const selectedModel = getSelectedFreebuffModel()
      const resolvedModel = resolveFreebuffModelSelectionForSession(
        selectedModel,
        next,
        useFreebuffModelStore.getState().hasExplicitPick,
      )
      if (resolvedModel !== selectedModel) {
        useFreebuffModelStore.getState().setSelectedModel(resolvedModel)
      }
      if (next.status === 'active' && !freebuffCliAttemptId(next.instanceId)) {
        recordFreebuffInstanceOwner(next.instanceId, token)
      }
      if (next.status === 'active' && freebuffCliAttemptId(next.instanceId)) {
        recordLiveFreebuffSession(next, token)
      } else {
        forgetLiveFreebuffSession()
      }
      // A refusal carries no `freebucks` block of its own, and the landing
      // decides its wording by that block: without the carry, the monthly
      // wall read "You've used 2500 of 2500 sessions this month" — the
      // dollar allowance in cents, in the pool's shape, with the meter
      // forgotten. The block we hold is still the account's.
      if (
        (next.status === 'rate_limited' || next.status === 'spend_limited') &&
        getFreebucksInfo(next) === undefined
      ) {
        const carried = getFreebucksInfo(
          useFreebuffSessionStore.getState().session,
        )
        setSession(
          carried !== undefined ? { ...next, freebucks: carried } : next,
        )
      } else {
        setSession(next)
      }
      setFailure(null)
      previousStatus = next.status
      if (protocolRefreshPending) {
        protocolRefreshPending = false
        setTimeout(() => {
          if (!cancelled) refreshForProtocol()
        }, 0)
      }
    }

    const clearTimer = () => {
      if (timer) {
        clearTimeout(timer)
        timer = null
      }
    }

    const schedule = (ms: number) => {
      if (cancelled) return
      clearTimer()
      timer = setTimeout(tick, ms)
    }

    const tick = async () => {
      if (cancelled) return
      const method = nextMethod
      const model = getSelectedFreebuffModel()
      const probingLegacy = legacyProbe
      const multiSession =
        probingLegacy === undefined &&
        !legacyHour &&
        !getFreebuffModelDirectory().isLimitedOffer(model)
      const instanceId = multiSession
        ? claimId
        : (probingLegacy ?? getFreebuffInstanceId())
      const currentSession = useFreebuffSessionStore.getState().session
      const takeoverInstanceId =
        currentSession?.status === 'takeover_prompt'
          ? currentSession.currentInstanceId
          : undefined
      const compact =
        method === 'GET' && previousStatus === 'active' && !needsFullActivePoll
      const fetchController = abortController
      const generation = restartGeneration
      try {
        if (method === 'POST' && multiSession) {
          attemptedModel = model
          useFreebuffSessionStore
            .getState()
            .setPendingAdmission({ instanceId: claimId, token })
        }
        const next = await callFreebuffSession(method, token, {
          signal: fetchController.signal,
          instanceId,
          multiSession,
          takeoverInstanceId,
          model,
          compact,
        })
        if (
          cancelled ||
          fetchController.signal.aborted ||
          generation !== restartGeneration
        ) {
          return
        }
        consecutiveFailures = 0
        if (probingLegacy !== undefined) {
          legacyProbe = undefined
          const adoptable =
            next.status === 'active' &&
            next.instanceId === probingLegacy &&
            getFreebuffModelDirectory().isPickerModel(next.model) &&
            !getFreebuffModelDirectory().isLimitedOffer(next.model)
          if (!adoptable) {
            // Not this account's live hour (ended, expired, superseded, or a
            // trial the legacy path already owns): never show that verdict,
            // just start the way this binary always has.
            if (next.status !== 'active')
              forgetFreebuffInstanceOwner(probingLegacy)
            nextMethod = 'GET'
            schedule(0)
            return
          }
          logger.info(
            { model: next.model },
            '[freebuff-session] resuming the legacy hour a pre-multi-session CLI left behind',
          )
          legacyHour = true
          // Falls through to the startup takeover branch below.
        } else if (
          legacyHour &&
          method === 'POST' &&
          previousStatus === null &&
          next.status !== 'active'
        ) {
          // The adoption itself was refused. Never let a follow-up branch turn
          // that into a purchase nobody picked: land on the picker instead.
          legacyHour = false
          nextMethod = 'GET'
          schedule(0)
          return
        }
        if (
          method === 'GET' &&
          previousStatus === null &&
          relaunch &&
          next.status === 'none'
        ) {
          // The preserved claim was released/expired while updating. A fresh
          // user selection must use a fresh single-use identity.
          claimRetired = true
        }
        if (
          next.status === 'premium_slot_taken' ||
          next.status === 'purchase_in_use' ||
          next.status === 'purchase_capacity'
        ) {
          apply({
            status: 'takeover_prompt',
            model: next.requestedModel,
            currentInstanceId: next.currentInstanceId,
            message:
              next.status === 'purchase_in_use'
                ? 'Your paid session is in use elsewhere. Take over to move it here and stop its current instance.'
                : next.status === 'purchase_capacity' &&
                    next.slotLimit === 1 &&
                    next.accessTier === 'limited'
                  ? 'Limited access without a subscription allows one session across CLI and Desktop. Take over to stop the other session and use it here.'
                  : 'Your concurrent-session limit across CLI and Desktop is reached. Take over to stop another session and use its slot here.',
          })
          nextMethod = 'GET'
          return
        }
        if (next.status === 'purchase_claim_released') {
          // A released claim is single-use. Wait for an explicit selection;
          // never turn a remote takeover into an automatic purchase loop.
          claimRetired = true
          apply(toLandingSession(currentSession))
          setFailure({
            type: 'other',
            message:
              'This session was released. Choose a model to start a new session.',
            retry: null,
            outcomeUnknown: false,
          })
          return
        }
        // After any successful call, default back to GET polling. The
        // takeover and model_locked branches below override this when they
        // need another POST.
        nextMethod = 'GET'

        // Consume the explicit-pick marker: it annotates exactly the first
        // response after a user pick, whatever that response turns out to be.
        const explicitPickModel = pendingExplicitPickModel
        pendingExplicitPickModel = null

        // The session is model-locked server-side: an active session on
        // another model rejects the switch. Two cases:
        //   - DELIBERATE pick (the explicit-pick marker was set): honor the
        //     click — end the locked session (usually a stale row from a
        //     crashed CLI; read its instance before deleting) and
        //     re-claim on the requested model. The marker is consume-once,
        //     so if the retried POST races another instance back into
        //     model_locked we take the revert branch instead of looping.
        //   - Background rejoin racing an admission: revert the local
        //     selection so the active session stays intact. Reverting a
        //     deliberate pick silently made "I clicked GLM 5.2 and it
        //     switched to DeepSeek V4 Flash" a recurring bug report
        //     (2026-07-30): sessions live 1h even when idle, so users
        //     constantly pick a model while a row is still active.
        if (next.status === 'model_locked') {
          if (explicitPickModel && explicitPickModel !== next.currentModel) {
            const directory = getFreebuffModelDirectory()
            const current = directory.get(next.currentModel).displayName
            const requested = directory.get(explicitPickModel).displayName
            let released = false
            try {
              const held = await callFreebuffSession('GET', token, {
                signal: fetchController.signal,
                instanceId,
                multiSession,
              })
              if (
                !cancelled &&
                !fetchController.signal.aborted &&
                generation === restartGeneration &&
                held.status === 'active' &&
                held.model === next.currentModel
              ) {
                await useFreebuffSessionStore
                  .getState()
                  .releaseSlot(held, fetchController.signal)
                released = true
              }
            } catch {
              // DELETE failed — fall through to the revert-with-explanation
              // path below rather than stranding the user mid-switch.
            }
            if (
              cancelled ||
              fetchController.signal.aborted ||
              generation !== restartGeneration
            ) {
              return
            }
            if (released) {
              if (multiSession) {
                claimId = newFreebuffCliInstanceId()
                attemptedModel = undefined
              }
              useChatStore
                .getState()
                .setMessages((prev) => [
                  ...prev,
                  getSystemMessage(
                    `Ended your previous session on ${current} and switched to ${requested}.`,
                  ),
                ])
              nextMethod = 'POST'
              schedule(0)
              return
            }
            useChatStore
              .getState()
              .setMessages((prev) => [
                ...prev,
                getSystemMessage(
                  `You're already in an active session on ${current}, and ending it failed, so the switch to ${requested} was not applied. Run /end-session, then pick ${requested}. (Sessions end on their own after 1 hour.)`,
                ),
              ])
          }
          useFreebuffModelStore.getState().setSelectedModel(next.currentModel)
          schedule(0)
          return
        }
        if (next.status === 'model_unavailable') {
          // A spent daily limit is a stop, never a fallback: the user was
          // quoted THIS model's price (see dailyLimitReached).
          if (
            next.updateRequired ||
            next.purchasesPaused ||
            next.dailyLimitReached
          ) {
            apply(toLandingSession(currentSession))
            setFailure({
              type: 'other',
              message: next.availableHours,
              retry: null,
              outcomeUnknown: false,
            })
            return
          }
          // Server says the requested model isn't available right now. Flip
          // to the always-available fallback for this run. In-memory only —
          // `setSelectedModel` doesn't persist, so the user's saved preference
          // is preserved for their next launch.
          //
          // A limited-offer model gets a sentence about it. Silence is fine for
          // deployment hours (the picker row says when they open), but here the
          // user pressed Enter on a row that was on screen a second ago and
          // would otherwise land on a different model with no explanation —
          // they lost a race for the wave's last slot.
          //
          // A WITHDRAWN model gets one too, and for a stronger reason: the
          // flip below is permanent for that pick, so silence would leave the
          // user's picker row looking fine forever while every session quietly
          // started somewhere else.
          if (next.withdrawn) {
            useChatStore
              .getState()
              .setMessages((prev) => [
                ...prev,
                getSystemMessage(
                  getFreebuffModelDirectory().withdrawnMessage(
                    next.requestedModel,
                  ),
                ),
              ])
          } else if (
            getFreebuffModelDirectory().isLimitedOffer(next.requestedModel)
          ) {
            const requested = getFreebuffModelDirectory().get(
              next.requestedModel,
            ).displayName
            useChatStore
              .getState()
              .setMessages((prev) => [
                ...prev,
                getSystemMessage(
                  next.limitedOfferReason === 'used'
                    ? `You've used your one ${requested} trial session. Switching to another model.`
                    : `${requested}'s trial is currently unavailable. Switching to another model.`,
                ),
              ])
          }
          useFreebuffModelStore
            .getState()
            .setSelectedModel(getFreebuffModelDirectory().fallbackModelId)
          // The unavailable response came from a POST attempt. Re-POST with
          // the fallback model; a GET would only redisplay the old ended row
          // and leave the restart banner stuck in its pending state.
          nextMethod = 'POST'
          schedule(0)
          return
        }

        // Startup takeover: the initial probe GET saw we already hold a seat
        // (from a prior CLI instance). Stop here and ask before POSTing to
        // rotate our instance id; otherwise opening a second freebuff would
        // immediately supersede the first one.
        // `previousStatus === null` fences this to the very first tick only.
        // Pin the selected model to whatever the server thinks we're on so
        // an explicit takeover preserves our queue position instead of
        // switching queues.
        if (
          !multiSession &&
          method === 'GET' &&
          previousStatus === null &&
          next.status === 'active'
        ) {
          useFreebuffModelStore.getState().setSelectedModel(next.model)
          // A fast restart after Ctrl+C can observe the old server row before
          // best-effort DELETE lands. If the row belongs to a dead local
          // process, silently do the same POST as the Take over button.
          if (isFreebuffInstanceOwnedByDeadLocalProcess(next.instanceId)) {
            nextMethod = 'POST'
            schedule(0)
            return
          }
          if (legacyHour) {
            // The owner came back to life between the probe and here: never
            // offer to take a live process's hour. Start fresh instead.
            legacyHour = false
            nextMethod = 'GET'
            schedule(0)
            return
          }
          apply({ status: 'takeover_prompt', model: next.model })
          return
        }

        // Bell on admission: the user committed to a model on the landing
        // screen (status 'none'), which POSTs and lands them straight on an
        // active session (admission is immediate).
        if (previousStatus === 'none' && next.status === 'active') {
          playAdmissionSound()
        }

        // active|ended → none means we've passed the server's hard cutoff.
        // Synthesize a no-instanceId ended state so the chat surface stays
        // mounted with the Enter-to-rejoin banner instead of looping back
        // through the landing screen. Carry forward whichever rate-limit
        // snapshot we have — preferring the fresh `none` snapshot, falling
        // back to whatever was on the prior active/ended row — so the
        // banner's "N of M used today" line stays populated.
        if (
          (previousStatus === 'active' || previousStatus === 'ended') &&
          next.status === 'none'
        ) {
          const current = useFreebuffSessionStore.getState().session
          const rateLimitsByModel =
            next.rateLimitsByModel ?? getRateLimitsByModel(current)
          apply({
            status: 'ended',
            accessTier:
              next.accessTier ??
              (current && 'accessTier' in current
                ? current.accessTier
                : undefined),
            rateLimitsByModel,
            subscription:
              getSubscriptionInfo(next) ?? getSubscriptionInfo(current),
            // Prefer the fresh block: a session that just ended was CHARGED,
            // so the server's balance is newer than the one we were holding.
            freebucks:
              next.freebucks !== undefined
                ? next.freebucks
                : getFreebucksInfo(current),
          })
          return
        }

        if (compact && next.status === 'active') {
          const merged = mergeCompactActiveSession(
            useFreebuffSessionStore.getState().session,
            next,
          )
          needsFullActivePoll = merged === null
          apply(merged ?? next)
        } else {
          needsFullActivePoll = false
          apply(next)
        }
        if (needsFullActivePoll) {
          schedule(0)
          return
        }
        const priceDelay =
          nextFreebucksPriceChange(getFreebucksInfo(next)) - Date.now()
        const delay = Math.min(
          nextDelayMs(next) ?? Infinity,
          Math.max(0, priceDelay),
        )
        if (Number.isFinite(delay)) schedule(delay)
      } catch (err) {
        if (
          cancelled ||
          fetchController.signal.aborted ||
          generation !== restartGeneration
        ) {
          return
        }
        if (
          probingLegacy !== undefined ||
          (legacyHour && previousStatus === null)
        ) {
          // An unanswered adoption is ambiguous: fall back to a fresh claim.
          legacyProbe = undefined
          legacyHour = false
          nextMethod = 'GET'
          schedule(0)
          return
        }
        const msg = err instanceof Error ? err.message : String(err)
        consecutiveFailures++
        const disposition = classifyFreebuffSessionRequestFailure(method, err)
        const shouldRetry = disposition === 'retry'
        const retryAfterMs =
          err instanceof FreebuffSessionRequestError
            ? err.retryAfterMs
            : undefined
        const delayMs = shouldRetry
          ? failedPollDelayMs({
              consecutiveFailures,
              retryAfterMs,
            })
          : null
        logger.warn(
          { error: msg, method, consecutiveFailures, delayMs, shouldRetry },
          shouldRetry
            ? '[freebuff-session] fetch failed; backing off'
            : '[freebuff-session] fetch failed; automatic retry stopped',
        )
        const retry =
          delayMs === null
            ? null
            : {
                attempt: consecutiveFailures + 1,
                retryAtMs: Date.now() + delayMs,
              }
        const failure = {
          message: msg,
          retry,
          outcomeUnknown: disposition === 'unknown',
        }
        if (err instanceof FreebuffSessionRequestError) {
          setFailure({
            ...failure,
            type: 'http',
            statusCode: err.statusCode,
          })
        } else if (isFreebuffSessionTimeoutError(err)) {
          setFailure({ ...failure, type: 'timeout' })
        } else {
          setFailure({ ...failure, type: 'other' })
        }
        if (delayMs !== null) schedule(delayMs)
      }
    }

    controller = {
      refreshMetadata: async () => {
        const current = useFreebuffSessionStore.getState().session
        const generation = restartGeneration
        const signal = abortController.signal
        const response = await callFreebuffSession('GET', token, {
          signal,
          instanceId: getFreebuffInstanceId() ?? claimId,
          multiSession:
            !legacyHour &&
            !getFreebuffModelDirectory().isLimitedOffer(
              getSelectedFreebuffModel(),
            ),
        })
        if (cancelled || signal.aborted || generation !== restartGeneration ||
            useFreebuffSessionStore.getState().session !== current) return
        // Refresh an idle catalog without adopting a different process's slot.
        if (!holdsLiveFreebuffSlot(current) && response.status === 'active') {
          apply(toLandingSession(response))
        } else if (holdsLiveFreebuffSlot(current) && response.status === 'none') {
          apply({ ...toLandingSession(response), status: 'ended' })
        } else {
          apply(response)
        }
      },
      restart: async (mode, rotateClaim = false) => {
        const generation = ++restartGeneration
        // An end, a switch or a rejoin after expiry leaves the adopted legacy
        // hour behind (the caller released it if it was live), so the next
        // admission is an ordinary `cli:` claim. Only a plain re-sync of the
        // hour still held stays legacy: a `cli:` POST there would buy one.
        legacyProbe = undefined
        legacyHour =
          legacyHour &&
          mode === 'rejoin' &&
          !rotateClaim &&
          holdsLiveFreebuffSlot(useFreebuffSessionStore.getState().session)
        clearTimer()
        // Abort any in-flight fetch so it can't race us and overwrite state.
        abortController.abort()
        abortController = new AbortController()
        // Cancel the exact prior attempt before replacing its identity, even
        // if its POST response was lost. The server tombstones this attempt so
        // a delayed admission cannot buy an orphaned hour after the DELETE.
        if (
          !rotateClaim &&
          attemptedModel &&
          (mode === 'landing' ||
            useFreebuffSessionStore.getState().session?.status === 'ended' ||
            attemptedModel !== getSelectedFreebuffModel())
        ) {
          try {
            const ended = await callFreebuffSession('DELETE', token, {
              instanceId: claimId,
              signal: abortController.signal,
            })
            if (ended.status !== 'ended')
              throw new Error('Could not confirm the previous session ended.')
          } catch (error) {
            if (cancelled || generation !== restartGeneration) return
            setFailure({
              type: 'other',
              message: error instanceof Error ? error.message : String(error),
              retry: null,
              outcomeUnknown: true,
            })
            return
          }
          if (cancelled || generation !== restartGeneration) return
          rotateClaim = true
        }
        if (rotateClaim || claimRetired) {
          if (
            useFreebuffSessionStore.getState().pendingAdmission?.instanceId ===
            claimId
          )
            useFreebuffSessionStore.getState().setPendingAdmission(null)
          claimId = newFreebuffCliInstanceId()
          attemptedModel = undefined
          claimRetired = false
        }
        // Reset previousStatus so the admission bell still fires after
        // a forced restart, and so the active|ended → none synthesis below
        // doesn't bounce a 'landing' restart straight back to 'ended'.
        previousStatus = null
        needsFullActivePoll = false
        consecutiveFailures = 0
        setFailure(null)
        if (mode === 'landing') {
          nextMethod = 'GET'
          // Land on the picker immediately. We can't go through the normal
          // tick/apply path because a server-side row that hasn't been
          // swept yet would trip the startup-takeover branch into an
          // auto-POST — the exact silent-rejoin this mode exists to
          // prevent. But the picker still needs live quota snapshots, so kick
          // off a fire-and-forget GET and extract only picker metadata from
          // the response, ignoring whatever status it claims. Polling resumes
          // when the user commits to a model via startFreebuffSession.
          const landingSession = toLandingSession(
            useFreebuffSessionStore.getState().session,
          )
          apply(landingSession)
          const fetchController = abortController
          callFreebuffSession('GET', token, {
            signal: fetchController.signal,
            instanceId: claimId,
            multiSession: true,
          })
            .then((response) => {
              if (
                cancelled ||
                fetchController.signal.aborted ||
                generation !== restartGeneration
              ) {
                return
              }
              if (response.status === 'none') {
                // Preserve cached quota/location fields only when the tier is
                // unchanged (or an older response omitted it). Fresh response
                // fields win through the following object spread.
                const canReuseLandingMetadata =
                  response.accessTier === undefined ||
                  response.accessTier === landingSession.accessTier
                apply({
                  ...(canReuseLandingMetadata ? landingSession : {}),
                  ...response,
                  status: 'none',
                  accessTier: response.accessTier ?? landingSession.accessTier,
                  // A clean `none` response is authoritative for referral
                  // state. Do not retain the cached landing value when the
                  // server omits it (program disabled / identity removed).
                  referral: response.referral,
                  freebucks: getFreebucksInfo(response),
                })
              }
            })
            .catch(() => {
              // Silent — blank hints are acceptable if the fetch fails.
            })
          return
        }
        nextMethod = 'POST'
        await tick()
      },
      apply,
      abort: () => {
        clearTimer()
        // Cancel in-flight fetches (each captured its own controller), then
        // arm a fresh one: the next send's metadata refresh and admission run
        // on this controller, and a spent signal refuses every request made
        // with it -- "The operation was aborted." on each retry until restart.
        abortController.abort()
        abortController = new AbortController()
      },
    }

    // Entering or leaving catalog mode after the first request went out (a
    // late or failed catalog) changes what the session's model fields mean:
    // keys in one protocol, ids in the other. Re-read the session in the new
    // protocol instead of leaving the other kind in the store, which the
    // landing screen would otherwise keep until the user acts (it does not
    // poll). A flip before the first response is replayed after it. Only
    // the states `refreshMetadata` is built for are re-read; the others are
    // one-shot prompts that the user's next action replaces.
    let unsubscribeCatalog: (() => void) | undefined
    const refreshForProtocol = () => {
      const status = useFreebuffSessionStore.getState().session?.status
      if (status !== 'none' && status !== 'active' && status !== 'ended')
        return
      controller?.refreshMetadata().catch(() => {})
    }
    afterCatalog(() => {
      unsubscribeCatalog = useFreebuffCatalogStore.subscribe(
        (state, previous) => {
          if ((state.catalog === null) === (previous.catalog === null)) return
          if (previousStatus === null) {
            protocolRefreshPending = true
            return
          }
          refreshForProtocol()
        },
      )
      void tick()
    })

    return () => {
      unsubscribeCatalog?.()
      cancelled = true
      abortController.abort()
      clearTimer()
      const current = useFreebuffSessionStore.getState().session
      controller = null
      clearReferralCache()

      // Release a confirmed session or cancel an unacknowledged POST. A probe
      // alone owns nothing and must never end another process's session.
      if (useFreebuffSessionStore.getState().slotKeptForRelaunch) return
      if (holdsLiveFreebuffSlot(current)) {
        useFreebuffSessionStore
          .getState()
          .releaseSlot()
          .catch(() => {})
      } else if (attemptedModel) {
        // Covers a POST that committed after unmount/Stop but lost its reply.
        void callFreebuffSession('DELETE', token, {
          instanceId: claimId,
        }).catch(() => {})
      }
      setSession(null)
      setFailure(null)
    }
  }, [enabled])

  return { session, failure, lastRefund, refundPending: pendingRefund !== null }
}

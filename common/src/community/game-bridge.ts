/**
 * Contract for the Freebuff Community ↔ embedded game iframe bridge (`fb-game-v1`).
 *
 * Pure shapes, URL helpers and validation only: shared by Community (the host),
 * the token signer and tests. Standalone game templates mirror this protocol in
 * their own zero-dependency `freebuff-game-sdk.ts`.
 */
import type { CommunityLeague, CommunityPost } from './contract'

export const FREEBUFF_GAME_PROTOCOL = 'fb-game-v1' as const
export const FREEBUFF_GAME_TOKEN_ISSUER = 'https://freebuff.com/community-games' as const
export const FREEBUFF_GAME_TOKEN_TYP = 'fb-game+jwt' as const
export const FREEBUFF_GAME_TOKEN_TTL_SECONDS = 15 * 60

/** Query parameters forwarded between `/community/p/:id` and an embedded game. */
export const GAME_URL_PARAM_KEYS = [
  'room',
  'code',
  'mode',
  'level',
  'world',
  'team',
  'seed',
  'autofs',
] as const
export type GameUrlParamKey = (typeof GAME_URL_PARAM_KEYS)[number]

const ALLOWED_PARAM_SET: ReadonlySet<string> = new Set(GAME_URL_PARAM_KEYS)
export const GAME_URL_PARAM_VALUE_PATTERN = /^[A-Za-z0-9_-]{1,32}$/

/** First-party Freebuff game hosting domains allowed to embed even as official template listings. */
export const FREEBUFF_GAME_HOST_PATTERN = /^[a-z0-9-]+\.freebuff\.(site|page|app)$/i

export const GAME_BRIDGE_LIMITS = {
  board: 48,
  metricLabel: 48,
  chapter: 64,
  level: 64,
  prizeId: 64,
  prizeLabel: 80,
  feedbackContext: 80,
  feedbackTags: 8,
  feedbackTag: 32,
  feedbackNote: 240,
  subscribeReason: 140,
  telemetryEvents: 32,
  telemetryName: 48,
  sessionId: 64,
  metaEntries: 12,
  metaKey: 32,
  metaString: 64,
} as const

export type GamePlayerIdentity = {
  authenticated: boolean
  /** Pairwise opaque ID scoped to (postId, userId), or null when signed out. */
  userId: string | null
  handle: string
  displayName: string
  avatarUrl: string | null
  league: CommunityLeague | null
  token: string | null
  /** Unix epoch milliseconds when `token` expires, or null. */
  tokenExpiresAt: number | null
}

export type CommunityGameTokenResponse = {
  token: string
  tokenExpiresAt: number
  player: Omit<GamePlayerIdentity, 'token' | 'tokenExpiresAt'>
}

export type GameTelemetryEvent = {
  name: string
  at: number
  data: Record<string, string | number | boolean>
}

export type GameToHostMessage =
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:ready'
      gameId: string
      version?: string
      capabilities?: string[]
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:refresh-token'
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:sync-params'
      params: Record<string, string>
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:copy-invite'
      params?: Record<string, string>
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:request-fullscreen'
      mode?: 'inline' | 'new-tab'
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:report-score'
      board: string
      score: number
      sortOrder?: 'desc' | 'asc'
      metricLabel?: string
      meta?: Record<string, string | number | boolean>
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:report-progress'
      chapter?: string
      level?: string
      completed?: boolean
      xpDelta?: number
      playSeconds?: number
      prizeId?: string
      prizeLabel?: string
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:feedback'
      context: string
      vote: 'up' | 'down'
      tags?: string[]
      note?: string
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:subscribe-prompt'
      reason?: string
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:telemetry'
      sessionId: string
      events: GameTelemetryEvent[]
    }

export type HostToGameMessage =
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:init'
      postId: string
      communityUrl: string
      params: Record<string, string>
      subscribed: boolean
      fullscreen: boolean
      player: GamePlayerIdentity
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:token'
      token: string | null
      tokenExpiresAt: number | null
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:copy-result'
      ok: boolean
      url: string
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:fullscreen-change'
      fullscreen: boolean
    }
  | {
      protocol: typeof FREEBUFF_GAME_PROTOCOL
      type: 'fb:subscribed'
      subscribed: boolean
    }

/** Keep only whitelisted multiplayer/level keys whose values match the strict safe token format. */
export function sanitizeGameParams(
  input: URLSearchParams | Record<string, string | null | undefined> | null | undefined,
): Record<string, string> {
  const clean: Record<string, string> = {}
  if (!input) return clean
  const entries =
    input instanceof URLSearchParams
      ? Array.from(input.entries())
      : Object.entries(input)
  for (const [key, value] of entries) {
    if (!ALLOWED_PARAM_SET.has(key)) continue
    if (typeof value !== 'string') continue
    const trimmed = value.trim()
    if (!GAME_URL_PARAM_VALUE_PATTERN.test(trimmed)) continue
    clean[key] = trimmed
  }
  return clean
}

/** Exact HTTPS (or loopback HTTP for local development) origin for a game address, or null. */
export function parseGameBridgeOrigin(address: string): string | null {
  try {
    const parsed = new URL(address)
    if (parsed.username || parsed.password) return null
    if (parsed.protocol === 'https:') return parsed.origin
    if (
      parsed.protocol === 'http:' &&
      (parsed.hostname === 'localhost' ||
        parsed.hostname === '127.0.0.1' ||
        parsed.hostname === '[::1]')
    )
      return parsed.origin
    return null
  } catch {
    return null
  }
}

export function isOfficialFreebuffGameUrl(address: string): boolean {
  try {
    const parsed = new URL(address)
    if (parsed.protocol !== 'https:' || parsed.port || parsed.username || parsed.password)
      return false
    return FREEBUFF_GAME_HOST_PATTERN.test(parsed.hostname)
  } catch {
    return false
  }
}

/**
 * Origins eligible to receive silent Freebuff Game Session JWTs (`fb-game+jwt`).
 *
 * Strictly restricted to Freebuff-hosted game domains
 * (`https://<slug>.freebuff.{site,page,app}`) plus loopback HTTP for local
 * development. Arbitrary third-party or custom-domain sites must use standard
 * OIDC consent (`@freebuff/auth`) rather than silent Community token handoff.
 */
export function isGameTokenOriginAllowed(address: string): boolean {
  if (isOfficialFreebuffGameUrl(address)) return true
  try {
    const parsed = new URL(address)
    if (parsed.username || parsed.password) return false
    return (
      parsed.protocol === 'http:' &&
      (parsed.hostname === 'localhost' ||
        parsed.hostname === '127.0.0.1' ||
        parsed.hostname === '[::1]')
    )
  } catch {
    return false
  }
}

/**
 * Whether a Community post may receive silent Freebuff Game Session JWTs.
 * Only embeddable game posts hosted on an allowed Freebuff Sites origin qualify.
 */
export function isGameTokenPostAllowed(
  post: Pick<CommunityPost, 'kind' | 'url' | 'category' | 'embeddable'>,
): boolean {
  return (
    post.category === 'games' &&
    isEmbeddableCommunityPost(post) &&
    isGameTokenOriginAllowed(post.url)
  )
}

/**
 * Whether Community may embed this post in an iframe.
 *
 * Member-published Freebuff Sites (`kind === 'site'`) always embed unless the
 * site refused framing. Official Freebuff game templates hosted on a Freebuff
 * Sites domain (`*.freebuff.{site,page,app}`) also embed directly so every
 * game plays inside Community with the bridge active.
 */
export function isEmbeddableCommunityPost(
  post: Pick<CommunityPost, 'kind' | 'url' | 'category' | 'embeddable'>,
): boolean {
  if (post.embeddable === false) return false
  if (post.kind === 'site') return true
  return post.category === 'games' && isOfficialFreebuffGameUrl(post.url)
}

/** Append sanitized multiplayer params onto the embedded game's URL without altering its origin. */
export function buildGameIframeUrl(
  postUrl: string,
  params: Record<string, string>,
): string {
  const clean = sanitizeGameParams(params)
  if (!Object.keys(clean).length) return postUrl
  try {
    const target = new URL(postUrl)
    for (const [key, value] of Object.entries(clean)) {
      target.searchParams.set(key, value)
    }
    return target.toString()
  } catch {
    return postUrl
  }
}

/**
 * Build the pop-out new-tab URL for instant fullscreen with Freebuff auth preserved.
 *
 * The short-lived signed token is placed strictly in the `#` fragment so it is
 * never transmitted to HTTP servers, proxies, or Referer headers.
 */
export function buildGamePopoutUrl(
  postUrl: string,
  input: {
    params?: Record<string, string>
    postId: string
    token?: string | null
    fullscreen?: boolean
  },
): string {
  const clean = sanitizeGameParams(input.params)
  delete clean.autofs
  try {
    const target = new URL(postUrl)
    for (const [key, value] of Object.entries(clean)) {
      target.searchParams.set(key, value)
    }
    const hash = new URLSearchParams()
    if (input.token) hash.set('fb_auth', input.token)
    if (input.fullscreen !== false) hash.set('fs', '1')
    hash.set('post', input.postId)
    target.hash = hash.toString()
    return target.toString()
  } catch {
    return postUrl
  }
}

/** Shareable `freebuff.com/community/p/<id>?room=...` URL (omits transient `autofs`). */
export function buildCommunityShareUrl(
  origin: string,
  postId: string,
  params: Record<string, string>,
): string {
  const clean = sanitizeGameParams(params)
  delete clean.autofs
  const url = new URL(`/community/p/${encodeURIComponent(postId)}`, origin)
  for (const [key, value] of Object.entries(clean)) {
    url.searchParams.set(key, value)
  }
  return url.toString()
}

/** Merge synced game params onto a Community page URL without clobbering unrelated params (e.g. preview `?view=`). */
export function mergeGameParamsIntoLocation(
  href: string,
  params: Record<string, string>,
): string {
  const url = new URL(href)
  const clean = sanitizeGameParams(params)
  for (const key of GAME_URL_PARAM_KEYS) {
    if (key === 'autofs') continue
    url.searchParams.delete(key)
  }
  for (const [key, value] of Object.entries(clean)) {
    if (key === 'autofs') continue
    url.searchParams.set(key, value)
  }
  return `${url.pathname}${url.search}${url.hash}`
}

function boundedString(value: unknown, max: number): string | undefined {
  if (typeof value !== 'string') return undefined
  const trimmed = value.trim()
  if (!trimmed) return undefined
  return trimmed.slice(0, max)
}

function sanitizeMeta(value: unknown): Record<string, string | number | boolean> | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  const out: Record<string, string | number | boolean> = {}
  let count = 0
  for (const [rawKey, rawVal] of Object.entries(value as Record<string, unknown>)) {
    if (count >= GAME_BRIDGE_LIMITS.metaEntries) break
    const key = boundedString(rawKey, GAME_BRIDGE_LIMITS.metaKey)
    if (!key) continue
    if (typeof rawVal === 'string') {
      out[key] = rawVal.slice(0, GAME_BRIDGE_LIMITS.metaString)
      count++
    } else if (typeof rawVal === 'number' && Number.isFinite(rawVal)) {
      out[key] = rawVal
      count++
    } else if (typeof rawVal === 'boolean') {
      out[key] = rawVal
      count++
    }
  }
  return count > 0 ? out : undefined
}

/** Strict runtime validator for untrusted `postMessage` frames arriving from a game iframe. */
export function parseGameToHostMessage(raw: unknown): GameToHostMessage | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const msg = raw as Record<string, unknown>
  if (msg.protocol !== FREEBUFF_GAME_PROTOCOL || typeof msg.type !== 'string') return null

  switch (msg.type) {
    case 'fb:ready': {
      const gameId = boundedString(msg.gameId, 64)
      if (!gameId) return null
      const version = boundedString(msg.version, 32)
      const capabilities = Array.isArray(msg.capabilities)
        ? msg.capabilities
            .map((item) => boundedString(item, 32))
            .filter((item): item is string => Boolean(item))
            .slice(0, 16)
        : undefined
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:ready',
        gameId,
        ...(version ? { version } : {}),
        ...(capabilities ? { capabilities } : {}),
      }
    }
    case 'fb:refresh-token':
      return { protocol: FREEBUFF_GAME_PROTOCOL, type: 'fb:refresh-token' }
    case 'fb:sync-params': {
      if (!msg.params || typeof msg.params !== 'object' || Array.isArray(msg.params))
        return null
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:sync-params',
        params: sanitizeGameParams(msg.params as Record<string, string>),
      }
    }
    case 'fb:copy-invite': {
      const params =
        msg.params && typeof msg.params === 'object' && !Array.isArray(msg.params)
          ? sanitizeGameParams(msg.params as Record<string, string>)
          : undefined
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:copy-invite',
        ...(params ? { params } : {}),
      }
    }
    case 'fb:request-fullscreen': {
      const mode =
        msg.mode === 'inline' || msg.mode === 'new-tab' ? msg.mode : 'inline'
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:request-fullscreen',
        mode,
      }
    }
    case 'fb:report-score': {
      const board = boundedString(msg.board, GAME_BRIDGE_LIMITS.board)
      if (!board || typeof msg.score !== 'number' || !Number.isFinite(msg.score))
        return null
      const sortOrder = msg.sortOrder === 'asc' ? 'asc' : 'desc'
      const metricLabel = boundedString(msg.metricLabel, GAME_BRIDGE_LIMITS.metricLabel)
      const meta = sanitizeMeta(msg.meta)
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:report-score',
        board,
        score: msg.score,
        sortOrder,
        ...(metricLabel ? { metricLabel } : {}),
        ...(meta ? { meta } : {}),
      }
    }
    case 'fb:report-progress': {
      const chapter = boundedString(msg.chapter, GAME_BRIDGE_LIMITS.chapter)
      const level = boundedString(msg.level, GAME_BRIDGE_LIMITS.level)
      const prizeId = boundedString(msg.prizeId, GAME_BRIDGE_LIMITS.prizeId)
      const prizeLabel = boundedString(msg.prizeLabel, GAME_BRIDGE_LIMITS.prizeLabel)
      const xpDelta =
        typeof msg.xpDelta === 'number' && Number.isFinite(msg.xpDelta)
          ? Math.max(0, Math.min(100_000, Math.round(msg.xpDelta)))
          : undefined
      const playSeconds =
        typeof msg.playSeconds === 'number' && Number.isFinite(msg.playSeconds)
          ? Math.max(0, Math.min(86_400, Math.round(msg.playSeconds)))
          : undefined
      const completed = typeof msg.completed === 'boolean' ? msg.completed : undefined
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:report-progress',
        ...(chapter ? { chapter } : {}),
        ...(level ? { level } : {}),
        ...(completed !== undefined ? { completed } : {}),
        ...(xpDelta !== undefined ? { xpDelta } : {}),
        ...(playSeconds !== undefined ? { playSeconds } : {}),
        ...(prizeId ? { prizeId } : {}),
        ...(prizeLabel ? { prizeLabel } : {}),
      }
    }
    case 'fb:feedback': {
      const context = boundedString(msg.context, GAME_BRIDGE_LIMITS.feedbackContext)
      const vote = msg.vote === 'up' || msg.vote === 'down' ? msg.vote : null
      if (!context || !vote) return null
      const tags = Array.isArray(msg.tags)
        ? msg.tags
            .map((tag) => boundedString(tag, GAME_BRIDGE_LIMITS.feedbackTag))
            .filter((tag): tag is string => Boolean(tag))
            .slice(0, GAME_BRIDGE_LIMITS.feedbackTags)
        : undefined
      const note = boundedString(msg.note, GAME_BRIDGE_LIMITS.feedbackNote)
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:feedback',
        context,
        vote,
        ...(tags?.length ? { tags } : {}),
        ...(note ? { note } : {}),
      }
    }
    case 'fb:subscribe-prompt': {
      const reason = boundedString(msg.reason, GAME_BRIDGE_LIMITS.subscribeReason)
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:subscribe-prompt',
        ...(reason ? { reason } : {}),
      }
    }
    case 'fb:telemetry': {
      const sessionId = boundedString(msg.sessionId, GAME_BRIDGE_LIMITS.sessionId)
      if (!sessionId || !Array.isArray(msg.events)) return null
      const events: GameTelemetryEvent[] = []
      for (const item of msg.events.slice(0, GAME_BRIDGE_LIMITS.telemetryEvents)) {
        if (!item || typeof item !== 'object' || Array.isArray(item)) continue
        const rec = item as Record<string, unknown>
        const name = boundedString(rec.name, GAME_BRIDGE_LIMITS.telemetryName)
        const at = typeof rec.at === 'number' && Number.isFinite(rec.at) ? rec.at : Date.now()
        if (!name) continue
        events.push({
          name,
          at,
          data: sanitizeMeta(rec.data) ?? {},
        })
      }
      if (!events.length) return null
      return {
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:telemetry',
        sessionId,
        events,
      }
    }
    default:
      return null
  }
}

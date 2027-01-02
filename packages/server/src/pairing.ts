export * as ServerPairing from "./pairing"

import { Cache, Clock, Context, Duration, Effect, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { createHash, randomBytes } from "node:crypto"

export const TTL = Duration.minutes(5)
export const MAX_ACTIVE_CODES = 8
export const JUST_REDEEMED_TTL = Duration.seconds(60)
export const TERMINAL_STATUS_TTL = Duration.minutes(5)
export const PAIR_TOKEN_BYTES = 16
export const PAIR_TOKEN_LENGTH = 22

const TTL_MS = Duration.toMillis(TTL)
const TTL_SECONDS = Duration.toSeconds(TTL)
const JUST_REDEEMED_TTL_MS = Duration.toMillis(JUST_REDEEMED_TTL)
const TERMINAL_STATUS_TTL_MS = Duration.toMillis(TERMINAL_STATUS_TTL)
const CODE_HASH_DOMAIN = "opencode-pair-token.v1.code-hash"
const PAIR_TOKEN_REGEX = /^[A-Za-z0-9_-]{21}[AQgw]$/

export type CloseReason = "cancelled" | "expired" | "policy"

export type DeviceSummary = {
  readonly id: string
  readonly name?: string
  readonly role: string
}

export type PairingStatus =
  | { readonly state: "pending" }
  | { readonly state: "paired"; readonly device?: DeviceSummary }
  | { readonly state: CloseReason }

export interface HookContext {
  readonly id: string
  readonly codeHash: string
}

export interface PublishHook {
  readonly onUsed?: (device: DeviceSummary | undefined, ctx: HookContext) => Effect.Effect<void> | void
  readonly onClose?: (reason: CloseReason, ctx: HookContext) => Effect.Effect<void> | void
}

export interface IssueTokenOptions {
  readonly workerName?: string
  readonly publishHook?: PublishHook
  readonly onUsed?: PublishHook["onUsed"]
  readonly onClose?: PublishHook["onClose"]
}

export interface IssuedTokenInvitation {
  readonly id: string
  readonly code: string
  readonly expires_in: number
  readonly workerOnly: boolean
  readonly workerName?: string
}

export interface ActiveInvitationInfo {
  readonly id: string
  readonly codeHash: string
  readonly workerOnly: boolean
  readonly workerName?: string
  readonly expiresAt: number
}

export type ConsumeHttpResult =
  | {
      readonly ok: true
      readonly id: string
      readonly codeHash: string
      readonly workerOnly: false
    }
  | {
      readonly ok: false
      readonly reason: "no_active_codes" | "just_redeemed" | "worker_only" | "invalid_code"
    }

export type ParsePairTokenResult =
  | {
      readonly ok: true
      readonly code: string
      readonly bytes: Uint8Array
    }
  | {
      readonly ok: false
      readonly reason: "non_ascii" | "invalid_token"
    }

/**
 * Encodes 16 entropy bytes (128 bits, defaults to OS CSPRNG) into a canonical
 * 22-character unpadded base64url pairing token (`[A-Za-z0-9_-]{21}[AQgw]`).
 */
export function encodePairToken(entropy?: Uint8Array): string {
  const bytes = entropy ?? randomBytes(PAIR_TOKEN_BYTES)
  if (bytes.byteLength !== PAIR_TOKEN_BYTES) {
    throw new RangeError(`encodePairToken requires exactly ${PAIR_TOKEN_BYTES} bytes of entropy`)
  }
  return Buffer.from(bytes).toString("base64url")
}

function isAsciiWs(code: number) {
  return code === 0x20 || code === 0x09 || code === 0x0d || code === 0x0a
}

function trimAsciiWsBounds(input: string): readonly [number, number] {
  let lo = 0
  while (lo < input.length && isAsciiWs(input.charCodeAt(lo))) lo++
  let hi = input.length
  while (hi > lo && isAsciiWs(input.charCodeAt(hi - 1))) hi--
  return [lo, hi]
}

function extractTokenSpan(input: string, lo: number, hi: number): readonly [number, number] | undefined {
  let hasSlash = false
  let hasScheme = false
  let schemeEnd = 0
  let hashPos = -1
  for (let i = lo; i < hi; i++) {
    const ch = input.charCodeAt(i)
    if (ch === 0x2f) hasSlash = true
    if (ch === 0x23 && hashPos < 0) hashPos = i
    if (
      !hasScheme &&
      i + 2 < hi &&
      ch === 0x3a &&
      input.charCodeAt(i + 1) === 0x2f &&
      input.charCodeAt(i + 2) === 0x2f
    ) {
      hasScheme = true
      schemeEnd = i + 3
    }
  }
  if (!hasSlash) return [lo, hi]
  if (hashPos >= 0 && hashPos + 1 < hi) return [hashPos + 1, hi]

  let end = hi
  for (let j = lo; j < end; j++) {
    const ch = input.charCodeAt(j)
    if (ch === 0x3f || ch === 0x23) {
      end = j
      break
    }
  }
  const minEnd = hasScheme && schemeEnd <= end ? schemeEnd : lo
  while (end > minEnd && input.charCodeAt(end - 1) === 0x2f) {
    end--
  }
  let lastSlash = -1
  for (let k = lo; k < end; k++) {
    if (input.charCodeAt(k) === 0x2f) lastSlash = k
  }
  if (lastSlash < 0 || (hasScheme && lastSlash < schemeEnd)) return undefined
  return [lastSlash + 1, end]
}

/**
 * Parses and strictly validates a case-sensitive 22-character canonical unpadded base64url pairing token
 * (or a URL such as `https://opencode.ai/pair#<token>` or `https://host/auth/connect/<token>?x=1` when
 * `allowUrl` is true). Rejects non-ASCII input, wrong lengths, padding, invalid characters, and non-zero
 * trailing 4 bits. Matches `p2p_pair::mp_parse_token`.
 */
export function parsePairToken(input: string, options?: { readonly allowUrl?: boolean }): ParsePairTokenResult {
  for (let i = 0; i < input.length; i++) {
    if (input.charCodeAt(i) >= 0x80) return { ok: false, reason: "non_ascii" }
  }
  const [lo, hi] = trimAsciiWsBounds(input)
  if (lo >= hi) return { ok: false, reason: "invalid_token" }

  const allowUrl = options?.allowUrl ?? true
  const span = allowUrl ? extractTokenSpan(input, lo, hi) : ([lo, hi] as const)
  if (span === undefined) return { ok: false, reason: "invalid_token" }

  const token = input.slice(span[0], span[1])
  if (token.length !== PAIR_TOKEN_LENGTH || !PAIR_TOKEN_REGEX.test(token)) {
    return { ok: false, reason: "invalid_token" }
  }
  return { ok: true, code: token, bytes: new Uint8Array(Buffer.from(token, "base64url")) }
}

/**
 * Computes `SHA-256("opencode-pair-token.v1.code-hash" || 0x00 || token)` as lowercase hex.
 */
export function hashPairToken(token: string): string {
  return createHash("sha256").update(CODE_HASH_DOMAIN).update(Buffer.from([0])).update(token).digest("hex")
}

/**
 * Trims surrounding ASCII whitespace for `Accept: text/html` redirects while preserving case
 * (pairing tokens are case-sensitive base64url).
 */
export function normalizeCodeForRedirect(rawCode: string): string {
  const [lo, hi] = trimAsciiWsBounds(rawCode)
  return rawCode.slice(lo, hi)
}

export interface Interface {
  /** Legacy flag-off pairing code (16-byte base64url, 5-min TTL, no invitation id). */
  readonly issue: () => Effect.Effect<{ readonly code: string; readonly expires_in: number }>
  /** Explicit alias for legacy flag-off pairing code issuance. */
  readonly issueLegacy: () => Effect.Effect<{ readonly code: string; readonly expires_in: number }>
  /** Legacy flag-off pairing code consumption. */
  readonly consume: (code: string) => Effect.Effect<boolean>
  /** Issues a Devices 128-bit (22-char base64url) pairing token invitation (bounded to 8 active). */
  readonly issueToken: (options?: IssueTokenOptions) => Effect.Effect<IssuedTokenInvitation>
  /**
   * Redeems a pairing token over HTTP `GET /auth/connect/:code`.
   * Strictly validates canonical case-sensitive base64url, ignores `just-redeemed` tokens for 60s,
   * and refuses `workerOnly` invitations without consuming them.
   */
  readonly consumeHttp: (rawCode: string, device?: DeviceSummary) => Effect.Effect<ConsumeHttpResult>
  /**
   * Atomically reserves an active invitation for an in-flight P2P enrollment, blocking concurrent
   * HTTP redemption and duplicate P2P claims while still allowing cancellation, expiry, and eviction.
   * Returns a claim token to pass to `consumeP2p`, or `undefined` if unavailable.
   */
  readonly reserveP2p: (id: string) => Effect.Effect<string | undefined>
  /**
   * Marks an active invitation redeemed by P2P (`opencode-pair-token/1`) so HTTP `/auth/connect`
   * cannot redeem it afterwards and racing HTTP requests hit `just-redeemed`.
   * When `claimId` is given, succeeds only if the invitation is still held by that reservation.
   */
  readonly consumeP2p: (id: string, device: DeviceSummary, claimId?: string) => Effect.Effect<boolean>
  /** Attaches or updates the paired device summary on an already-paired terminal status. */
  readonly setPairedDevice: (id: string, device: DeviceSummary) => Effect.Effect<void>
  /** Cancels a single active invitation, records terminal status, and invokes its `onClose` hook. */
  readonly cancel: (id: string, reason?: CloseReason) => Effect.Effect<boolean>
  /** Cancels every active invitation (e.g. live `experimental.server.pair: deny` policy flip). */
  readonly cancelAll: (reason?: CloseReason) => Effect.Effect<number>
  /** Returns current or retained terminal status for an invitation id. */
  readonly status: (id: string) => Effect.Effect<PairingStatus | undefined>
  /** Looks up metadata for an active invitation without consuming it. */
  readonly get: (id: string) => Effect.Effect<ActiveInvitationInfo | undefined>
  /** Trims surrounding ASCII whitespace for HTML redirects without altering case. */
  readonly normalizeCodeForRedirect: (rawCode: string) => string
  /** Current number of active pairing token invitations (after pruning expired). */
  readonly activeCount: () => Effect.Effect<number>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ServerPairing") {}

interface ActiveInvitation {
  readonly id: string
  readonly codeHash: string
  readonly workerOnly: boolean
  readonly workerName?: string
  readonly expiresAt: number
  readonly onUsed?: PublishHook["onUsed"]
  readonly onClose?: PublishHook["onClose"]
  claimId?: string
}

interface TerminalEntry {
  status: PairingStatus
  readonly expiresAt: number
}

// Codes are inserted via Cache.set and removed via invalidateWhen, so the lookup never runs.
const noLookup = () => Effect.die(new Error("ServerPairing cache must be used via set/invalidateWhen, never get"))

function runHook(thunk: () => Effect.Effect<void> | void): Effect.Effect<void> {
  return Effect.suspend(() => {
    try {
      const result = thunk()
      if (Effect.isEffect(result)) {
        return result.pipe(Effect.catchCause(() => Effect.void))
      }
      return Effect.void
    } catch {
      return Effect.void
    }
  })
}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const legacyCache = yield* Cache.make<string, true>({ capacity: 1_000, lookup: noLookup, timeToLive: TTL })

    const active = new Map<string, ActiveInvitation>()
    const byCodeHash = new Map<string, ActiveInvitation>()
    const justRedeemed = new Map<string, number>()
    const terminal = new Map<string, TerminalEntry>()

    const prune = (now: number): Effect.Effect<void> =>
      Effect.gen(function* () {
        const expired: Array<ActiveInvitation> = []
        for (const inv of active.values()) {
          if (inv.expiresAt <= now) {
            expired.push(inv)
          }
        }
        for (const inv of expired) {
          active.delete(inv.id)
          if (byCodeHash.get(inv.codeHash)?.id === inv.id) {
            byCodeHash.delete(inv.codeHash)
          }
          terminal.set(inv.id, { status: { state: "expired" }, expiresAt: now + TERMINAL_STATUS_TTL_MS })
        }
        for (const [hash, exp] of justRedeemed) {
          if (exp <= now) justRedeemed.delete(hash)
        }
        for (const [id, entry] of terminal) {
          if (entry.expiresAt <= now) terminal.delete(id)
        }
        for (const inv of expired) {
          if (inv.onClose) {
            const onClose = inv.onClose
            yield* runHook(() => onClose("expired", { id: inv.id, codeHash: inv.codeHash }))
          }
        }
      })

    const issueLegacy = Effect.fn("ServerPairing.issueLegacy")(function* () {
      const code = randomBytes(16).toString("base64url")
      yield* Cache.set(legacyCache, code, true)
      return { code, expires_in: TTL_SECONDS }
    })

    return Service.of({
      issue: issueLegacy,
      issueLegacy,
      consume: Effect.fn("ServerPairing.consume")(function* (code) {
        return yield* Cache.invalidateWhen(legacyCache, code, () => true)
      }),
      issueToken: Effect.fn("ServerPairing.issueToken")(function* (options) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const evicted: Array<ActiveInvitation> = []
        while (active.size >= MAX_ACTIVE_CODES) {
          const oldestId = active.keys().next().value
          if (oldestId === undefined) break
          const oldest = active.get(oldestId)
          active.delete(oldestId)
          if (oldest) {
            if (byCodeHash.get(oldest.codeHash)?.id === oldest.id) {
              byCodeHash.delete(oldest.codeHash)
            }
            terminal.set(oldest.id, { status: { state: "cancelled" }, expiresAt: now + TERMINAL_STATUS_TTL_MS })
            evicted.push(oldest)
          }
        }

        let code = encodePairToken()
        let codeHash = hashPairToken(code)
        while (byCodeHash.has(codeHash)) {
          code = encodePairToken()
          codeHash = hashPairToken(code)
        }

        const id = `pair_${randomBytes(12).toString("base64url")}`
        const workerName = options?.workerName !== undefined && options.workerName.length > 0 ? options.workerName : undefined
        const workerOnly = workerName !== undefined
        const onUsed = options?.onUsed ?? options?.publishHook?.onUsed
        const onClose = options?.onClose ?? options?.publishHook?.onClose

        const invitation: ActiveInvitation = {
          id,
          codeHash,
          workerOnly,
          workerName,
          expiresAt: now + TTL_MS,
          onUsed,
          onClose,
        }
        active.set(id, invitation)
        byCodeHash.set(codeHash, invitation)

        for (const inv of evicted) {
          if (inv.onClose) {
            const cb = inv.onClose
            yield* runHook(() => cb("cancelled", { id: inv.id, codeHash: inv.codeHash }))
          }
        }

        return {
          id,
          code,
          expires_in: TTL_SECONDS,
          workerOnly,
          ...(workerName !== undefined ? { workerName } : {}),
        }
      }),
      consumeHttp: Effect.fn("ServerPairing.consumeHttp")(function* (rawCode, device) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const parsed = parsePairToken(rawCode, { allowUrl: false })
        if (parsed.ok) {
          const codeHash = hashPairToken(parsed.code)
          if (justRedeemed.has(codeHash)) {
            return { ok: false, reason: "just_redeemed" } as const
          }
          const inv = byCodeHash.get(codeHash)
          if (inv !== undefined) {
            if (inv.workerOnly) {
              return { ok: false, reason: "worker_only" } as const
            }
            if (inv.claimId !== undefined) {
              return { ok: false, reason: "just_redeemed" } as const
            }
            active.delete(inv.id)
            byCodeHash.delete(codeHash)
            justRedeemed.set(codeHash, now + JUST_REDEEMED_TTL_MS)
            const pairedStatus: PairingStatus =
              device !== undefined ? { state: "paired", device } : { state: "paired" }
            terminal.set(inv.id, { status: pairedStatus, expiresAt: now + TERMINAL_STATUS_TTL_MS })
            if (inv.onUsed) {
              const onUsed = inv.onUsed
              yield* runHook(() => onUsed(device, { id: inv.id, codeHash }))
            }
            return { ok: true, id: inv.id, codeHash, workerOnly: false } as const
          }
        }

        if (active.size === 0) {
          return { ok: false, reason: "no_active_codes" } as const
        }

        return { ok: false, reason: "invalid_code" } as const
      }),
      reserveP2p: Effect.fn("ServerPairing.reserveP2p")(function* (id) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const inv = active.get(id)
        if (inv === undefined || inv.claimId !== undefined) return undefined
        const claimId = `claim_${randomBytes(8).toString("base64url")}`
        inv.claimId = claimId
        return claimId
      }),
      consumeP2p: Effect.fn("ServerPairing.consumeP2p")(function* (id, device, claimId) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const inv = active.get(id)
        if (inv === undefined || inv.claimId !== claimId) return false

        active.delete(id)
        if (byCodeHash.get(inv.codeHash)?.id === id) {
          byCodeHash.delete(inv.codeHash)
        }
        justRedeemed.set(inv.codeHash, now + JUST_REDEEMED_TTL_MS)
        terminal.set(id, { status: { state: "paired", device }, expiresAt: now + TERMINAL_STATUS_TTL_MS })

        if (inv.onUsed) {
          const onUsed = inv.onUsed
          yield* runHook(() => onUsed(device, { id: inv.id, codeHash: inv.codeHash }))
        }
        return true
      }),
      setPairedDevice: Effect.fn("ServerPairing.setPairedDevice")(function* (id, device) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        const entry = terminal.get(id)
        if (entry !== undefined && entry.status.state === "paired") {
          entry.status = { state: "paired", device }
        }
      }),
      cancel: Effect.fn("ServerPairing.cancel")(function* (id, reason = "cancelled") {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const inv = active.get(id)
        if (inv === undefined) return false

        active.delete(id)
        if (byCodeHash.get(inv.codeHash)?.id === id) {
          byCodeHash.delete(inv.codeHash)
        }
        terminal.set(id, { status: { state: reason }, expiresAt: now + TERMINAL_STATUS_TTL_MS })

        if (inv.onClose) {
          const onClose = inv.onClose
          yield* runHook(() => onClose(reason, { id: inv.id, codeHash: inv.codeHash }))
        }
        return true
      }),
      cancelAll: Effect.fn("ServerPairing.cancelAll")(function* (reason = "policy") {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const all = [...active.values()]
        active.clear()
        byCodeHash.clear()

        for (const inv of all) {
          terminal.set(inv.id, { status: { state: reason }, expiresAt: now + TERMINAL_STATUS_TTL_MS })
        }
        for (const inv of all) {
          if (inv.onClose) {
            const onClose = inv.onClose
            yield* runHook(() => onClose(reason, { id: inv.id, codeHash: inv.codeHash }))
          }
        }
        return all.length
      }),
      status: Effect.fn("ServerPairing.status")(function* (id) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        if (active.has(id)) return { state: "pending" } as const
        return terminal.get(id)?.status
      }),
      get: Effect.fn("ServerPairing.get")(function* (id) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        const inv = active.get(id)
        if (inv === undefined) return undefined
        return {
          id: inv.id,
          codeHash: inv.codeHash,
          workerOnly: inv.workerOnly,
          ...(inv.workerName !== undefined ? { workerName: inv.workerName } : {}),
          expiresAt: inv.expiresAt,
        }
      }),
      normalizeCodeForRedirect,
      activeCount: Effect.fn("ServerPairing.activeCount")(function* () {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        return active.size
      }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [] })

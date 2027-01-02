export * as ServerPairing from "./pairing"

import type { TokenLookupKey, TokenPairId } from "@opencode/core/machine/p2p-binding"
import type { Device } from "@opencode/schema/device"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Clock, Context, Duration, Effect, Layer } from "effect"
import { createHash, randomBytes } from "node:crypto"

export const TTL = Duration.minutes(5)
export const MAX_ACTIVE_CODES = 8
export const TERMINAL_STATUS_TTL = Duration.minutes(5)
export const PAIR_TOKEN_BYTES = 16
export const PAIR_TOKEN_REGEX = /^[A-Za-z0-9_-]{21}[AQgw]$/

const TTL_MS = Duration.toMillis(TTL)
const TTL_SECONDS = Duration.toSeconds(TTL)
const TERMINAL_STATUS_TTL_MS = Duration.toMillis(TERMINAL_STATUS_TTL)
const CODE_HASH_DOMAIN = "opencode-pair-token.v1.code-hash"
const ASCII_WS_TRIM_REGEX = /^[ \t\r\n]+|[ \t\r\n]+$/g

export type CloseReason = "cancelled" | "expired" | "policy"
export type InvitationState = "pending" | "claimed" | "paired" | CloseReason

export type DeviceSummary = {
  readonly id: string
  readonly name?: string
  readonly capability: Device.Capability
}

export type PairingStatus =
  | { readonly state: "pending" }
  | { readonly state: "paired"; readonly device?: DeviceSummary }
  | { readonly state: CloseReason }

export interface HookContext {
  readonly id: string
  readonly codeHash: string
}

export interface P2pPairing {
  readonly pairId: TokenPairId
  readonly lookupKey: TokenLookupKey
  seq: number
  readonly onSettle?: (status: "used" | "closed", p2p: P2pPairing) => Effect.Effect<void> | void
}

export interface IssueTokenOptions {
  readonly workerOnly?: boolean
  readonly workerName?: string
  readonly onUsed?: (device: DeviceSummary | undefined, ctx: HookContext) => Effect.Effect<void> | void
  readonly onClose?: (reason: CloseReason, ctx: HookContext) => Effect.Effect<void> | void
}

export interface IssuedTokenInvitation {
  readonly id: string
  readonly code: string
  readonly expires: number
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
    }
  | {
      readonly ok: false
    }

export interface ReservedInvitation {
  readonly id: string
  readonly claimId: string
  readonly workerOnly: boolean
  readonly workerName?: string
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
  return rawCode.replace(ASCII_WS_TRIM_REGEX, "")
}

export interface Interface {
  /** Flag-off pairing code (16-byte base64url, 5-min TTL, no invitation id). */
  readonly issue: () => Effect.Effect<{ readonly code: string; readonly expires_in: number }>
  /** Flag-off pairing code consumption. */
  readonly consume: (code: string) => Effect.Effect<boolean>
  /** Issues a 128-bit (22-char base64url) pairing token invitation (bounded to 8 active). */
  readonly issueToken: (options?: IssueTokenOptions) => Effect.Effect<IssuedTokenInvitation>
  /**
   * Redeems a pairing token over HTTP `GET /auth/connect/:code`.
   * Strictly validates canonical case-sensitive base64url and refuses `workerOnly` invitations without consuming them.
   */
  readonly consumeHttp: (rawCode: string, device?: DeviceSummary) => Effect.Effect<ConsumeHttpResult>
  /**
   * Atomically reserves a pending invitation for an in-flight P2P enrollment, blocking concurrent
   * HTTP redemption and duplicate P2P claims while still allowing cancellation, expiry, and eviction.
   * Returns a claim token to pass to `consumeP2p`, or `undefined` if unavailable.
   */
  readonly reserveP2p: (id: string) => Effect.Effect<string | undefined>
  /**
   * Atomically reserves a pending invitation by its raw 22-character pairing token for direct worker
   * enrollment (accepts both general and `workerOnly` invitations). Settle with `consumeP2p` or `cancel`.
   */
  readonly reserveByCode: (rawCode: string) => Effect.Effect<ReservedInvitation | undefined>
  /**
   * Marks an active invitation redeemed by P2P (`opencode-pair-token/2`) so HTTP `/auth/connect`
   * cannot redeem it afterwards. When `claimId` is given, succeeds only if still held by that reservation.
   */
  readonly consumeP2p: (id: string, device: DeviceSummary, claimId?: string) => Effect.Effect<boolean>
  /** Attaches P2P `TokenPairTable` state to an active invitation; returns `false` if already settled. */
  readonly attachP2p: (id: string, p2p: P2pPairing) => Effect.Effect<boolean>
  /** Finds an active invitation by its `TokenPairTable` slot/generation id. */
  readonly findByPairId: (pairId: TokenPairId) => Effect.Effect<ActiveInvitationInfo | undefined>
  /** Detaches and returns all attached P2P entries (used when unbinding the P2P endpoint). */
  readonly clearP2p: () => ReadonlyArray<P2pPairing>
  /** Attaches or updates the paired device summary on an already-paired terminal status. */
  readonly setPairedDevice: (id: string, device: DeviceSummary) => Effect.Effect<void>
  /** Cancels a single active invitation, records terminal status, and invokes its settlement hooks. */
  readonly cancel: (id: string, reason?: CloseReason) => Effect.Effect<boolean>
  /**
   * Cancels an active invitation, or flips an already-committed `paired` P2P invitation back to a closed terminal
   * status (clearing its device summary) when writing `TokenResp` fails after commit.
   */
  readonly rollbackP2p: (id: string, reason?: CloseReason) => Effect.Effect<boolean>
  /** Whether an active (pending or claimed) invitation already reserves `workerName`. */
  readonly hasActiveWorkerName: (workerName: string) => Effect.Effect<boolean>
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

interface Invitation {
  readonly id: string
  readonly codeHash: string
  state: InvitationState
  expiresAt: number
  readonly workerOnly: boolean
  readonly workerName?: string
  claimId?: string
  device?: DeviceSummary
  p2p?: P2pPairing
  onUsed?: IssueTokenOptions["onUsed"]
  onClose?: IssueTokenOptions["onClose"]
}

function isActive(inv: Invitation): boolean {
  return inv.state === "pending" || inv.state === "claimed"
}

function toInfo(inv: Invitation): ActiveInvitationInfo {
  return {
    id: inv.id,
    codeHash: inv.codeHash,
    workerOnly: inv.workerOnly,
    ...(inv.workerName !== undefined ? { workerName: inv.workerName } : {}),
    expiresAt: inv.expiresAt,
  }
}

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

export const layer = Layer.sync(Service, () => {
  const invitations = new Map<string, Invitation>()

  // Mutates state synchronously before returning the hook effect so concurrent fibers never see a
  // half-transitioned invitation or fire settlement hooks twice.
  const settle = (
    inv: Invitation,
    state: "paired" | CloseReason,
    now: number,
    device?: DeviceSummary,
  ): Effect.Effect<void> => {
    inv.state = state
    inv.expiresAt = now + TERMINAL_STATUS_TTL_MS
    inv.claimId = undefined
    if (state === "paired" && device !== undefined) inv.device = device
    const p2p = inv.p2p
    const onUsed = inv.onUsed
    const onClose = inv.onClose
    inv.p2p = undefined
    inv.onUsed = undefined
    inv.onClose = undefined
    const ctx: HookContext = { id: inv.id, codeHash: inv.codeHash }
    return Effect.gen(function* () {
      if (p2p?.onSettle) {
        const onSettle = p2p.onSettle
        yield* runHook(() => onSettle(state === "paired" ? "used" : "closed", p2p))
      }
      if (state === "paired" && onUsed) {
        yield* runHook(() => onUsed(device, ctx))
      }
      if (state !== "paired" && onClose) {
        yield* runHook(() => onClose(state, ctx))
      }
    })
  }

  const prune = (now: number): Effect.Effect<void> =>
    Effect.gen(function* () {
      const hooks: Array<Effect.Effect<void>> = []
      for (const inv of invitations.values()) {
        if (inv.expiresAt > now) continue
        if (isActive(inv)) {
          hooks.push(settle(inv, "expired", now))
          continue
        }
        invitations.delete(inv.id)
      }
      for (const hook of hooks) {
        yield* hook
      }
    })

  const hasActiveCodeHash = (codeHash: string) => {
    for (const inv of invitations.values()) {
      if (isActive(inv) && inv.codeHash === codeHash) return true
    }
    return false
  }

  const issueToken = Effect.fn("ServerPairing.issueToken")(function* (options?: IssueTokenOptions) {
    const now = yield* Clock.currentTimeMillis
    yield* prune(now)

    const active = [...invitations.values()].filter(isActive)
    const overflow = active.length - MAX_ACTIVE_CODES + 1
    const hooks: Array<Effect.Effect<void>> = []
    for (let i = 0; i < overflow; i++) {
      hooks.push(settle(active[i], "cancelled", now))
    }

    let code = encodePairToken()
    let codeHash = hashPairToken(code)
    while (hasActiveCodeHash(codeHash)) {
      code = encodePairToken()
      codeHash = hashPairToken(code)
    }

    const id = `pair_${randomBytes(12).toString("base64url")}`
    const expires = now + TTL_MS
    const workerName = options?.workerName !== undefined && options.workerName.length > 0 ? options.workerName : undefined
    const workerOnly = options?.workerOnly ?? workerName !== undefined

    invitations.set(id, {
      id,
      codeHash,
      state: "pending",
      expiresAt: expires,
      workerOnly,
      workerName,
      onUsed: options?.onUsed,
      onClose: options?.onClose,
    })

    for (const hook of hooks) {
      yield* hook
    }

    return {
      id,
      code,
      expires,
      expires_in: TTL_SECONDS,
      workerOnly,
      ...(workerName !== undefined ? { workerName } : {}),
    }
  })

  const consumeHttp = Effect.fn("ServerPairing.consumeHttp")(function* (rawCode: string, device?: DeviceSummary) {
    const now = yield* Clock.currentTimeMillis
    yield* prune(now)

    const code = normalizeCodeForRedirect(rawCode)
    if (!PAIR_TOKEN_REGEX.test(code)) return { ok: false } as const

    const codeHash = hashPairToken(code)
    let match: Invitation | undefined
    for (const inv of invitations.values()) {
      if (inv.state === "pending" && inv.codeHash === codeHash) {
        match = inv
        break
      }
    }
    if (match === undefined || match.workerOnly) return { ok: false } as const

    yield* settle(match, "paired", now, device)
    return { ok: true, id: match.id, codeHash } as const
  })

  return Service.of({
    issue: Effect.fn("ServerPairing.issue")(function* () {
      const issued = yield* issueToken()
      return { code: issued.code, expires_in: issued.expires_in }
    }),
    consume: Effect.fn("ServerPairing.consume")(function* (code) {
      return (yield* consumeHttp(code)).ok
    }),
    issueToken,
    consumeHttp,
    reserveP2p: Effect.fn("ServerPairing.reserveP2p")(function* (id) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      const inv = invitations.get(id)
      if (inv === undefined || inv.state !== "pending") return undefined
      const claimId = `claim_${randomBytes(8).toString("base64url")}`
      inv.state = "claimed"
      inv.claimId = claimId
      return claimId
    }),
    reserveByCode: Effect.fn("ServerPairing.reserveByCode")(function* (rawCode) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      const code = normalizeCodeForRedirect(rawCode)
      if (!PAIR_TOKEN_REGEX.test(code)) return undefined

      const codeHash = hashPairToken(code)
      for (const inv of invitations.values()) {
        if (inv.state === "pending" && inv.codeHash === codeHash) {
          const claimId = `claim_${randomBytes(8).toString("base64url")}`
          inv.state = "claimed"
          inv.claimId = claimId
          return {
            id: inv.id,
            claimId,
            workerOnly: inv.workerOnly,
            ...(inv.workerName !== undefined ? { workerName: inv.workerName } : {}),
          }
        }
      }
      return undefined
    }),
    consumeP2p: Effect.fn("ServerPairing.consumeP2p")(function* (id, device, claimId) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      const inv = invitations.get(id)
      if (inv === undefined || !isActive(inv) || inv.claimId !== claimId) return false

      yield* settle(inv, "paired", now, device)
      return true
    }),
    attachP2p: Effect.fn("ServerPairing.attachP2p")(function* (id, p2p) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      const inv = invitations.get(id)
      if (inv === undefined || !isActive(inv)) return false
      inv.p2p = p2p
      return true
    }),
    findByPairId: Effect.fn("ServerPairing.findByPairId")(function* (pairId) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      for (const inv of invitations.values()) {
        if (
          isActive(inv) &&
          inv.p2p !== undefined &&
          inv.p2p.pairId.slot === pairId.slot &&
          inv.p2p.pairId.gen === pairId.gen
        ) {
          return toInfo(inv)
        }
      }
      return undefined
    }),
    clearP2p: () => {
      const detached: Array<P2pPairing> = []
      for (const inv of invitations.values()) {
        if (inv.p2p !== undefined) {
          detached.push(inv.p2p)
          inv.p2p = undefined
        }
      }
      return detached
    },
    setPairedDevice: Effect.fn("ServerPairing.setPairedDevice")(function* (id, device) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)
      const inv = invitations.get(id)
      if (inv !== undefined && inv.state === "paired") {
        inv.device = device
      }
    }),
    cancel: Effect.fn("ServerPairing.cancel")(function* (id, reason = "cancelled") {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      const inv = invitations.get(id)
      if (inv === undefined || !isActive(inv)) return false

      yield* settle(inv, reason, now)
      return true
    }),
    rollbackP2p: Effect.fn("ServerPairing.rollbackP2p")(function* (id, reason = "cancelled") {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      const inv = invitations.get(id)
      if (inv === undefined) return false
      if (isActive(inv)) {
        yield* settle(inv, reason, now)
        return true
      }
      if (inv.state === "paired") {
        inv.state = reason
        inv.device = undefined
        inv.expiresAt = now + TERMINAL_STATUS_TTL_MS
        return true
      }
      return false
    }),
    hasActiveWorkerName: Effect.fn("ServerPairing.hasActiveWorkerName")(function* (workerName) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      for (const inv of invitations.values()) {
        if (isActive(inv) && inv.workerName === workerName) return true
      }
      return false
    }),
    cancelAll: Effect.fn("ServerPairing.cancelAll")(function* (reason = "policy") {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)

      const hooks: Array<Effect.Effect<void>> = []
      for (const inv of invitations.values()) {
        if (isActive(inv)) hooks.push(settle(inv, reason, now))
      }
      for (const hook of hooks) {
        yield* hook
      }
      return hooks.length
    }),
    status: Effect.fn("ServerPairing.status")(function* (id) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)
      const inv = invitations.get(id)
      if (inv === undefined) return undefined
      if (inv.state === "pending" || inv.state === "claimed") return { state: "pending" } as const
      if (inv.state === "paired") {
        return inv.device !== undefined ? { state: "paired", device: inv.device } : { state: "paired" }
      }
      return { state: inv.state }
    }),
    get: Effect.fn("ServerPairing.get")(function* (id) {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)
      const inv = invitations.get(id)
      if (inv === undefined || !isActive(inv)) return undefined
      return toInfo(inv)
    }),
    normalizeCodeForRedirect,
    activeCount: Effect.fn("ServerPairing.activeCount")(function* () {
      const now = yield* Clock.currentTimeMillis
      yield* prune(now)
      let count = 0
      for (const inv of invitations.values()) {
        if (isActive(inv)) count++
      }
      return count
    }),
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })

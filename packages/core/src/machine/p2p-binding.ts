import { createRequire } from "node:module"

// The `blood-p2p` binding (`@anomaly/p2p/bun` + `@anomaly/p2p/pair-token`), an optional dependency targeting Bun
// (`bun:ffi` + `Bun.udpSocket`). On runtimes without Bun FFI (`workerd`, Node SEA, unsupported platforms), this loader
// returns `undefined` cleanly without throwing or triggering retry loops. Module specifiers are held in variables so
// bundlers such as `workerd` leave the native modules out.

export const DEFAULT_RELAY_URL = "wss://p2p.anoma.ly/ws"
export const DEFAULT_STUN_ADDR = "p2p.anoma.ly:3478"
export const MAX_FRAME_BYTES = 65_497
export const TOKEN_PAIR_PROTOCOL = "opencode-pair-token/2"
export const PAIR_ALPN = TOKEN_PAIR_PROTOCOL

/** Canonical signature algorithm IDs matching `p2p_core.identity`. */
export const SigAlg = {
  Ed25519: 0x01,
} as const

/** Close reason codes matching `p2p_conn.CloseReason` / `bp_conn_abort`. */
export const CloseReason = {
  LocalClose: 0,
  RemoteClose: 1,
  DrainTimeout: 2,
  IdleTimeout: 3,
  IceFailed: 4,
  DtlsFailed: 5,
  SctpFailed: 6,
  IdentityMismatch: 7,
  Aborted: 8,
  Revoked: 9,
  PolicyDenied: 10,
  Transient: 11,
  WrongRole: 12,
  Busy: 13,
  Shutdown: 14,
} as const

export type CloseReasonCode = (typeof CloseReason)[keyof typeof CloseReason]

export type PathMode = "none" | "relay" | "direct-v4" | "direct-v6" | "direct-lan"
export type ConnPhase = "init" | "connecting" | "relay-only" | "connected" | "draining" | "closed"
export type PairStatus = "open" | "used" | "closed"

export interface CarrierDescription {
  readonly type: "blood-p2p"
  readonly route?: { readonly path: "relayed" | "direct"; readonly rtt: number }
}

export interface P2pCarrier {
  readonly send: (message: Uint8Array) => Promise<void>
  readonly receive: () => Promise<Uint8Array>
  readonly close: () => void
  readonly describe?: () => CarrierDescription
}

export interface StreamLike {
  write(bytes: Uint8Array): Promise<void>
  read(): Promise<Uint8Array | null>
  close(): void
}

export interface PeerStream extends StreamLike {
  readonly id: number
  readonly conn?: PeerConn
  readonly bufferedRxBytes?: number
  writeMany?(chunks: readonly Uint8Array[]): Promise<void>
  reset?(code?: number): void
  toCarrier?(): P2pCarrier
}

export interface AbortOptions {
  readonly lingerMs?: number
}

export interface CloseOptions {
  readonly reason?: CloseReasonCode
  readonly lingerMs?: number
}

export interface ConnStats {
  readonly mode: PathMode
  readonly phase: ConnPhase
  readonly rttMs: number
  readonly bytesTx: number
  readonly bytesRx: number
  readonly framesTx: number
  readonly framesRx: number
}

export interface PeerConn {
  readonly remoteId: string
  readonly remoteKey: Uint8Array
  readonly remotePeerId: Uint8Array
  readonly protocol: string | undefined
  readonly isInitiator: boolean
  readonly rawDataChannel?: boolean
  readonly mode: PathMode
  readonly maxFrameBytes?: number
  readonly rttMs: number
  readonly closed: boolean
  readonly closeReason: CloseReasonCode | null
  readonly phase: ConnPhase
  openStream(): PeerStream
  acceptStream(): Promise<PeerStream | null>
  onPathChange?(listener: (mode: PathMode, rttMs: number) => void): () => void
  onClose(listener: (reason: CloseReasonCode, retryable: boolean) => void): () => void
  stats?(): ConnStats
  describe(): CarrierDescription
  close(): void
  abort(reason?: CloseReasonCode, options?: AbortOptions): Promise<void>
}

export interface P2pIdentity {
  readonly sigAlg: number
  readonly publicKey: Uint8Array
  readonly peerId: Uint8Array
  readonly id: string
  sign(data: Uint8Array): Promise<Uint8Array>
}

export interface PairPublishOptions {
  readonly lookupKey: P2pIdentity | Uint8Array
  readonly seq: number
  readonly status: PairStatus
  readonly ttlSecs?: number
  readonly timeoutMs?: number
}

export interface PairPublished {
  readonly lookupIdHex: string
  readonly seq: number
  readonly status: PairStatus
  readonly ttlSecs: number
}

export interface SignalClient {
  readonly authed: boolean
  readonly id: string
  readonly urls: readonly string[]
  ready?(timeoutMs?: number): Promise<void>
  pairPublish(options: PairPublishOptions): Promise<PairPublished>
  updateUrls?(urls: readonly string[]): void
  close?(): void
}

export interface PeerEndpoint {
  readonly id: string
  readonly sigAlg: number
  readonly publicKey: Uint8Array
  readonly peerId: Uint8Array
  readonly udpPort: number
  readonly udpPortV6: number
  readonly signal: SignalClient
  connect(
    peerId: Uint8Array | string,
    options?: {
      readonly protocol?: string
      readonly expectedPeerId?: Uint8Array | string | false
      readonly timeoutMs?: number
    },
  ): Promise<PeerConn>
  accept(): Promise<PeerConn | null>
  updateRelays(urls: readonly string[]): Promise<void>
  close(options?: CloseOptions): Promise<void>
}

export interface BindOptions {
  readonly secretKey: Uint8Array
  readonly relayUrl?: string | false
  readonly relayUrls?: readonly string[]
  readonly stunAddr?: string | false
  readonly stunTimeoutMs?: number
  readonly bindHost?: string
  readonly bindPort?: number
  readonly ipv6?: boolean
  readonly udp?: boolean
  readonly libPath?: string
  readonly maxConns?: number
  readonly rawDataChannel?: boolean
  readonly rxHighWaterBytes?: number
  readonly acceptPool?: true | "opencode" | Record<string, unknown>
  readonly onAuthorize?: (
    peerId: Uint8Array,
    protocol: string | undefined,
  ) => CloseReasonCode | null | undefined | Promise<CloseReasonCode | null | undefined>
  readonly keepaliveMs?: number
  readonly createWebSocket?: (url: string) => WebSocket
  readonly onConnection?: (conn: PeerConn) => void
  readonly onSignalError?: (err: { readonly code: string; readonly message: string }) => void
}

export interface TokenPairId {
  readonly slot: number
  readonly gen: number
}

export interface TokenLookupKey {
  readonly lookupSeed: Uint8Array
  readonly lookupIdentity: P2pIdentity
  readonly lookupPub: Uint8Array
  readonly lookupPubHex: string
  readonly lookupId: Uint8Array
  readonly lookupIdHex: string
  readonly psk: Uint8Array
  wipe(): void
}

export interface EnrollReq {
  readonly deviceSigAlg: number
  readonly devicePub: Uint8Array
  readonly role: string
  readonly name: string
  readonly platform: string
}

export interface EnrollResp {
  readonly serverSigAlg: number
  readonly serverPub: Uint8Array
  readonly deviceId: string
  readonly assignedName: string
  readonly relayUrls: readonly string[]
  readonly serverName?: string
  readonly ext?: Uint8Array
}

export interface TokenClaimResult {
  readonly id: TokenPairId
  readonly req: EnrollReq
  readonly devicePeerId: Uint8Array
  readonly devicePeerIdHex: string
}

export interface TokenTableInsertOptions {
  readonly ttlMs?: number
  readonly nowMs?: number
}

export interface TokenTableRespondOptions {
  readonly nonceH?: Uint8Array
  readonly ephHSeed?: Uint8Array
  readonly nowMs?: number
}

export type TokenHostState = "pending" | "claimed" | "completed" | "expired"

export interface TokenPairTable {
  activeCount(): number
  prune(nowMs?: number): number
  state(id: TokenPairId): TokenHostState | undefined
  insert(
    token: string | Uint8Array | TokenLookupKey,
    options?: TokenTableInsertOptions,
  ): Promise<{ readonly id: TokenPairId; readonly keys: TokenLookupKey }>
  claim(reqBytes: Uint8Array, nowMs?: number): Promise<TokenClaimResult>
  respond(
    id: TokenPairId,
    serverKey: P2pIdentity | Uint8Array,
    resp: EnrollResp,
    options?: TokenTableRespondOptions,
  ): Promise<Uint8Array>
  cancel(id: TokenPairId): boolean
  wipe(): void
}

export interface BunBinding {
  readonly bind: (options: BindOptions) => Promise<PeerEndpoint>
  readonly toCarrier: (stream: StreamLike, describe?: () => CarrierDescription) => P2pCarrier
  readonly CloseReason: typeof CloseReason
  readonly MAX_FRAME_BYTES: number
  readonly DEFAULT_RELAY_URL: string
  readonly DEFAULT_STUN_ADDR: string
}

export interface PairBinding {
  readonly TOKEN_PAIR_PROTOCOL: string
  readonly PAIR_TOKEN_BYTES: number
  readonly PAIR_TOKEN_LENGTH: number
  readonly TOKEN_PAIR_DEFAULT_TTL_MS: number
  readonly TOKEN_PAIR_DEFAULT_MAX_ACTIVE: number
  readonly encodePairToken: (bytes: Uint8Array) => string
  readonly generatePairToken: () => string
  readonly parsePairToken: (input: string) => Uint8Array
  readonly deriveTokenLookupKey: (token: string | Uint8Array) => Promise<TokenLookupKey>
  readonly TokenPairTable: new (maxActive?: number) => TokenPairTable
}

export interface Binding {
  readonly bun: BunBinding
  readonly pair: PairBinding
}

const bunPackage = "@anomaly/p2p/bun"
const pairPackage = "@anomaly/p2p/pair-token"

const PERMANENT_MISSING_CODES = new Set([
  "MODULE_NOT_FOUND",
  "ERR_MODULE_NOT_FOUND",
  "ERR_DLOPEN_FAILED",
  "ERR_PACKAGE_PATH_NOT_EXPORTED",
  "ERR_UNSUPPORTED_DIR_IMPORT",
  "ENOENT",
])

/** Whether an error indicates the native `@anomaly/p2p` binding is permanently absent in this runtime. */
export function isPermanentMissingBindingError(error: unknown): boolean {
  if (!(error instanceof Error)) return false
  const code = "code" in error && typeof error.code === "string" ? error.code : undefined
  if (code !== undefined && PERMANENT_MISSING_CODES.has(code)) return true
  const msg = error.message
  return (
    msg.includes("Cannot find module") ||
    msg.includes("Cannot find package") ||
    msg.includes("bun:ffi") ||
    msg.includes("libblood_p2p") ||
    msg.includes("import.meta.url") ||
    msg.includes("ERR_DLOPEN_FAILED") ||
    msg.includes("dlopen") ||
    msg.includes("Bun is not defined")
  )
}

function loadModule<T>(specifier: string, requireFn: NodeRequire): T {
  // Use createRequire only (Bun loads ESM via require natively); dynamic import(variable) fails Miniflare's
  // workerd module analyzer with ERR_MODULE_DYNAMIC_SPEC.
  return requireFn(specifier) as T
}

let cached: Promise<Binding | undefined> | undefined

/**
 * Lazily loads `@anomaly/p2p/bun` and `@anomaly/p2p/pair-token`.
 * Returns `undefined` cleanly on runtimes without Bun FFI (`workerd`, Node SEA, missing platform binaries)
 * without throwing or retrying.
 */
export async function loadBinding(): Promise<Binding | undefined> {
  if (cached !== undefined) return cached
  cached = (async (): Promise<Binding | undefined> => {
    if (typeof (globalThis as Record<string, unknown>).Bun === "undefined") return undefined
    if (typeof import.meta.url !== "string" || import.meta.url.length === 0) return undefined
    try {
      const req = createRequire(import.meta.url)
      const bun = loadModule<BunBinding>(bunPackage, req)
      const pair = loadModule<PairBinding>(pairPackage, req)
      if (typeof bun?.bind !== "function" || typeof pair?.TokenPairTable !== "function") return undefined
      return { bun, pair }
    } catch {
      return undefined
    }
  })()
  return cached
}

export default loadBinding
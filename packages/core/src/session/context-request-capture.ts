import type { Database } from "../database/database.js"

type CaptureDB = Database.Interface["db"] | object

export interface CapturedModelRef {
  readonly providerID: string
  readonly id: string
  readonly variant?: string
}

export interface CapturedInitialSlice {
  readonly key: string
  readonly text: string
}

export interface CapturedRequest {
  readonly sessionCreatedAt: number
  readonly agentID: string
  readonly sessionAgent: string | null
  readonly agentHasSystem: boolean
  readonly model: CapturedModelRef
  readonly sessionModel: CapturedModelRef | null
  readonly compactionSeq: number
  readonly instEpochStart: number | null
  readonly instThroughSeq: number | null
  readonly throughSeq: number
  readonly preSystemTexts: readonly string[]
  readonly preInitialSlices: readonly CapturedInitialSlice[]
  readonly postSystemTexts: readonly string[]
  readonly toolNames: readonly string[]
  readonly tools: readonly unknown[]
  readonly injectedMessageCount: number
  readonly injectedMessageTokens: number
  readonly replacedOrRemoved: boolean
}

export interface PreMessageSnapshot {
  readonly refs: ReadonlySet<object>
  readonly metaIDs: ReadonlyMap<string, number>
  readonly plainIDs: ReadonlyMap<string, number>
}

const MAX_SESSIONS_PER_DB = 32
const store = new WeakMap<CaptureDB, Map<string, CapturedRequest>>()

export function snapshotPreMessages(
  messages: ReadonlyArray<{ readonly id?: string; readonly metadata?: unknown }>,
): PreMessageSnapshot {
  const refs = new Set<object>(messages)
  const metaIDs = new Map<string, number>()
  const plainIDs = new Map<string, number>()
  for (const msg of messages) {
    if (msg.id === undefined) continue
    const target = msg.metadata !== undefined ? metaIDs : plainIDs
    target.set(msg.id, (target.get(msg.id) ?? 0) + 1)
  }
  return { refs, metaIDs, plainIDs }
}

export function diffPostMessages<M extends { readonly id?: string }>(
  snapshot: PreMessageSnapshot,
  postMessages: readonly M[],
): { readonly injected: readonly M[]; readonly replacedOrRemoved: boolean } {
  const remainingMeta = new Map(snapshot.metaIDs)
  const remainingPlain = new Map(snapshot.plainIDs)
  const matchedRefs = new Set<object>()
  let matchedMeta = 0
  let replaced = false
  const injected: M[] = []
  for (const msg of postMessages) {
    if (snapshot.refs.has(msg) && !matchedRefs.has(msg)) {
      matchedRefs.add(msg)
      continue
    }
    if (msg.id !== undefined) {
      const metaLeft = remainingMeta.get(msg.id) ?? 0
      if (metaLeft > 0) {
        remainingMeta.set(msg.id, metaLeft - 1)
        matchedMeta += 1
        continue
      }
      const plainLeft = remainingPlain.get(msg.id) ?? 0
      if (plainLeft > 0) {
        remainingPlain.set(msg.id, plainLeft - 1)
        replaced = true
        continue
      }
    }
    injected.push(msg)
  }
  return { injected, replacedOrRemoved: replaced || matchedRefs.size + matchedMeta < snapshot.refs.size }
}

export function recordCapturedRequest(db: CaptureDB, sessionID: string, entry: CapturedRequest): void {
  let map = store.get(db)
  if (!map) {
    map = new Map()
    store.set(db, map)
  }
  if (map.has(sessionID)) map.delete(sessionID)
  else if (map.size >= MAX_SESSIONS_PER_DB) {
    const oldest = map.keys().next().value
    if (oldest !== undefined) map.delete(oldest)
  }
  map.set(sessionID, entry)
}

export function getCapturedRequest(db: CaptureDB, sessionID: string): CapturedRequest | undefined {
  const map = store.get(db)
  const hit = map?.get(sessionID)
  if (!map || !hit) return undefined
  map.delete(sessionID)
  map.set(sessionID, hit)
  return hit
}

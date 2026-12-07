export * as MediaLimit from "./media-limit.js"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Layer } from "effect"
import type { SessionRunnerModel } from "./runner/model.js"
import type { SessionSchema } from "./schema.js"

export type MediaKind = "image" | "pdf" | "video" | "audio"

export type MediaCounts = Readonly<Record<MediaKind, number>>

export interface Window {
  readonly trigger: number
  readonly target: number
}

export interface Bounds {
  readonly counts?: Readonly<Partial<Record<MediaKind, Window>>>
  readonly totalBytes?: Window
}

export interface Interface {
  /** Returns learned per-route and per-session media caps, or undefined when none apply. */
  readonly bounds: (sessionID: SessionSchema.ID, resolved: SessionRunnerModel.Resolved) => Bounds | undefined
  /** Records a provider media-count rejection; returns true only when a cap was lowered below what was sent. */
  readonly recordCountFailure: (
    sessionID: SessionSchema.ID,
    resolved: SessionRunnerModel.Resolved,
    message: string,
    sent: MediaCounts,
  ) => boolean
  /** Tightens the session's inline media byte budget after a payload-too-large rejection; returns true if media can shrink. */
  readonly recordPayloadFailure: (sessionID: SessionSchema.ID, sentBytes: number) => boolean
  /** Clears a session's learned per-session media caps after compaction shrinks its history. */
  readonly clearSession: (sessionID: SessionSchema.ID) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/MediaLimit") {}

const ALL_KINDS: ReadonlyArray<MediaKind> = ["image", "pdf", "video", "audio"]

const KIND_PATTERNS: ReadonlyArray<readonly [MediaKind, RegExp]> = [
  ["pdf", /\bpdfs?\b|\btoo_many_pdfs\b/i],
  ["video", /\bvideos?\b|\btoo_many_videos\b/i],
  ["audio", /\baudios?\b|\btoo_many_audios\b/i],
  ["image", /\bimages?\b|\btoo_many_images\b/i],
]

const MAX_COUNT_PATTERNS: ReadonlyArray<RegExp> = [
  /\bmax(?:imum)?(?:\s+allowed)?(?:\s+(?:number\s+of\s+)?(?:images?|pdfs?|videos?|audios?))?(?:\s+of)?(?:\s*:\s*|\s*\(\s*|\s+)(\d+)\b/i,
  /\bat most (\d+) (?:new )?(?:image|pdf|video|audio)(?:s|\(s\))?\b/i,
  /\d+\s*>\s*(\d+)/,
  /\blimit\s*(?:of\s+|\(\s*)(\d+)\b/i,
  /\bmay include (\d+) (?:images?|pdfs?|videos?|audios?)\b/i,
]

const ONE_MEDIA_PATTERN = /\bmay include one (?:image|pdf|video|audio)\b/i
const PER_TURN_PATTERN = /\bper turn\b/i

/** Extracts which media kind(s) and optional numeric cap a provider media-limit error reported. */
export const parseMediaCountLimit = (
  message: string,
): { readonly kinds: ReadonlyArray<MediaKind>; readonly max: number | undefined } => {
  const matched = KIND_PATTERNS.filter(([, pattern]) => pattern.test(message)).map(([kind]) => kind)
  const kinds = matched.length > 0 ? matched : ALL_KINDS
  for (const pattern of MAX_COUNT_PATTERNS) {
    const match = pattern.exec(message)
    if (match?.[1] !== undefined) return { kinds, max: Number.parseInt(match[1], 10) }
  }
  if (ONE_MEDIA_PATTERN.test(message)) return { kinds, max: 1 }
  return { kinds, max: undefined }
}

/** Leaves ~25% headroom below a learned count cap so following turns keep the provider's prompt cache warm. */
export const hysteresisTarget = (cap: number) => (cap <= 2 ? cap : Math.max(1, Math.floor(cap * 0.75)))

const mergeCounts = (
  route: Partial<Record<MediaKind, Window>> | undefined,
  session: Partial<Record<MediaKind, Window>> | undefined,
) => {
  if (route === undefined) return session
  if (session === undefined) return route
  const merged: Partial<Record<MediaKind, Window>> = { ...route }
  for (const kind of ALL_KINDS) {
    const sc = session[kind]
    if (sc === undefined) continue
    const rc = merged[kind]
    if (rc === undefined || sc.trigger < rc.trigger) merged[kind] = sc
  }
  return merged
}

// Explicit per-request count caps are shared per route (provider/model/baseURL), matching ThinkingSignature.
// Fallback halving (when no numeric limit was reported) and per-turn caps stay scoped to the failing session.
const routeKey = (resolved: SessionRunnerModel.Resolved) => {
  const baseURL = resolved.model.api.baseURL
  return `${resolved.ref.providerID}/${resolved.ref.id}/${typeof baseURL === "string" ? baseURL : ""}`
}

export const layer = Layer.sync(Service, () => {
  const routeCounts = new Map<string, Partial<Record<MediaKind, Window>>>()
  const sessionCounts = new Map<SessionSchema.ID, Partial<Record<MediaKind, Window>>>()
  const sessionBytes = new Map<SessionSchema.ID, Window>()

  return Service.of({
    bounds: (sessionID, resolved) => {
      const counts = mergeCounts(routeCounts.get(routeKey(resolved)), sessionCounts.get(sessionID))
      const totalBytes = sessionBytes.get(sessionID)
      if (counts === undefined && totalBytes === undefined) return undefined
      return {
        ...(counts === undefined ? {} : { counts }),
        ...(totalBytes === undefined ? {} : { totalBytes }),
      }
    },
    recordCountFailure: (sessionID, resolved, message, sent) => {
      const parsed = parseMediaCountLimit(message)
      const key = routeKey(resolved)
      const currentRoute = routeCounts.get(key)
      const currentSession = sessionCounts.get(sessionID)
      const shareAcrossRoute = parsed.max !== undefined && !PER_TURN_PATTERN.test(message)
      let nextRoute = currentRoute
      let nextSession = currentSession
      let changed = false

      for (const kind of parsed.kinds) {
        const count = sent[kind]
        if (count === 0) continue
        const prevRoute = currentRoute?.[kind]?.trigger
        const prevSession = currentSession?.[kind]?.trigger
        const prev =
          prevRoute !== undefined && prevSession !== undefined
            ? Math.min(prevRoute, prevSession)
            : (prevRoute ?? prevSession)

        if (parsed.max !== undefined && parsed.max < count && (prev === undefined || parsed.max < prev)) {
          const window = { trigger: parsed.max, target: hysteresisTarget(parsed.max) }
          if (shareAcrossRoute) nextRoute = { ...nextRoute, [kind]: window }
          else nextSession = { ...nextSession, [kind]: window }
          changed = true
          continue
        }

        const halved = count <= 1 ? (parsed.max === 0 && prev !== 0 ? 0 : undefined) : Math.max(1, Math.floor(Math.min(count, prev ?? count) / 2))
        if (halved === undefined || (prev !== undefined && halved >= prev)) continue
        nextSession = { ...nextSession, [kind]: { trigger: halved, target: hysteresisTarget(halved) } }
        changed = true
      }

      if (!changed) return false
      if (nextRoute !== currentRoute && nextRoute !== undefined) routeCounts.set(key, nextRoute)
      if (nextSession !== currentSession && nextSession !== undefined) sessionCounts.set(sessionID, nextSession)
      return true
    },
    recordPayloadFailure: (sessionID, sentBytes) => {
      if (sentBytes <= 0) return false
      const prev = sessionBytes.get(sessionID)?.trigger
      const trigger = prev === undefined ? sentBytes - 1 : Math.min(prev - 1, sentBytes - 1)
      if (trigger < 0) return false
      sessionBytes.set(sessionID, { trigger, target: Math.floor(trigger / 2) })
      return true
    },
    clearSession: (sessionID) => {
      sessionCounts.delete(sessionID)
      sessionBytes.delete(sessionID)
    },
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
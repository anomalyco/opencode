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
  /** Records a provider media-count rejection; returns true when the retry will send fewer items. */
  readonly recordCountFailure: (
    sessionID: SessionSchema.ID,
    resolved: SessionRunnerModel.Resolved,
    message: string,
    sent: MediaCounts,
  ) => boolean
  /** Tightens the session's inline media byte budget for this route after a payload-too-large rejection. */
  readonly recordPayloadFailure: (
    sessionID: SessionSchema.ID,
    resolved: SessionRunnerModel.Resolved,
    sentBytes: number,
  ) => boolean
  /** Clears a session's learned per-session media caps after compaction shrinks its history. */
  readonly clearSession: (sessionID: SessionSchema.ID) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/MediaLimit") {}

const ALL_KINDS: ReadonlyArray<MediaKind> = ["image", "pdf", "video", "audio"]

const KIND_PATTERNS: ReadonlyArray<readonly [MediaKind, RegExp]> = [
  ["pdf", /\bpdfs?\b|\bdocuments?\b|\btoo_many_pdfs\b/i],
  ["video", /\bvideos?\b|\btoo_many_videos\b/i],
  ["audio", /\baudios?\b|\btoo_many_audios\b/i],
  ["image", /\bimages?\b|\btoo_many_images\b/i],
]

const MAX_COUNT_PATTERNS: ReadonlyArray<RegExp> = [
  /\bmax(?:imum)?(?:\s+allowed)?(?:\s+(?:number\s+of\s+)?(?:images?|pdfs?|documents?|videos?|audios?))?(?:\s+(?:of|is))?(?:\s*:\s*|\s*\(\s*|\s+)(\d+)\b/i,
  /\bat most (\d+) (?:new )?(?:image|pdf|document|video|audio)(?:s|\(s\))?\b/i,
  /\b(?:\d+|images?|pdfs?|documents?|pages?|videos?|audios?)\s*>\s*(\d+)\b/i,
  /\blimit\s*(?:of\s+|\(\s*)(\d+)\b/i,
  /\bmay include (one|\d+) (?:images?|pdfs?|documents?|videos?|audios?)\b/i,
]

const SCOPED_CAP_PATTERN = /\bper (?:turn|message)\b/i

/** Extracts which media kind(s) and optional numeric cap a provider media-limit error reported. */
export const parseMediaCountLimit = (
  message: string,
): { readonly kinds: ReadonlyArray<MediaKind>; readonly max: number | undefined } => {
  const matched = KIND_PATTERNS.filter(([, pattern]) => pattern.test(message)).map(([kind]) => kind)
  const kinds = matched.length > 0 ? matched : ALL_KINDS
  for (const pattern of MAX_COUNT_PATTERNS) {
    const match = pattern.exec(message)
    if (match?.[1] === undefined) continue
    const raw = match[1].toLowerCase()
    return { kinds, max: raw === "one" ? 1 : Number.parseInt(raw, 10) }
  }
  return { kinds, max: undefined }
}

/** Leaves ~25% headroom below a learned count cap so following turns keep the provider's prompt cache warm. */
export const hysteresisTarget = (cap: number) => (cap <= 1 ? cap : Math.max(1, Math.floor(cap * 0.75)))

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

// Explicit per-request count caps are shared per pre-hook route (provider/model/baseURL), matching ThinkingSignature.
// Fallback halving, per-turn/per-message caps, and payload byte caps stay scoped to (session, route) so model
// switches don't inherit another route's limit.
const routeKey = (resolved: SessionRunnerModel.Resolved) => {
  const baseURL = resolved.model.api.baseURL
  return `${resolved.ref.providerID}/${resolved.ref.id}/${typeof baseURL === "string" ? baseURL : ""}`
}

export const layer = Layer.sync(Service, () => {
  const routeCounts = new Map<string, Partial<Record<MediaKind, Window>>>()
  const sessionCounts = new Map<SessionSchema.ID, Map<string, Partial<Record<MediaKind, Window>>>>()
  const sessionBytes = new Map<SessionSchema.ID, Map<string, Window>>()

  return Service.of({
    bounds: (sessionID, resolved) => {
      const key = routeKey(resolved)
      const counts = mergeCounts(routeCounts.get(key), sessionCounts.get(sessionID)?.get(key))
      const totalBytes = sessionBytes.get(sessionID)?.get(key)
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
      const currentSession = sessionCounts.get(sessionID)?.get(key)
      const shareAcrossRoute = parsed.max !== undefined && !SCOPED_CAP_PATTERN.test(message)
      let nextRoute = currentRoute
      let nextSession = currentSession
      let willShrink = false

      for (const kind of parsed.kinds) {
        const count = sent[kind]
        if (count === 0) continue
        const prevRoute = currentRoute?.[kind]?.trigger
        const prevSession = currentSession?.[kind]?.trigger
        const prev =
          prevRoute !== undefined && prevSession !== undefined
            ? Math.min(prevRoute, prevSession)
            : (prevRoute ?? prevSession)

        // Another concurrent session may have already lowered the route cap below what this request sent;
        // retry with that cap instead of halving again.
        if (prev !== undefined && prev < count && (parsed.max === undefined || parsed.max >= prev)) {
          willShrink = true
          continue
        }

        if (parsed.max !== undefined && parsed.max < count && (prev === undefined || parsed.max < prev)) {
          const window = { trigger: parsed.max, target: hysteresisTarget(parsed.max) }
          if (shareAcrossRoute) nextRoute = { ...nextRoute, [kind]: window }
          else nextSession = { ...nextSession, [kind]: window }
          willShrink = true
          continue
        }

        const halved =
          count <= 1
            ? parsed.max === 0 && prev !== 0
              ? 0
              : undefined
            : Math.max(1, Math.floor(Math.min(count, prev ?? count) / 2))
        if (halved === undefined || (prev !== undefined && halved >= prev)) continue
        nextSession = { ...nextSession, [kind]: { trigger: halved, target: hysteresisTarget(halved) } }
        willShrink = true
      }

      if (!willShrink) return false
      if (nextRoute !== currentRoute && nextRoute !== undefined) routeCounts.set(key, nextRoute)
      if (nextSession !== currentSession && nextSession !== undefined) {
        const byRoute = sessionCounts.get(sessionID) ?? new Map<string, Partial<Record<MediaKind, Window>>>()
        byRoute.set(key, nextSession)
        sessionCounts.set(sessionID, byRoute)
      }
      return true
    },
    recordPayloadFailure: (sessionID, resolved, sentBytes) => {
      if (sentBytes <= 0) return false
      const key = routeKey(resolved)
      const byRoute = sessionBytes.get(sessionID)
      const prev = byRoute?.get(key)?.trigger
      const trigger = prev === undefined ? sentBytes - 1 : Math.min(prev - 1, sentBytes - 1)
      if (trigger < 0) return false
      const next = byRoute ?? new Map<string, Window>()
      next.set(key, { trigger, target: Math.floor(trigger / 2) })
      sessionBytes.set(sessionID, next)
      return true
    },
    clearSession: (sessionID) => {
      sessionCounts.delete(sessionID)
      sessionBytes.delete(sessionID)
    },
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })

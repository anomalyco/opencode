export * as MediaLimit from "./media-limit.js"

import type { AIError } from "@opencode/ai/effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Option, Stream } from "effect"
import { Bus } from "../bus.js"
import { SessionEvent } from "./event.js"
import { SessionRunnerModel } from "./runner/model.js"
import type { SessionSchema } from "./schema.js"

export const KINDS = ["image", "pdf", "video", "audio"] as const
export type MediaKind = (typeof KINDS)[number]
export type MediaCounts = Readonly<Record<MediaKind, number>>

export interface Window {
  readonly trigger: number
  readonly target: number
}

export interface Bounds {
  readonly counts?: Readonly<Partial<Record<MediaKind, Window>>>
  readonly rejectedPdfs?: ReadonlySet<string>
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
  /** Remembers one rejected PDF for this session and route, without retaining its bytes. */
  readonly rejectPdf: (sessionID: SessionSchema.ID, resolved: SessionRunnerModel.Resolved, hash: string) => boolean
  /** Clears learned size/count caps after compaction, but keeps rejected document hashes. */
  readonly clearSession: (sessionID: SessionSchema.ID) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/MediaLimit") {}

/** A document validation failure is not a request-wide limit on the number of PDFs. */
export const isPdfRejection = (error: AIError) => {
  if (error.reason._tag !== "InvalidRequest") return false
  // Stream errors may be reported even after a successful HTTP response.
  const streamFailure =
    (error.status === undefined || error.status === 101 || (error.status >= 200 && error.status < 300)) &&
    error.reason.body
  if (error.status !== 400 && error.status !== 422 && !streamFailure) return false
  const detail = [error.message, error.reason.body].filter(Boolean).join("\n")
  return (
    /\b(?:the pdf specified was not valid|invalid pdf|malformed pdf|corrupt(?:ed)? pdf)\b/i.test(detail) ||
    /\b(?:too many pdf pages|pdf (?:document )?(?:has|with) \d+ pages[^.\n]*exceeds|(?:maximum of|at most|up to|only provide) \d+ pdf pages)\b/i.test(
      detail,
    )
  )
}

const KIND_PATTERNS: ReadonlyArray<readonly [MediaKind, RegExp]> = [
  ["pdf", /\bpdfs?\b|\bdocuments?\b|\btoo_many_pdfs\b/i],
  ["video", /\bvideos?\b|\btoo_many_videos\b/i],
  ["audio", /\baudios?\b|\btoo_many_audios\b/i],
  ["image", /\bimages?\b|\btoo_many_images\b/i],
]

const MAX_COUNT_PATTERNS: ReadonlyArray<RegExp> = [
  /\bmax(?:imum)?(?:\s+allowed)?(?:\s+(?:number\s+of\s+)?(?:images?|pdfs?|documents?|videos?|audios?))?(?:\s+for\s+model\s+\S+)?(?:\s+(?:of|is))?(?:\s*:\s*|\s*\(\s*|\s+)(\d+)\b/i,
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
  const kinds = matched.length > 0 ? matched : KINDS
  const raw = MAX_COUNT_PATTERNS.map((pattern) => pattern.exec(message)?.[1]).find((value) => value !== undefined)
  return { kinds, max: raw === undefined ? undefined : raw.toLowerCase() === "one" ? 1 : Number.parseInt(raw, 10) }
}

// Leaves ~25% headroom below a learned count cap so following turns keep the provider's prompt cache warm.
const toWindow = (trigger: number): Window => ({
  trigger,
  target: trigger <= 1 ? trigger : Math.max(1, Math.floor(trigger * 0.75)),
})

const mergeCounts = (
  route: Readonly<Partial<Record<MediaKind, Window>>> | undefined,
  session: Readonly<Partial<Record<MediaKind, Window>>> | undefined,
) => {
  if (route === undefined) return session
  if (session === undefined) return route
  const merged: Partial<Record<MediaKind, Window>> = { ...route }
  for (const kind of KINDS) {
    const sc = session[kind]
    if (sc !== undefined && (merged[kind] === undefined || sc.trigger < merged[kind].trigger)) merged[kind] = sc
  }
  return merged
}

const nextCap = (count: number, max: number | undefined, prev: number) => {
  // Another concurrent session may have already lowered the route cap below what this request sent.
  if (prev < count && (max === undefined || max >= prev)) return { reuse: true as const }
  if (max !== undefined && max < count && max < prev) return { reuse: false as const, explicit: true, cap: max }
  const halved =
    count <= 1 ? (max === 0 && prev > 0 ? 0 : undefined) : Math.max(1, Math.floor(Math.min(count, prev) / 2))
  if (halved === undefined || halved >= prev) return undefined
  return { reuse: false as const, explicit: false, cap: halved }
}

// Explicit per-request count caps are shared per pre-hook route (provider/model/baseURL), matching ThinkingSignature.
// Fallback halving, per-turn/per-message caps, and payload byte caps stay scoped to (session, route) so model
// switches don't inherit another route's limit.

const make = Effect.gen(function* () {
  const routeCounts = new Map<string, Partial<Record<MediaKind, Window>>>()
  const sessions = new Map<SessionSchema.ID, Map<string, Bounds>>()
  const bus = Option.getOrUndefined(yield* Effect.serviceOption(Bus.Service))
  if (bus)
    yield* bus.subscribe(SessionEvent.Deleted).pipe(
      Stream.runForEach((event) =>
        Effect.sync(() => {
          sessions.delete(event.data.sessionID)
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )

  const setSession = (sessionID: SessionSchema.ID, key: string, patch: Bounds) => {
    const byRoute = sessions.get(sessionID) ?? new Map<string, Bounds>()
    byRoute.set(key, { ...byRoute.get(key), ...patch })
    sessions.set(sessionID, byRoute)
  }

  return Service.of({
    bounds: (sessionID, resolved) => {
      const key = SessionRunnerModel.routeKey(resolved)
      const session = sessions.get(sessionID)?.get(key)
      const counts = mergeCounts(routeCounts.get(key), session?.counts)
      if (session === undefined && counts === undefined) return undefined
      return { ...session, counts }
    },
    recordCountFailure: (sessionID, resolved, message, sent) => {
      const parsed = parseMediaCountLimit(message)
      const key = SessionRunnerModel.routeKey(resolved)
      const currentRoute = routeCounts.get(key)
      const currentSession = sessions.get(sessionID)?.get(key)?.counts
      const shareAcrossRoute = parsed.max !== undefined && !SCOPED_CAP_PATTERN.test(message)
      let nextRoute: Partial<Record<MediaKind, Window>> | undefined
      let nextSession: Partial<Record<MediaKind, Window>> | undefined
      let willShrink = false

      for (const kind of parsed.kinds) {
        if (sent[kind] === 0) continue
        const prev = Math.min(currentRoute?.[kind]?.trigger ?? Infinity, currentSession?.[kind]?.trigger ?? Infinity)
        const update = nextCap(sent[kind], parsed.max, prev)
        if (update === undefined) continue
        willShrink = true
        if (update.reuse) continue
        const window = toWindow(update.cap)
        if (update.explicit && shareAcrossRoute) {
          nextRoute ??= { ...currentRoute }
          nextRoute[kind] = window
        } else {
          nextSession ??= { ...currentSession }
          nextSession[kind] = window
        }
      }

      if (!willShrink) return false
      if (nextRoute !== undefined) routeCounts.set(key, nextRoute)
      if (nextSession !== undefined) setSession(sessionID, key, { counts: nextSession })
      return true
    },
    recordPayloadFailure: (sessionID, resolved, sentBytes) => {
      if (sentBytes <= 0) return false
      const key = SessionRunnerModel.routeKey(resolved)
      const prev = sessions.get(sessionID)?.get(key)?.totalBytes?.trigger
      const trigger = prev === undefined ? sentBytes - 1 : Math.min(prev - 1, sentBytes - 1)
      if (trigger < 0) return false
      setSession(sessionID, key, { totalBytes: { trigger, target: Math.floor(trigger / 2) } })
      return true
    },
    rejectPdf: (sessionID, resolved, hash) => {
      const key = SessionRunnerModel.routeKey(resolved)
      const rejected = sessions.get(sessionID)?.get(key)?.rejectedPdfs
      if (rejected?.has(hash)) return false
      setSession(sessionID, key, { rejectedPdfs: new Set(rejected).add(hash) })
      return true
    },
    clearSession: (sessionID) => {
      const routes = sessions.get(sessionID)
      if (!routes) return
      for (const [key, bounds] of routes) {
        if (bounds.rejectedPdfs?.size) routes.set(key, { rejectedPdfs: bounds.rejectedPdfs })
        else routes.delete(key)
      }
      if (routes.size === 0) sessions.delete(sessionID)
    },
  })
})

export const layer = Layer.effect(Service, make)
export const node = makeGlobalNode({ service: Service, layer, deps: [Bus.node] })

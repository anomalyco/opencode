// A result is the end of one action, such as a shell command: unlike activity it is not replaced by later status,
// and unlike an outcome it never withdraws a request that still waits on the user.
export type AnnouncementPriority = "activity" | "action" | "result" | "outcome"

export type Announcement = {
  readonly id: string
  readonly text: string
  readonly priority: AnnouncementPriority
  readonly group?: string
  readonly cancelOnOutcome?: boolean
}

type SeenAnnouncement = Pick<Announcement, "id" | "group" | "priority">

type PendingPublication = {
  readonly attempt: number
  readonly announcement: Announcement
}

type Ready = {
  readonly status: "ready"
  readonly seq: number
  readonly lastAt?: number
  readonly seen: readonly SeenAnnouncement[]
  readonly pending?: PendingPublication
}

type Waiting = {
  readonly status: "waiting"
  readonly seq: number
  readonly attempt: number
  readonly lastAt: number
  readonly queue: readonly Announcement[]
  readonly seen: readonly SeenAnnouncement[]
  readonly pending?: PendingPublication
}

export type AnnouncementState = Ready | Waiting | { readonly status: "disposed" }

export type AnnouncementEvent =
  | { readonly type: "announce"; readonly announcement: Announcement; readonly now: number }
  | { readonly type: "discardGroup"; readonly group: string; readonly priority: AnnouncementPriority }
  | { readonly type: "cancel"; readonly id: string }
  | { readonly type: "cancelGroup"; readonly group: string }
  | { readonly type: "cancelPrefix"; readonly prefix: string }
  | { readonly type: "cancelAll" }
  | { readonly type: "cooldown.elapsed"; readonly attempt: number; readonly now: number }
  | { readonly type: "publish.elapsed"; readonly attempt: number }
  | { readonly type: "dispose" }

export type AnnouncementEffect =
  | { readonly type: "publish"; readonly attempt: number; readonly announcement: Announcement }
  | { readonly type: "publish.cancel"; readonly attempt: number }
  | { readonly type: "publish.commit"; readonly announcement: Announcement }
  | { readonly type: "timer.start"; readonly attempt: number; readonly delay: number }
  | { readonly type: "timer.clear" }

export type AnnouncementTransition = {
  readonly state: AnnouncementState
  readonly effects: readonly AnnouncementEffect[]
  readonly accepted?: boolean
}

const ANNOUNCEMENT_INTERVAL = 500

export const INITIAL_ANNOUNCEMENT_STATE: AnnouncementState = { status: "ready", seq: 0, seen: [] }

const MAX_SEEN = 500

export function transitionAnnouncement(state: AnnouncementState, event: AnnouncementEvent): AnnouncementTransition {
  if (state.status === "disposed") return unchanged(state)

  if (event.type === "dispose")
    return {
      state: { status: "disposed" },
      effects: [
        { type: "timer.clear" },
        ...(state.pending ? [{ type: "publish.cancel", attempt: state.pending.attempt } as const] : []),
      ],
    }

  if (event.type === "announce") {
    if (state.seen.some((item) => item.id === event.announcement.id)) return { ...unchanged(state), accepted: false }

    const seen = [
      ...state.seen,
      { id: event.announcement.id, group: event.announcement.group, priority: event.announcement.priority },
    ].slice(-MAX_SEEN)

    if (state.status === "ready") {
      if (state.lastAt === undefined || event.now - state.lastAt >= ANNOUNCEMENT_INTERVAL) {
        return { ...publish(state, event.announcement, event.now, seen), accepted: true }
      }

      const attempt = state.seq + 1

      return {
        state: {
          status: "waiting",
          seq: attempt,
          attempt,
          lastAt: state.lastAt,
          queue: [event.announcement],
          seen,
          pending: state.pending,
        },
        effects: [
          { type: "timer.start", attempt, delay: Math.max(0, state.lastAt + ANNOUNCEMENT_INTERVAL - event.now) },
        ],
        accepted: true,
      }
    }

    const queue = enqueue(state.queue, event.announcement)

    if (queue === state.queue) return { ...unchanged(state), accepted: false }

    return {
      state: { ...state, queue, seen },
      effects: [],
      accepted: true,
    }
  }

  // A discarded announcement keeps its ID, so a replayed event cannot speak it again; a cancelled one may be announced anew.
  if (event.type === "discardGroup")
    return remove(state, (item) => item.group === event.group && item.priority === event.priority, { forget: false })

  if (event.type === "cancel") return remove(state, (item) => item.id === event.id, { forget: true })

  if (event.type === "cancelGroup") return remove(state, (item) => item.group === event.group, { forget: true })

  if (event.type === "cancelPrefix")
    return remove(state, (item) => item.group?.startsWith(event.prefix) ?? false, { forget: true })

  if (event.type === "cancelAll") return remove(state, () => true, { forget: false })

  if (event.type === "publish.elapsed") {
    if (state.pending?.attempt !== event.attempt) return unchanged(state)

    return {
      state: { ...state, pending: undefined },
      effects: [{ type: "publish.commit", announcement: state.pending.announcement }],
    }
  }

  if (state.status !== "waiting" || state.attempt !== event.attempt) return unchanged(state)

  const [next, ...queue] = state.queue

  if (!next)
    return {
      state: { status: "ready", seq: state.seq, lastAt: state.lastAt, seen: state.seen, pending: state.pending },
      effects: [],
    }

  if (queue.length === 0) return publish(state, next, event.now, state.seen)

  const publishAttempt = state.seq + 1
  const timerAttempt = publishAttempt + 1

  return {
    state: {
      ...state,
      seq: timerAttempt,
      attempt: timerAttempt,
      lastAt: event.now,
      queue,
      pending: { attempt: publishAttempt, announcement: next },
    },
    effects: [
      { type: "publish", attempt: publishAttempt, announcement: next },
      { type: "timer.start", attempt: timerAttempt, delay: ANNOUNCEMENT_INTERVAL },
    ],
  }
}

// Starts publishing at once, leaving nothing queued.
function publish(
  state: Ready | Waiting,
  announcement: Announcement,
  now: number,
  seen: readonly SeenAnnouncement[],
): AnnouncementTransition {
  const attempt = state.seq + 1

  return {
    state: { status: "ready", seq: attempt, lastAt: now, seen, pending: { attempt, announcement } },
    effects: [{ type: "publish", attempt, announcement }],
  }
}

function enqueue(queue: readonly Announcement[], next: Announcement) {
  if (next.priority === "activity" && queue.some((item) => item.priority !== "activity")) return queue

  if (
    next.priority === "result" &&
    queue.some((item) => item.priority === "result" && item.group === next.group && item.text === next.text)
  )
    return queue

  const filtered = queue.filter((item) => {
    if (next.priority !== "activity" && item.priority === "activity") return false

    if (next.priority === "outcome" && item.group === next.group && item.priority === "action" && item.cancelOnOutcome)
      return false

    if (next.priority !== "activity" || item.group !== next.group) return true

    return item.priority !== "activity"
  })

  return [...filtered, next].toSorted((a, b) => rank(b.priority) - rank(a.priority))
}

function rank(value: AnnouncementPriority) {
  if (value === "outcome") return 3

  if (value === "action") return 2

  if (value === "result") return 1

  return 0
}

function remove(
  state: Ready | Waiting,
  matches: (item: SeenAnnouncement) => boolean,
  options: { forget: boolean },
): AnnouncementTransition {
  const seen = options.forget ? state.seen.filter((item) => !matches(item)) : state.seen
  const pending = state.pending && matches(state.pending.announcement) ? undefined : state.pending
  const effects = state.pending && !pending ? [{ type: "publish.cancel", attempt: state.pending.attempt } as const] : []
  const queue = state.status === "waiting" ? state.queue.filter((item) => !matches(item)) : undefined
  const queueChanged = state.status === "waiting" && queue?.length !== state.queue.length

  if (seen.length === state.seen.length && !queueChanged && pending === state.pending) return unchanged(state)

  return {
    state: state.status === "waiting" ? { ...state, seen, queue: queue ?? [], pending } : { ...state, seen, pending },
    effects,
  }
}

function unchanged(state: AnnouncementState): AnnouncementTransition {
  return { state, effects: [] }
}

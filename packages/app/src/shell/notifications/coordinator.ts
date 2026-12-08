import { createSignal, onCleanup, untrack } from "solid-js"
import { Predicate } from "effect"
import { INITIAL_FOCUS_LOCK_STATE, transitionFocusLock, type FocusLockEvent } from "./focus-lock-machine"
import {
  INITIAL_ANNOUNCEMENT_STATE,
  transitionAnnouncement,
  type Announcement,
  type AnnouncementEvent,
} from "./announcement-machine"

const FOCUS_LOCK = "opencode:notification-focus"

const DELIVERY_LOCK = "opencode:notification-delivery"

const MAX_CLAIMED = 500

export function createNotificationCoordinator() {
  const locks = typeof navigator === "undefined" ? undefined : navigator.locks

  const claimed = new Set<string>()
  const [announcement, setAnnouncement] = createSignal("")
  let announcementState = INITIAL_ANNOUNCEMENT_STATE
  let announcementTimer: ReturnType<typeof setTimeout> | undefined
  const announcementFrames = new Map<number, number>()

  const dispatchAnnouncement = (event: AnnouncementEvent) => {
    const result = transitionAnnouncement(announcementState, event)
    announcementState = result.state

    result.effects.forEach((effect) => {
      if (effect.type === "timer.clear") {
        clearTimeout(announcementTimer)
        announcementTimer = undefined

        return
      }

      if (effect.type === "timer.start") {
        clearTimeout(announcementTimer)
        announcementTimer = setTimeout(() => {
          announcementTimer = undefined
          dispatchAnnouncement({ type: "cooldown.elapsed", attempt: effect.attempt, now: Date.now() })
        }, effect.delay)

        return
      }

      if (effect.type === "publish.cancel") {
        const frame = announcementFrames.get(effect.attempt)

        if (frame !== undefined) cancelAnimationFrame(frame)
        announcementFrames.delete(effect.attempt)
        setAnnouncement("")

        return
      }

      if (effect.type === "publish.commit") {
        setAnnouncement(effect.announcement.text)

        return
      }

      if (effect.type !== "publish") return effect satisfies never

      announcementFrames.forEach((frame) => cancelAnimationFrame(frame))
      announcementFrames.clear()
      setAnnouncement("")

      if (typeof requestAnimationFrame === "undefined") {
        queueMicrotask(() => dispatchAnnouncement({ type: "publish.elapsed", attempt: effect.attempt }))

        return
      }

      announcementFrames.set(
        effect.attempt,
        requestAnimationFrame(() => {
          announcementFrames.delete(effect.attempt)
          announcementFrames.set(
            effect.attempt,
            requestAnimationFrame(() => {
              announcementFrames.delete(effect.attempt)
              dispatchAnnouncement({ type: "publish.elapsed", attempt: effect.attempt })
            }),
          )
        }),
      )
    })

    return result.accepted ?? true
  }

  onCleanup(() => {
    dispatchAnnouncement({ type: "dispose" })
  })

  // Only the focused window speaks. Status missed while away is dropped rather than replayed on return.
  const announce = (input: Announcement) => {
    if (typeof document === "undefined" || document.hidden || !document.hasFocus()) return false

    return dispatchAnnouncement({ type: "announce", announcement: input, now: Date.now() })
  }

  if (typeof window !== "undefined" && typeof document !== "undefined") {
    const discardUnfocusedAnnouncements = () => {
      if (!document.hidden && document.hasFocus()) return
      dispatchAnnouncement({ type: "cancelAll" })
    }

    window.addEventListener("blur", discardUnfocusedAnnouncements)
    document.addEventListener("visibilitychange", discardUnfocusedAnnouncements)
    onCleanup(() => {
      window.removeEventListener("blur", discardUnfocusedAnnouncements)
      document.removeEventListener("visibilitychange", discardUnfocusedAnnouncements)
    })
  }

  if (typeof window !== "undefined" && locks) {
    let focusState = INITIAL_FOCUS_LOCK_STATE
    const releases = new Map<number, VoidFunction>()

    const dispatch = (event: FocusLockEvent) => {
      const next = transitionFocusLock(focusState, event)
      focusState = next.state
      next.effects.forEach((effect) => {
        const attempt = effect.attempt

        if (effect.type === "lock.release") {
          releases.get(attempt)?.()
          releases.delete(attempt)

          return
        }

        // A shared hold: every focused window keeps it, and an alert's exclusive request fails while any one does.
        locks
          .request(
            FOCUS_LOCK,
            { mode: "shared" },
            () =>
              new Promise<void>((resolve) => {
                releases.set(attempt, resolve)
                dispatch({ type: "lock.acquired", attempt })
              }),
          )
          .catch(() => {
            releases.delete(attempt)
            dispatch({ type: "lock.failed", attempt })
          })
      })
    }

    const syncFocus = () => dispatch({ type: "focus.changed", focused: document.hasFocus() })

    window.addEventListener("focus", syncFocus)
    window.addEventListener("blur", syncFocus)
    document.addEventListener("visibilitychange", syncFocus)
    syncFocus()
    onCleanup(() => {
      window.removeEventListener("focus", syncFocus)
      window.removeEventListener("blur", syncFocus)
      document.removeEventListener("visibilitychange", syncFocus)
      dispatch({ type: "disposed" })
    })
  }

  const once = async <T>(kind: "sound" | "system", eventID: string, run: () => Promise<T> | void) => {
    const key = `${kind}:${eventID}`

    const execute = async () => {
      if (!claim(kind, key, claimed)) return
      await run()
    }

    if (!locks) return execute()
    await locks.request(`opencode:notification:${key}`, execute)
  }

  return {
    announcement,
    announce,
    cancelAnnouncement(id: string) {
      dispatchAnnouncement({ type: "cancel", id })
    },
    discardGroupAnnouncements(group: string, priority: Announcement["priority"]) {
      dispatchAnnouncement({ type: "discardGroup", group, priority })
    },
    cancelGroupAnnouncements(group: string) {
      dispatchAnnouncement({ type: "cancelGroup", group })
    },
    cancelPrefixAnnouncements(prefix: string) {
      dispatchAnnouncement({ type: "cancelPrefix", prefix })
    },
    tip(show: () => () => void) {
      const lifetime = new AbortController()

      const closed = new Promise<void>((resolve) =>
        lifetime.signal.addEventListener("abort", () => resolve(), { once: true }),
      )

      let hide: VoidFunction | undefined

      const open = () => {
        if (hide || lifetime.signal.aborted || !document.hasFocus() || document.hidden) return
        hide = untrack(show)

        return closed
      }

      const focus = () => {
        if (!locks) return void open()
        void locks
          .request("opencode:tip", { ifAvailable: true }, (lock) => (lock ? open() : undefined))
          .catch(() => undefined)
      }

      // Plain HTTP has no Web Locks. Only its focused window keeps a toast mounted.
      const blur = () => {
        if (locks) return
        hide?.()
        hide = undefined
      }

      window.addEventListener("focus", focus, { signal: lifetime.signal })
      window.addEventListener("blur", blur, { signal: lifetime.signal })
      onCleanup(() => {
        lifetime.abort()
        hide?.()
      })
      focus()
    },
    sound<T>(eventID: string, run: () => Promise<T> | void) {
      return once("sound", eventID, run)
    },
    system<T>(eventID: string, run: () => Promise<T> | void) {
      return once("system", eventID, async () => {
        if (typeof document !== "undefined" && document.hasFocus()) return

        if (!locks) return run()
        // Another alert holding the focus lock must not look like a focused app window.
        await locks.request(DELIVERY_LOCK, () =>
          locks.request(FOCUS_LOCK, { mode: "exclusive", ifAvailable: true }, async (lock) => {
            if (!lock) return
            await run()
          }),
        )
      })
    },
  }
}

function claim(kind: "sound" | "system", eventID: string, claimed: Set<string>) {
  if (claimed.has(eventID)) return false

  if (typeof localStorage !== "undefined") {
    try {
      const storageKey = `opencode:notification-${kind}`
      const value: unknown = JSON.parse(localStorage.getItem(storageKey) ?? "[]")
      const events = Array.isArray(value) ? value.filter(Predicate.isString) : []

      if (events.includes(eventID)) {
        claimed.add(eventID)

        return false
      }

      localStorage.setItem(storageKey, JSON.stringify([...events, eventID].slice(-MAX_CLAIMED)))
    } catch {
      // The in-memory claim still prevents duplicates in this renderer when storage is unavailable.
    }
  }

  claimed.add(eventID)

  return true
}

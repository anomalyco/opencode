import { createSignal, onCleanup } from "solid-js"

const MINUTE = 60_000

const HOUR = 60 * MINUTE

const DAY = 24 * HOUR

const WEEK = 7 * DAY

const MONTH = 30 * DAY

const YEAR = 365 * DAY

export function relativeTime(created: number, now: number) {
  const elapsed = Math.max(0, now - created)

  if (elapsed < MINUTE) return { unit: "now" } as const

  if (elapsed < HOUR) return { unit: "minute", count: Math.floor(elapsed / MINUTE) } as const

  if (elapsed < DAY) return { unit: "hour", count: Math.floor(elapsed / HOUR) } as const

  if (elapsed < WEEK) return { unit: "day", count: Math.floor(elapsed / DAY) } as const

  return { unit: "date" } as const
}

export function relativeAge(created: number, now: number) {
  const elapsed = Math.max(0, now - created)

  if (elapsed < MINUTE) return { unit: "now" } as const

  if (elapsed < HOUR) return { unit: "minute", count: Math.floor(elapsed / MINUTE) } as const

  if (elapsed < DAY) return { unit: "hour", count: Math.floor(elapsed / HOUR) } as const

  if (elapsed < WEEK) return { unit: "day", count: Math.floor(elapsed / DAY) } as const

  if (elapsed < MONTH) return { unit: "week", count: Math.floor(elapsed / WEEK) } as const

  if (elapsed < YEAR) return { unit: "month", count: Math.min(11, Math.floor(elapsed / MONTH)) } as const

  return { unit: "year", count: Math.floor(elapsed / YEAR) } as const
}

const [now, setNow] = createSignal(Date.now())

let subscribers = 0

let timer: ReturnType<typeof setInterval> | undefined

// One shared clock for every relative timestamp on screen; it only ticks while one is mounted.
export function useNow() {
  subscribers++
  setNow(Date.now())

  if (subscribers === 1) {
    timer = setInterval(() => setNow(Date.now()), 30_000)
  }

  onCleanup(() => {
    subscribers--

    if (subscribers === 0) clearInterval(timer)
  })

  return now
}

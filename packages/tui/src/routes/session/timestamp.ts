import { Locale } from "../../util/locale"

type ExecutionTime = { created: number; ran?: number; completed?: number }

export function executionTimestamp(time: ExecutionTime | undefined, now?: number) {
  if (!time) return
  const start = time.ran ?? time.created
  const end = time.completed
  if (end === undefined) return Locale.clock(start, now)
  return `${Locale.clock(start, now)} → ${Locale.clock(end, now)}`
}

export function rangeTimestamp(times: readonly ExecutionTime[], now?: number) {
  const starts = times.map((time) => time.ran ?? time.created)
  if (starts.length === 0) return
  if (times.some((time) => time.completed === undefined)) return Locale.clock(Math.min(...starts), now)
  return executionTimestamp(
    {
      created: Math.min(...starts),
      completed: Math.max(...times.map((time) => time.completed ?? time.created)),
    },
    now,
  )
}

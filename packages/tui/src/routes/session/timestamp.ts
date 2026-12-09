import { Locale } from "../../util/locale"

type ExecutionTime = { created: number; ran?: number; completed?: number }

export function executionTimestamp(time: ExecutionTime | undefined) {
  if (!time) return
  const start = time.ran ?? time.created
  const end = time.completed
  if (end === undefined) return Locale.clock(start)
  return `${Locale.clock(start)} → ${Locale.clock(end)}`
}

export function rangeTimestamp(times: readonly ExecutionTime[]) {
  const starts = times.map((time) => time.ran ?? time.created)
  if (starts.length === 0) return
  if (times.some((time) => time.completed === undefined)) return Locale.clock(Math.min(...starts))
  return executionTimestamp({
    created: Math.min(...starts),
    completed: Math.max(...times.map((time) => time.completed ?? time.created)),
  })
}

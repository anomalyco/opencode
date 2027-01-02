import { Locale } from "../../util/locale"
import { stringWidth } from "../../util/string-width"

export type ExecutionTime = { created: number; ran?: number; completed?: number }

export function executionTimestamp(time: ExecutionTime, width = Infinity, now = Date.now()) {
  if (width <= 0) return
  const start = time.ran ?? time.created
  const end = time.completed
  const first = Locale.time(start)
  const last = end === undefined ? first : Locale.time(end)
  const date = Locale.date(start, now)
  // Dropping dates across midnight could make the range look backwards.
  if (end !== undefined && date !== Locale.date(end, now)) {
    const range = `${Locale.clock(start, now)} → ${Locale.clock(end, now)}`
    return stringWidth(range) <= width ? range : undefined
  }
  const clock = first === last ? first : `${first} → ${last}`
  if (stringWidth(clock) > width) return
  if (!date) return clock
  const full = `${clock} · ${date}`
  return stringWidth(full) <= width ? full : clock
}

export function executionRange(times: readonly ExecutionTime[]): ExecutionTime | undefined {
  if (!times.length) return
  let created = Infinity
  let completed: number | undefined = -Infinity
  for (const time of times) {
    created = Math.min(created, time.ran ?? time.created)
    completed = completed === undefined || time.completed === undefined ? undefined : Math.max(completed, time.completed)
  }
  return { created, completed }
}

export function footerLabel(input: {
  width: number
  agent: string
  model: string
  duration?: number
  tps?: number
  interrupted: boolean
  timestamp?: number
}) {
  const duration = input.duration ? ` · ${Locale.duration(input.duration)}` : ""
  const tps = input.tps ? ` · ${input.tps.toFixed(1)} tok/s` : ""
  const status = input.interrupted ? " · interrupted" : ""
  const model = input.model ? ` · ${input.model}` : ""
  if (input.timestamp === undefined) return model + duration + tps + status

  const available = input.width - stringWidth(input.agent + duration + status)
  // Leave at least eight cells for the model after the separator.
  const name = available < 3 + 8 ? "" : Locale.truncateWidth(model, available)
  const remaining = available - stringWidth(name + tps)
  if (remaining < 0) return name + duration + status
  const clock = executionTimestamp({ created: input.timestamp }, remaining - 3)
  return name + duration + tps + (clock ? ` · ${clock}` : "") + status
}

export * as AutomationTime from "./time.js"

import { DateTime, Option, Result } from "effect"
import { Automation } from "@opencode/schema/automation"
import type { Model } from "@opencode/schema/model"

const MINUTE = 60_000
const RELATIVE = /^in\s+(.+)$/i
const ISO_TIME = /^(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(Z|([+-])(\d{2}):?(\d{2}))?$/i

export const MODEL_REF = /^[^/#]+\/[^#]+(?:#[^#]+)?$/u

export const formatModel = (ref: Model.Ref) =>
  ref.variant === undefined ? `${ref.providerID}/${ref.id}` : `${ref.providerID}/${ref.id}#${ref.variant}`

export const invalid = (raw: string) =>
  `Invalid time: ${raw}. Use "in 10 minutes", an ISO 8601 timestamp with offset (2026-10-27T14:00:00Z), or a wall-clock time (2026-10-27T09:00).`

/**
 * Normalizes a duration string to a positive safe integer of milliseconds for the `PositiveInt` contract.
 * Fractional durations round up; non-positive, NaN, infinite, or overflowing values return `undefined`.
 */
export const millis = (value: string): number | undefined => {
  const ms = Option.getOrUndefined(Automation.durationMillis(value))
  if (ms === undefined || !Number.isFinite(ms) || ms <= 0) return undefined
  const rounded = Math.ceil(ms)
  return Number.isSafeInteger(rounded) ? rounded : undefined
}

/** Parses a positive finite duration string (e.g. "1 hour", "90 seconds") into whole milliseconds. */
export const parseDuration = (value: string): Result.Result<number, string> => {
  const raw = Option.getOrUndefined(Automation.durationMillis(value))
  if (raw === undefined) return Result.fail(`Invalid duration: ${value}`)
  if (raw <= 0) return Result.fail(`Duration must be positive: ${value}`)
  if (!Number.isFinite(raw)) return Result.fail(`Invalid duration: ${value}`)
  const rounded = Math.ceil(raw)
  return Number.isSafeInteger(rounded) ? Result.succeed(rounded) : Result.fail(`Invalid duration: ${value}`)
}

/** Parses a positive timeout duration string; `"Infinity"` means no limit (`undefined`). */
export const parseTimeout = (value: string): Result.Result<number | undefined, string> => {
  const raw = Option.getOrUndefined(Automation.durationMillis(value))
  if (raw === undefined || raw <= 0 || Number.isNaN(raw))
    return Result.fail(`Invalid timeout: ${value}. Use a positive duration like "10 minutes", or omit for no limit.`)
  if (!Number.isFinite(raw)) return Result.succeed(undefined)
  const rounded = Math.ceil(raw)
  return Number.isSafeInteger(rounded)
    ? Result.succeed(rounded)
    : Result.fail(`Invalid timeout: ${value}. Use a positive duration like "10 minutes", or omit for no limit.`)
}

/** Resolves an optional IANA time zone name, defaulting to the server's local zone. */
export const zone = (tz: string | undefined): Result.Result<DateTime.TimeZone, string> => {
  if (tz === undefined) return Result.succeed(DateTime.zoneMakeLocal())
  return Option.match(DateTime.zoneMakeNamed(tz), {
    onNone: () => Result.fail(`Unknown time zone: ${tz}`),
    onSome: Result.succeed,
  })
}

/** Parses "in 10 minutes", an ISO 8601 instant with an offset, or an ISO 8601 wall-clock time in `tz`. */
export const parse = (raw: string, tz: DateTime.TimeZone, now: number): Option.Option<number> => {
  const input = raw.trim()
  const relative = RELATIVE.exec(input)
  if (relative) {
    return Option.flatMap(Automation.durationMillis(relative[1]), (delay) =>
      delay > 0 ? Option.map(DateTime.make(now + delay), DateTime.toEpochMillis) : Option.none(),
    )
  }
  const match = ISO_TIME.exec(input)
  if (!match) return Option.none()
  const year = Number(match[1])
  const month = Number(match[2])
  const day = Number(match[3])
  const hour = Number(match[4])
  const minute = Number(match[5])
  const second = match[6] === undefined ? 0 : Number(match[6])
  const millisecond = match[7] === undefined ? 0 : Number(match[7].slice(0, 3).padEnd(3, "0"))
  // Build from UTC parts and check them back so parsing never depends on host TZ,
  // engine-specific Date string rules, or silent calendar rollover (such as Feb 30).
  const utc = DateTime.make({ year, month, day, hour, minute, second, millisecond })
  if (Option.isNone(utc)) return Option.none()
  const parts = DateTime.toPartsUtc(utc.value)
  if (
    parts.year !== year ||
    parts.month !== month ||
    parts.day !== day ||
    parts.hour !== hour ||
    parts.minute !== minute ||
    parts.second !== second
  ) {
    return Option.none()
  }
  if (match[8] === undefined) {
    return Option.map(
      DateTime.makeZoned(utc.value, { timeZone: tz, adjustForTimeZone: true }),
      DateTime.toEpochMillis,
    )
  }
  if (match[9] === undefined) return Option.some(DateTime.toEpochMillis(utc.value))
  const offsetHour = Number(match[10])
  const offsetMinute = Number(match[11])
  if (offsetHour > 23 || offsetMinute > 59) return Option.none()
  const offset = (match[9] === "+" ? 1 : -1) * (offsetHour * 60 + offsetMinute) * MINUTE
  return Option.map(
    DateTime.makeZoned(utc.value, { timeZone: offset, adjustForTimeZone: true }),
    DateTime.toEpochMillis,
  )
}

export * as AutomationStable from "./stable.js"

import { DateTime, Option, Result } from "effect"
import { Automation } from "@opencode/schema/automation"
import type { AutomationLegacy } from "@opencode/schema/automation-legacy"
import { Model } from "@opencode/schema/model"
import { AbsolutePath } from "@opencode/schema/schema"
import { AutomationLifecycle } from "./lifecycle.js"

type Record = AutomationLifecycle.Record
type ParseAt = (raw: string, record: Record) => Option.Option<number>
export type UpdateError = { readonly kind: "conflict" | "invalid"; readonly reason: string }

const MODEL_REF = /^[^/#]+\/[^#]+(?:#[^#]+)?$/u
const time = (ms: number | undefined) => (ms === undefined ? undefined : DateTime.makeUnsafe(ms))
const clearable = <A, B>(value: A | null | undefined, map: (value: A) => B): B | false | undefined =>
  value === undefined ? undefined : value === null ? false : map(value)

/**
 * Normalizes a stored legacy duration to a positive safe integer of milliseconds for the stable `PositiveInt` wire
 * contract. Fractional durations round up; non-positive, NaN, infinite, or overflowing values return `undefined`.
 */
export const millis = (value: string): number | undefined => {
  const ms = Option.getOrUndefined(Automation.durationMillis(value))
  if (ms === undefined || !Number.isFinite(ms) || ms <= 0) return undefined
  const rounded = Math.ceil(ms)
  return Number.isSafeInteger(rounded) ? rounded : undefined
}

const formatDuration = (ms: number) =>
  ms % 1000 === 0 ? `${ms / 1000} ${ms === 1000 ? "second" : "seconds"}` : `${ms} millis`

const toLegacyTrigger = (trigger: Automation.TimerTrigger): AutomationLegacy.Trigger => {
  switch (trigger.type) {
    case "at":
      return { type: "at", at: DateTime.formatIso(trigger.at) }
    case "every":
      return { type: "every", every: formatDuration(trigger.every) }
    case "cron":
      return { type: "cron", cron: trigger.cron, tz: trigger.tz }
  }
}

const toLegacyTarget = (target: Automation.Target): Result.Result<AutomationLegacy.Target, string> => {
  if (target.type === "session") return Result.succeed({ session: target.sessionID })
  if (target.model === undefined) return Result.succeed({ subagent: target.agent })
  const model =
    target.model.variant === undefined
      ? `${target.model.providerID}/${target.model.id}`
      : `${target.model.providerID}/${target.model.id}#${target.model.variant}`
  return MODEL_REF.test(model)
    ? Result.succeed({ subagent: target.agent, model })
    : Result.fail(`Invalid model reference: ${model}`)
}

/** Compares a stable timer trigger to the stored row by meaning so echoing back a stored trigger stays a no-op. */
const sameTrigger = (next: Automation.TimerTrigger, record: Record, parseAt: ParseAt): boolean => {
  if (record.schedule._tag !== "Timer") return false
  const prev = record.schedule.trigger
  switch (next.type) {
    case "at":
      return prev.type === "at" && Option.getOrUndefined(parseAt(prev.at, record)) === DateTime.toEpochMillis(next.at)
    case "every":
      return prev.type === "every" && millis(prev.every) === next.every
    case "cron":
      return prev.type === "cron" && prev.cron === next.cron && (prev.tz ?? record.tz) === next.tz
  }
}

export const toCreate = (input: Automation.CreateInput): Result.Result<AutomationLegacy.CreateInput, string> => {
  const base = {
    sessionID: input.sessionID,
    name: input.name,
    trigger: toLegacyTrigger(input.trigger),
    expires: input.expires === undefined ? undefined : DateTime.formatIso(input.expires),
  }
  const action = input.action
  if (action.type === "prompt") {
    if (action.to === undefined) return Result.succeed({ ...base, action: { type: "prompt", prompt: action.prompt } })
    return Result.map(toLegacyTarget(action.to), (to) => ({
      ...base,
      action: { type: "prompt", prompt: action.prompt, to },
    }))
  }
  const timeout = action.timeout === undefined ? undefined : formatDuration(action.timeout)
  if (action.type === "shell") return Result.succeed({ ...base, action: { type: "shell", command: action.command }, timeout })
  return Result.succeed({
    ...base,
    action: { type: "code", code: action.code, args: action.args },
    timeout,
    state: action.state,
  })
}

export const toUpdate = (
  record: Record,
  input: Automation.Update,
  parseAt: ParseAt,
): Result.Result<AutomationLegacy.Update, UpdateError> => {
  const patch = input.action
  const prev = record.action
  if (patch !== undefined && patch.type !== prev.type)
    return Result.fail({
      kind: "conflict",
      reason: `Cannot change automation action from ${prev.type} to ${patch.type}; remove and recreate it instead`,
    })
  if (record.schedule._tag === "Watch" && input.trigger !== undefined)
    return Result.fail({
      kind: "invalid",
      reason: "Create or update an event automation from a tool call in a local session",
    })
  const base = {
    name: input.name,
    trigger:
      input.trigger === undefined || sameTrigger(input.trigger, record, parseAt)
        ? undefined
        : toLegacyTrigger(input.trigger),
    expires: clearable(input.expires, DateTime.formatIso),
  }
  if (patch === undefined) return Result.succeed(base)
  if (patch.type === "prompt" && prev.type === "prompt") {
    if (patch.prompt === undefined && patch.to === undefined) return Result.succeed(base)
    const to = patch.to === undefined ? Result.succeed(prev.to) : toLegacyTarget(patch.to)
    return to.pipe(
      Result.mapError((reason): UpdateError => ({ kind: "invalid", reason })),
      Result.map((to) => ({ ...base, action: { type: "prompt", prompt: patch.prompt ?? prev.prompt, to } })),
    )
  }
  if (patch.type === "code" && prev.type === "code") {
    const changed = patch.code !== undefined || patch.args !== undefined
    const args = patch.args === undefined ? prev.args : (patch.args ?? undefined)
    return Result.succeed({
      ...base,
      action: changed ? { type: "code", code: patch.code ?? prev.code, args } : undefined,
      timeout: clearable(patch.timeout, formatDuration),
      state: patch.state,
    })
  }
  if (patch.type === "shell")
    return Result.succeed({
      ...base,
      action: patch.command === undefined ? undefined : { type: "shell", command: patch.command },
      timeout: clearable(patch.timeout, formatDuration),
    })
  return Result.succeed(base)
}

const fromSchedule = (record: Record, parseAt: ParseAt): Result.Result<Automation.Schedule, string> => {
  const reason: Automation.DoneReason = record.history.lastOutcome === "expired" ? "expired" : "finished"
  const schedule = record.schedule
  if (schedule._tag === "Watch") {
    const state: Automation.WatchState =
      schedule.lifecycle._tag === "Active"
        ? { type: "active" }
        : schedule.lifecycle._tag === "Paused"
          ? { type: "paused" }
          : { type: "done", reason }
    return Result.succeed({ type: "watch", trigger: schedule.trigger, state })
  }
  const state: Automation.TimerState =
    schedule.lifecycle._tag === "Active"
      ? { type: "active", nextDue: DateTime.makeUnsafe(schedule.lifecycle.nextDue) }
      : schedule.lifecycle._tag === "Paused"
        ? { type: "paused", nextDue: DateTime.makeUnsafe(schedule.lifecycle.nextDue) }
        : { type: "done", reason }
  return Result.map(fromTimerTrigger(schedule.trigger, record, parseAt), (trigger) => ({
    type: "timer",
    trigger,
    state,
  }))
}

const fromTimerTrigger = (
  trigger: AutomationLifecycle.TimerTrigger,
  record: Record,
  parseAt: ParseAt,
): Result.Result<Automation.TimerTrigger, string> => {
  switch (trigger.type) {
    case "at": {
      const ms = Option.getOrElse(
        parseAt(trigger.at, record),
        () => AutomationLifecycle.nextDue(record.schedule) ?? record.created,
      )
      return Result.succeed({ type: "at", at: DateTime.makeUnsafe(ms) })
    }
    case "every": {
      const every = millis(trigger.every)
      return every === undefined
        ? Result.fail(`Invalid interval: ${trigger.every}`)
        : Result.succeed({ type: "every", every })
    }
    case "cron":
      return Result.succeed({ type: "cron", cron: trigger.cron, tz: trigger.tz ?? record.tz })
  }
}

const fromAction = (record: Record): Automation.Action => {
  const action = record.action
  // Non-finite legacy timeouts (such as "Infinity") mean no limit and are omitted on the stable contract.
  const timeout = record.timeout === undefined ? undefined : millis(record.timeout)
  switch (action.type) {
    case "prompt":
      return {
        type: "prompt",
        prompt: action.prompt,
        to:
          action.to.session !== undefined
            ? { type: "session", sessionID: action.to.session }
            : {
                type: "subagent",
                agent: action.to.subagent,
                model: action.to.model === undefined ? undefined : Model.Ref.parse(action.to.model),
              },
      }
    case "code":
      return { type: "code", code: action.code, args: action.args, state: record.state, timeout }
    case "shell":
      return { type: "shell", command: action.command, timeout }
  }
}

const fromLast = (history: AutomationLifecycle.History): Automation.LastResult | undefined => {
  const type = history.lastOutcome
  if (type === undefined) return undefined
  if (type === "fired" || type === "late")
    return {
      type,
      at: time(history.lastOutcomeAt ?? history.lastRunAt),
      output: history.lastOutput,
      sessionID: history.lastDeliverySessionID,
    }
  // Do not fabricate `at` from `time_updated` for pre-migration rows without `last_outcome_at`.
  const at = time(history.lastOutcomeAt)
  return type === "skipped" || type === "failed" ? { type, at, output: history.lastOutput } : { type, at }
}

export const fromRecord = (record: Record, running: boolean, parseAt: ParseAt): Result.Result<Automation.Info, string> =>
  Result.map(fromSchedule(record, parseAt), (schedule) => ({
    id: record.id,
    name: record.name,
    projectID: record.projectID,
    sessionID: record.sessionID,
    directory: AbsolutePath.make(record.directory),
    schedule,
    action: fromAction(record),
    running,
    runCount: record.history.runCount,
    last: fromLast(record.history),
    time: {
      created: DateTime.makeUnsafe(record.created),
      updated: DateTime.makeUnsafe(record.updated),
      expires: time(record.expiresAt),
      lastRun: time(record.history.lastRunAt),
    },
  }))

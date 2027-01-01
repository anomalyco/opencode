/**
 * Deprecated edge adapter translating the flat `AutomationLegacy` contract (`/api/experimental/automation` and
 * `ctx.experimental.automation`) onto the first-party `Automation.Service`.
 * @deprecated Removed in the next minor.
 */
export * as AutomationLegacyAdapter from "./automation-legacy.js"

import path from "node:path"
import type { AutomationLegacy } from "@opencode/schema/automation-legacy"
import { Model } from "@opencode/schema/model"
import { AbsolutePath } from "@opencode/schema/schema"
import { Clock, DateTime, Effect, Option, Result, type Schema } from "effect"
import { Automation } from "../automation.js"
import { AutomationTime } from "../automation/time.js"
import { Config } from "../config.js"
import { LocationServiceMap } from "../location-service-map.js"
import type { Project } from "../project.js"
import type { Session } from "../session.js"
import type { SessionSchema } from "../session/schema.js"

const invalid = (reason: string) => new Automation.InvalidError({ reason })
const lift = <A>(result: Result.Result<A, string>) => Effect.fromResult(result).pipe(Effect.mapError(invalid))

const parseTarget = (to: AutomationLegacy.Target): Automation.Target =>
  to.session !== undefined
    ? { type: "session", sessionID: to.session }
    : { type: "subagent", agent: to.subagent, ...(to.model !== undefined && { model: Model.Ref.parse(to.model) }) }

const parseTrigger = (trigger: AutomationLegacy.Trigger, zone: DateTime.TimeZone, now: number) => {
  switch (trigger.type) {
    case "at":
      return Option.match(AutomationTime.parse(trigger.at, zone, now), {
        onNone: () => Effect.fail(invalid(AutomationTime.invalid(trigger.at))),
        onSome: (ms) => Effect.succeed<Automation.Trigger>({ type: "at", at: DateTime.makeUnsafe(ms) }),
      })
    case "every":
      return lift(AutomationTime.parseDuration(trigger.every)).pipe(
        Effect.map((every): Automation.Trigger => ({ type: "every", every })),
      )
    case "cron":
      return Effect.succeed<Automation.Trigger>({
        type: "cron",
        cron: trigger.cron,
        tz: DateTime.zoneToString(zone),
      })
    case "event":
      return Effect.succeed<Automation.Trigger>(trigger)
  }
}

const parseExpires = (raw: string, zone: DateTime.TimeZone, now: number) =>
  Option.match(AutomationTime.parse(raw, zone, now), {
    onNone: () => Effect.fail(invalid(AutomationTime.invalid(raw))),
    onSome: (ms) => Effect.succeed(DateTime.makeUnsafe(ms)),
  })

const configuredZone = (locations: LocationServiceMap.Interface, directory: string | undefined) => {
  if (directory === undefined || !path.isAbsolute(directory) || !locations.configEntries)
    return Effect.succeed<string | undefined>(undefined)
  const ref = LocationServiceMap.canonical({ directory: AbsolutePath.make(directory) })
  return locations.configEntries(ref).pipe(
    Effect.map((entries) => Config.latest(entries, "timezone")),
    Effect.catch(() => Effect.succeed<string | undefined>(undefined)),
  )
}

/** @deprecated Removed in the next minor. */
export const toInfo = (info: Automation.Info): AutomationLegacy.Info => {
  const rawTrigger = info.schedule.trigger
  const trigger: AutomationLegacy.Trigger =
    rawTrigger.type === "at"
      ? { type: "at", at: DateTime.formatIso(rawTrigger.at) }
      : rawTrigger.type === "every"
        ? { type: "every", every: Automation.formatDuration(rawTrigger.every) }
        : rawTrigger
  const rawAction = info.action
  const action: AutomationLegacy.Action =
    rawAction.type === "prompt"
      ? {
          type: "prompt",
          prompt: rawAction.prompt,
          to:
            rawAction.to.type === "session"
              ? { session: rawAction.to.sessionID }
              : {
                  subagent: rawAction.to.agent,
                  ...(rawAction.to.model !== undefined && { model: AutomationTime.formatModel(rawAction.to.model) }),
                },
        }
      : rawAction.type === "code"
        ? { type: "code", code: rawAction.code, args: rawAction.args }
        : { type: "shell", command: rawAction.command }
  const nextDueAt =
    info.schedule.type === "timer" && info.schedule.state.type !== "done" ? info.schedule.state.nextDue : undefined
  const timeout =
    rawAction.type !== "prompt" && rawAction.timeout !== undefined
      ? Automation.formatDuration(rawAction.timeout)
      : undefined
  return {
    id: info.id,
    name: info.name,
    projectID: info.projectID,
    sessionID: info.sessionID,
    directory: info.directory,
    trigger,
    tz: rawTrigger.type === "cron" ? rawTrigger.tz : DateTime.zoneToString(DateTime.zoneMakeLocal()),
    action,
    expires: info.time.expires,
    status: info.schedule.state.type,
    nextDueAt,
    runCount: info.runCount,
    lastRunAt: info.time.lastRun,
    lastOutcome: info.last?.type,
    lastOutput: info.last && "output" in info.last ? info.last.output : undefined,
    timeout,
    ...(info.running && { running: true }),
    state: rawAction.type === "code" ? (rawAction.state ?? undefined) : undefined,
    time: { created: info.time.created, updated: info.time.updated },
  }
}

/** @deprecated Removed in the next minor. */
export const create = Effect.fnUntraced(function* (
  deps: {
    readonly automations: Automation.Interface
    readonly sessions: Session.Interface
    readonly locations: LocationServiceMap.Interface
  },
  input: AutomationLegacy.CreateInput,
) {
  const owner = input.sessionID === undefined ? undefined : yield* deps.sessions.get(input.sessionID)
  const defaultTz = yield* configuredZone(deps.locations, owner?.location.directory ?? input.directory)
  const tz = input.trigger.type === "event" ? defaultTz : (input.trigger.tz ?? defaultTz)
  const zone = yield* lift(AutomationTime.zone(tz))
  const now = yield* Clock.currentTimeMillis
  const trigger = yield* parseTrigger(input.trigger, zone, now)
  const expires = input.expires === undefined ? undefined : yield* parseExpires(input.expires, zone, now)
  if (input.timeout !== undefined && input.action.type === "prompt")
    return yield* invalid("timeout is only allowed for code and shell actions")
  const timeout = input.timeout === undefined ? undefined : yield* lift(AutomationTime.parseTimeout(input.timeout))
  const action: Automation.ActionInput =
    input.action.type === "prompt"
      ? {
          type: "prompt",
          prompt: input.action.prompt,
          ...(input.action.to !== undefined && { to: parseTarget(input.action.to) }),
        }
      : input.action.type === "code"
        ? { type: "code", code: input.action.code, args: input.action.args, state: input.state, timeout }
        : { type: "shell", command: input.action.command, timeout }
  const created = yield* deps.automations.create({
    sessionID: input.sessionID,
    directory: input.directory,
    name: input.name,
    trigger,
    action,
    expires,
  })
  return toInfo(created)
})

/** @deprecated Removed in the next minor. */
export const update = Effect.fnUntraced(function* (
  deps: { readonly automations: Automation.Interface; readonly locations: LocationServiceMap.Interface },
  id: Automation.ID,
  input: AutomationLegacy.Update,
) {
  const current = yield* deps.automations.get(id)
  const defaultTz = yield* configuredZone(deps.locations, current.directory)
  const currentTz = current.schedule.trigger.type === "cron" ? current.schedule.trigger.tz : defaultTz
  const tz = input.trigger === undefined || input.trigger.type === "event" ? currentTz : (input.trigger.tz ?? defaultTz)
  const zone = yield* lift(AutomationTime.zone(tz))
  const now = yield* Clock.currentTimeMillis
  const trigger = input.trigger === undefined ? undefined : yield* parseTrigger(input.trigger, zone, now)
  const expires =
    input.expires === undefined
      ? undefined
      : input.expires === false
        ? null
        : yield* parseExpires(input.expires, zone, now)
  const kind = input.action?.type ?? current.action.type
  if (input.timeout !== undefined && input.timeout !== false && kind === "prompt")
    return yield* invalid("timeout is only allowed for code and shell actions")
  const timeout =
    input.timeout === undefined
      ? undefined
      : input.timeout === false
        ? null
        : ((yield* lift(AutomationTime.parseTimeout(input.timeout))) ?? null)
  const action = buildActionUpdate(current, input.action, timeout, input.state)
  const updated = yield* deps.automations
    .update(id, { name: input.name, trigger, expires, action })
    .pipe(Effect.catchTag("Automation.ConflictError", (error) => Effect.fail(invalid(error.reason))))
  return toInfo(updated)
})

function buildActionUpdate(
  current: Automation.Info,
  next: AutomationLegacy.ActionInput | undefined,
  timeout: number | null | undefined,
  state: Schema.Json | undefined,
): Automation.ActionUpdate | undefined {
  if (next !== undefined) {
    switch (next.type) {
      case "prompt":
        return { type: "prompt", prompt: next.prompt, ...(next.to !== undefined && { to: parseTarget(next.to) }) }
      case "code":
        return { type: "code", code: next.code, args: next.args === undefined ? null : next.args, timeout, state }
      case "shell":
        return { type: "shell", command: next.command, timeout }
    }
  }
  if (current.action.type === "code" && (timeout !== undefined || state !== undefined))
    return { type: "code", timeout, state }
  if (current.action.type === "shell" && timeout !== undefined) return { type: "shell", timeout }
  return undefined
}

/** @deprecated Removed in the next minor. */
export const list = Effect.fnUntraced(function* (
  deps: {
    readonly automations: Automation.Interface
    readonly projects?: Project.Interface
    readonly locations: LocationServiceMap.Interface
  },
  input?: { readonly sessionID?: SessionSchema.ID; readonly directory?: string },
) {
  const directory = input?.directory
  if (directory !== undefined && !path.isAbsolute(directory))
    return yield* invalid(`Directory must be an absolute path: ${directory}`)
  if (directory !== undefined) {
    const ref = LocationServiceMap.canonical({ directory: AbsolutePath.make(directory) })
    const on = yield* (
      deps.locations.configEntries
        ? deps.locations.configEntries(ref).pipe(Effect.map((entries) => Config.latest(entries, "automations") ?? true))
        : deps.automations.enabled(directory)
    ).pipe(
      Effect.catchTags({
        "FileSystem.DirectoryNotFoundError": () => Effect.succeed(true),
        "FileSystem.DirectoryAccessDeniedError": () => Effect.succeed(true),
      }),
    )
    if (!on) return yield* new Automation.DisabledError()
  }
  // Reading ownership must not record a Project for a folder that was only asked about.
  const owner =
    directory === undefined || deps.projects === undefined
      ? undefined
      : (yield* deps.projects.resolve(AbsolutePath.make(directory), { persist: false })).id
  const items: Automation.Info[] = []
  let cursor: Automation.ListCursor | undefined
  do {
    const page = yield* deps.automations
      .list({ sessionID: input?.sessionID, limit: 200, cursor })
      .pipe(Effect.catchTag("Automation.InvalidCursorError", Effect.die))
    items.push(...page.data)
    cursor = page.cursor.next
  } while (cursor !== undefined)
  // A deleted folder may no longer resolve to its Project, so also match automations that ran there.
  return items
    .filter((item) => directory === undefined || item.projectID === owner || item.directory === directory)
    .map(toInfo)
})

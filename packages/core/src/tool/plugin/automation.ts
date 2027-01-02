export * as AutomationTools from "./automation.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Agent } from "@opencode/schema/agent"
import { DurationString } from "@opencode/schema/automation"
import { Model } from "@opencode/schema/model"
import { optional } from "@opencode/schema/schema"
import { SessionID } from "@opencode/schema/session-id"
import { absurd, Clock, DateTime, Effect, Option, Result, Schema } from "effect"
import { Automation } from "../../automation.js"
import { AutomationTime } from "../../automation/time.js"
import { Config } from "../../config.js"
import { ConfigEntryObserver } from "../../config/plugin/entry-observer.js"
import { Environment } from "../../environment/index.js"
import { Permission } from "../../permission.js"
import PROMPT_AUTOMATION from "../../plugin/command/automation.txt"
import { Session } from "../../session.js"
import type { SessionSchema } from "../../session/schema.js"

// Model-facing tool schemas keep friendly strings ("in 10 minutes", "1 hour", optional tz, "provider/model#variant")
// and are parsed once at this boundary into the canonical `Automation.*` service contract.
const zoneField = {
  tz: Schema.String.annotate({
    description: "IANA time zone. Defaults to the configured timezone, then the server's local zone.",
  }).pipe(optional),
}

const ToolTrigger = Schema.Union([
  Schema.Struct({
    type: Schema.tag("at"),
    at: Schema.String.annotate({
      description: 'An instant with an offset, a wall-clock time in tz such as "2026-10-27T09:00", or "in 10 minutes".',
    }),
    ...zoneField,
  }),
  Schema.Struct({ type: Schema.tag("every"), every: DurationString, ...zoneField }),
  Schema.Struct({ type: Schema.tag("cron"), cron: Schema.String, ...zoneField }),
  Automation.EventTrigger,
]).pipe(Schema.toTaggedUnion("type"))
type ToolTrigger = typeof ToolTrigger.Type

const absent = Schema.optionalKey(Schema.Never)
const modelString = Schema.String.check(Schema.isPattern(AutomationTime.MODEL_REF)).annotate({
  description: 'A model written "providerID/modelID", or "providerID/modelID#variant" to include a variant.',
})

const ToolTarget = Schema.Union([
  Schema.Struct({ session: SessionID, subagent: absent, model: absent }),
  Schema.Struct({ subagent: Agent.ID, session: absent, model: modelString.pipe(optional) }),
])
type ToolTarget = typeof ToolTarget.Type

const ToolAction = Schema.Union([
  Schema.Struct({ type: Schema.tag("prompt"), prompt: Schema.String, to: ToolTarget }),
  Schema.Struct({ type: Schema.tag("code"), code: Schema.String, args: Schema.Json.pipe(optional) }),
  Schema.Struct({ type: Schema.tag("shell"), command: Schema.NonEmptyString }),
]).pipe(Schema.toTaggedUnion("type"))
type ToolAction = typeof ToolAction.Type

const ToolActionInput = Schema.Union([
  Schema.Struct({
    type: Schema.tag("prompt"),
    prompt: Schema.String.check(Schema.isMinLength(1)).annotate({
      description: "The message the target Session receives, with enough context to act on it without this conversation.",
    }),
    to: ToolTarget.annotateKey({
      description:
        'Where the prompt goes: { session: "ses_..." }, or { subagent: "<agent>", model?: "providerID/modelID" | "providerID/modelID#variant" } to start a new child of the creating Session each run (model overrides the agent\'s and creating Session\'s). Defaults to the creating Session.',
    }).pipe(optional),
  }),
  Schema.Struct({
    type: Schema.tag("code"),
    code: Schema.String.check(Schema.isMinLength(1)).annotate({
      description: [
        "Code Mode JavaScript run on each trigger with no model (32 KB output cap).",
        'Call tools statically as tools.<ns>.<tool>(...) or tools["ns-name"].tool(...); each is authorized once at creation to run unattended.',
        "A shell command still running at its timeout is stopped and the call throws; it never moves to the background.",
        "Receives input = { state, now, runs, args } (also globals): state starts null, now is epoch ms, runs counts earlier runs.",
        "Event triggers also receive input.event = { id, timestamp, data }; data follows the event type's payloadSchema.",
        "Return nothing, or { state?, done?, send? }. JSON state is kept for the next run; done: true stops. lastOutput shows the delivery target and any logs.",
        'Return at most one send per run. { send: { prompt } } steers the creating session; { send: { prompt, to: { subagent, model? } } } starts a permitted child that does not report back, where model "providerID/modelID" (or "providerID/modelID#variant") picks the child\'s model. No session IDs. Omit send to stay quiet. A rejected send commits neither state nor done.',
        'Example code string: if (runs < 2) return; return { done: true, send: { prompt: "Three checks elapsed. Review the build." } }',
      ].join(" "),
    }),
    args: Schema.Json.annotate({ description: "JSON passed to every run as input.args." }).pipe(optional),
  }),
  Schema.Struct({
    type: Schema.tag("shell"),
    command: Schema.NonEmptyString.annotate({
      description: "The fixed shell command to run on each trigger without a model.",
    }),
  }),
]).pipe(Schema.toTaggedUnion("type"))
type ToolActionInput = typeof ToolActionInput.Type

export const Request = Schema.Struct({
  name: Schema.String.check(Schema.isMinLength(1)).annotate({ description: "A short label shown in lists." }),
  trigger: ToolTrigger.annotate({
    description:
      'When it runs: { type: "at", at: "in 20 minutes" | "2026-10-27T09:00" }, { type: "every", every: "1 hour" } or { type: "cron", cron: "0 9 * * 1-5" }, each with an optional tz. Or { type: "event", server, event, args? } for an event from a connected MCP server.',
  }),
  action: ToolActionInput.annotate({
    description:
      'What it does: { type: "prompt", prompt, to? } sends a prompt; { type: "code", code, args? } runs Code Mode; { type: "shell", command } runs a fixed shell command.',
  }),
  expires: Schema.String.annotate({
    description: 'When it stops for good: an instant, a wall-clock time in tz, or "in 8 hours".',
  }).pipe(optional),
  timeout: Schema.String.annotate({
    description: 'Max run duration for code and shell only, like "10 minutes" (no limit if unset).',
  }).pipe(optional),
  state: Schema.Json.annotate({
    description: "Initial JSON state (`input.state` for code actions). Defaults to `null`.",
  }).pipe(optional),
})
export type Request = typeof Request.Type

const UpdateFields = Schema.Struct({
  name: Request.fields.name.pipe(optional),
  trigger: Request.fields.trigger.pipe(optional),
  action: Request.fields.action.pipe(optional),
  expires: Schema.Union([Schema.String, Schema.Literal(false)])
    .annotate({
      description: 'When it stops for good: an instant, a wall-clock time in tz, "in 8 hours", or false to remove.',
    })
    .pipe(optional),
  timeout: Schema.Union([Schema.String, Schema.Literal(false)])
    .annotate({ description: 'Max run duration for code and shell only, like "10 minutes", or false to remove.' })
    .pipe(optional),
  state: Schema.Json.pipe(optional).annotate({
    description: "Replace saved JSON state (`input.state` for code actions). Pass `null` to reset.",
  }),
})
type UpdateFields = typeof UpdateFields.Type

/** An automation as the model reads it, with times in the automation's own zone. */
export const View = Schema.Struct({
  id: Automation.ID,
  name: Schema.String,
  sessionID: Automation.Info.fields.sessionID.annotate({ description: "The Session that created it, if any." }),
  trigger: ToolTrigger,
  tz: Schema.String,
  status: Automation.Status,
  nextDueAt: Schema.String.pipe(optional),
  expires: Schema.String.pipe(optional),
  timeout: Schema.String.pipe(optional),
  runCount: Schema.Number,
  lastRunAt: Schema.String.pipe(optional),
  lastOutcome: Automation.Outcome.pipe(optional),
  action: ToolAction,
  lastOutput: Schema.String.pipe(optional),
  state: Schema.Json.pipe(optional),
})
export type View = typeof View.Type

const ListOutput = Schema.Struct({
  now: Schema.String.annotate({ description: "The current time, in UTC." }),
  automations: Schema.Array(View),
})

export const IDInput = Schema.Struct({
  id: Automation.ID.annotate({ description: "Automation id from automation.list." }),
})

const UpdateInput = Schema.Struct({ ...IDInput.fields, ...UpdateFields.fields })
const RemoveOutput = Schema.Struct({ id: Automation.ID, removed: Schema.Boolean })

const invalid = (reason: string) => new Automation.InvalidError({ reason })
const lift = <A>(result: Result.Result<A, string>) => Effect.fromResult(result).pipe(Effect.mapError(invalid))

const parseTarget = (to: ToolTarget): Automation.Target =>
  to.session !== undefined
    ? { type: "session", sessionID: to.session }
    : { type: "subagent", agent: to.subagent, ...(to.model !== undefined && { model: Model.Ref.parse(to.model) }) }

const parseTrigger = (trigger: ToolTrigger, zone: DateTime.TimeZone, now: number) => {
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

const parseCreate = Effect.fnUntraced(function* (
  input: Request,
  sessionID: SessionSchema.ID,
  defaultTz: string | undefined,
) {
  const now = yield* Clock.currentTimeMillis
  const explicitTz = input.trigger.type === "at" || input.trigger.type === "every" ? input.trigger.tz : undefined
  const tz = input.trigger.type === "event" ? defaultTz : (input.trigger.tz ?? defaultTz)
  const zone = yield* lift(AutomationTime.zone(tz))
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
  return { sessionID, name: input.name, trigger, tz: explicitTz, action, expires } satisfies Automation.ServiceCreateInput
})

const parseUpdate = Effect.fnUntraced(function* (
  current: Automation.Info,
  changes: UpdateFields,
  storedTz: string | undefined,
  defaultTz: string | undefined,
) {
  const now = yield* Clock.currentTimeMillis
  const currentTz = current.schedule.trigger.type === "cron" ? current.schedule.trigger.tz : (storedTz ?? defaultTz)
  const tz =
    changes.trigger === undefined || changes.trigger.type === "event" ? currentTz : (changes.trigger.tz ?? defaultTz)
  const zone = yield* lift(AutomationTime.zone(tz))
  const trigger = changes.trigger === undefined ? undefined : yield* parseTrigger(changes.trigger, zone, now)
  const nextTz =
    changes.trigger === undefined
      ? undefined
      : changes.trigger.type === "at" || changes.trigger.type === "every"
        ? (changes.trigger.tz ?? null)
        : undefined
  const expires =
    changes.expires === undefined
      ? undefined
      : changes.expires === false
        ? null
        : yield* parseExpires(changes.expires, zone, now)
  const kind = changes.action?.type ?? current.action.type
  const prevTimeout = current.action.type === "prompt" ? undefined : current.action.timeout
  if (kind === "prompt" && (changes.timeout !== undefined ? changes.timeout !== false : prevTimeout !== undefined))
    return yield* invalid(
      changes.timeout === undefined
        ? "timeout is only allowed for code and shell actions; pass timeout: false when switching to prompt"
        : "timeout is only allowed for code and shell actions",
    )
  const timeout =
    changes.timeout === undefined
      ? undefined
      : changes.timeout === false
        ? null
        : ((yield* lift(AutomationTime.parseTimeout(changes.timeout))) ?? null)
  const actionPatch = buildActionPatch(current, changes.action, timeout, prevTimeout, changes.state)
  return { name: changes.name, trigger, tz: nextTz, expires, ...actionPatch } satisfies Automation.ServiceUpdateInput
})

function buildActionPatch(
  current: Automation.Info,
  next: ToolActionInput | undefined,
  timeout: number | null | undefined,
  prevTimeout: number | undefined,
  state: Schema.Json | undefined,
): Pick<Automation.ServiceUpdateInput, "action" | "replaceAction"> {
  if (next === undefined) {
    if (current.action.type === "code" && (timeout !== undefined || state !== undefined))
      return { action: { type: "code", timeout, state } }
    if (current.action.type === "shell" && timeout !== undefined) return { action: { type: "shell", timeout } }
    return {}
  }
  const effectiveTimeout = timeout === undefined ? prevTimeout : (timeout ?? undefined)
  // The tool's `action` replaces the whole action: switching kinds is allowed, and omitting `prompt.to` resets to owner.
  if (next.type !== current.action.type || (next.type === "prompt" && next.to === undefined)) {
    if (next.type === "prompt")
      return {
        replaceAction: {
          type: "prompt",
          prompt: next.prompt,
          ...(next.to !== undefined && { to: parseTarget(next.to) }),
        },
      }
    if (next.type === "code")
      return { replaceAction: { type: "code", code: next.code, args: next.args, state, timeout: effectiveTimeout } }
    return { replaceAction: { type: "shell", command: next.command, timeout: effectiveTimeout } }
  }
  switch (next.type) {
    case "prompt":
      return { action: { type: "prompt", prompt: next.prompt, to: next.to && parseTarget(next.to) } }
    case "code":
      return { action: { type: "code", code: next.code, args: next.args === undefined ? null : next.args, timeout, state } }
    case "shell":
      return { action: { type: "shell", command: next.command, timeout } }
  }
}

export const Plugin = {
  id: "opencode.tool.automation",
  effect: Effect.fn("AutomationTools.Plugin")(function* (ctx: Context) {
    const environment = yield* Environment.Service
    // Automations target the server Location (not a workspace sandbox), so none of their tools or
    // the command that creates them belong in a confined workspace environment. Bare server
    // Locations (id === localID, local === false) keep prompt automations.
    if (environment.id !== Environment.localID) return
    const config = yield* Config.Service
    const automations = yield* Automation.Service
    const sessions = yield* Session.Service
    // Internal plugins are not re-run on config changes, so reload the tools and the command instead.
    const loaded = yield* ConfigEntryObserver.observe(
      config,
      ctx.event,
      Effect.andThen(ctx.tool.reload(), ctx.command.reload()),
      (entries) => Config.latest(entries, "automations") ?? true,
    )
    const enabled = () => Config.latest(loaded.entries, "automations") ?? true
    const timezone = () => Config.latest(loaded.entries, "timezone")

    // A request keeps the tools it started with after config reloads, so each call rechecks config where the
    // calling Session lives, and returns that Session for scoping.
    const caller = (sessionID: SessionSchema.ID) =>
      Effect.gen(function* () {
        const session = yield* sessions.get(sessionID)
        const on = yield* automations
          .enabled(session.location.directory)
          .pipe(Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(false)))
        if (!on) return yield* new Automation.DisabledError()
        return session
      })
    // Tools act only on automations in the calling Session's project.
    const owned = (id: Automation.ID, sessionID: SessionSchema.ID) =>
      Effect.gen(function* () {
        const session = yield* caller(sessionID)
        return yield* automations.get(id, { projectID: session.projectID })
      })
    const failure = (error: { readonly message: string }) => new ToolFailure({ message: error.message, error })
    const changed = (verb: string) => (info: Automation.Info) =>
      automations.zones([info.id]).pipe(
        Effect.map((zones) => {
          const view = toView(info, zones.get(info.id), timezone())
          return { output: view, content: `${verb}: ${summary(view)}` }
        }),
      )

    yield* ctx.tool
      .transform((editor) => {
        if (!enabled()) return
        editor.namespace({
          name: "automation",
          description:
            "Schedule recurring or one-off jobs (cron jobs, timers, reminders). Each one runs a prompt or Code Mode action at a time, every interval, on a cron or when a connected MCP server sends an event. Use these when the user asks you to schedule, remind, repeat or check back on something, instead of waiting, sleeping or polling.",
        })
        editor.add({
          name: "create",
          description:
            "Create an automation that runs a prompt, a Code Mode script, or a shell command once at a set time, on an interval, on a cron, or when an MCP server sends an event.",
          input: Request,
          output: View,
          options: { namespace: "automation", codemode: true },
          execute: (input, context) =>
            parseCreate(input, context.sessionID, timezone()).pipe(
              Effect.flatMap((parsed) => automations.create(parsed, Permission.invocation(context))),
              Effect.flatMap(changed("Created")),
              Effect.mapError(failure),
            ),
        })
        editor.add({
          name: "update",
          description: "Update an automation in place; omitted fields stay unchanged.",
          input: UpdateInput,
          output: View,
          options: { namespace: "automation", codemode: true },
          execute: ({ id, ...changes }, context) =>
            owned(id, context.sessionID).pipe(
              // Decoding drops unknown keys, so a call like `{ id, prompt }` would otherwise save nothing and report success.
              Effect.flatMap((current) =>
                Object.values(changes).some((value) => value !== undefined)
                  ? automations.zones([id]).pipe(
                      Effect.flatMap((zones) => parseUpdate(current, changes, zones.get(id)?.tz, timezone())),
                      Effect.flatMap((parsed) => automations.update(id, parsed, Permission.invocation(context))),
                    )
                  : Effect.fail(
                      invalid(
                        `No changes given. Pass at least one of ${Object.keys(UpdateFields.fields).join(", ")}; a prompt goes under action, like { type: "prompt", prompt }.`,
                      ),
                    ),
              ),
              Effect.flatMap(changed("Updated")),
              Effect.mapError(failure),
            ),
        })
        editor.add({
          name: "list",
          description: "List this project's automations.",
          input: Schema.Struct({}),
          output: ListOutput,
          options: { namespace: "automation", codemode: { idempotent: true } },
          execute: (_, context) =>
            Effect.gen(function* () {
              const session = yield* caller(context.sessionID)
              const now = DateTime.formatIso(yield* DateTime.now)
              const items: Automation.Info[] = []
              let cursor: Automation.ListCursor | undefined
              do {
                const page = yield* automations.list({ projectID: session.projectID, limit: 200, cursor })
                items.push(...page.data)
                cursor = page.cursor.next
              } while (cursor !== undefined)
              const tz = timezone()
              const zones = yield* automations.zones(items.map((item) => item.id))
              const list = items.map((item) => toView(item, zones.get(item.id), tz))
              return {
                output: { now, automations: list },
                content: [`Now: ${now}`, ...(list.length === 0 ? ["No automations."] : list.map(summary))].join("\n"),
              }
            }).pipe(Effect.mapError(failure)),
        })
        editor.add({
          name: "pause",
          description: "Pause an automation. It keeps its settings and does not run until resumed.",
          input: IDInput,
          output: View,
          options: { namespace: "automation", codemode: true },
          execute: (input, context) =>
            owned(input.id, context.sessionID).pipe(
              Effect.andThen(automations.pause(input.id)),
              Effect.flatMap(changed("Paused")),
              Effect.mapError(failure),
            ),
        })
        editor.add({
          name: "resume",
          description:
            "Resume a paused automation. A missed `at` runs once; repeating timers resume at their next slot. Event watches request replay from their saved cursor.",
          input: IDInput,
          output: View,
          options: { namespace: "automation", codemode: true },
          execute: (input, context) =>
            owned(input.id, context.sessionID).pipe(
              Effect.andThen(automations.resume(input.id)),
              Effect.flatMap(changed("Resumed")),
              Effect.mapError(failure),
            ),
        })
        editor.add({
          name: "delete",
          description: "Delete an automation for good.",
          input: IDInput,
          output: RemoveOutput,
          options: { namespace: "automation", codemode: true },
          execute: (input, context) =>
            owned(input.id, context.sessionID).pipe(
              Effect.andThen(automations.remove(input.id)),
              Effect.as({ output: { id: input.id, removed: true }, content: `Deleted automation ${input.id}.` }),
              Effect.mapError(failure),
            ),
        })
      })
      .pipe(Effect.orDie)

    yield* ctx.command.transform((editor) => {
      if (!enabled()) return
      editor.add({
        name: "automation",
        description: "create an automation, or list, update, pause, resume and delete this project's automations",
        execute: (input) =>
          ctx.session
            .prompt({
              ...input.prompt,
              sessionID: input.sessionID,
              text: PROMPT_AUTOMATION.replaceAll("$ARGUMENTS", () => input.prompt.text.trim()),
              delivery: input.delivery,
            })
            .pipe(Effect.asVoid),
      })
    })
  }),
}

/** One line per automation, for models that read tool content rather than output (Code Mode off). */
function summary(view: View) {
  const trigger = triggerSummary(view.trigger)
  const action = actionSummary(view.action)
  return [
    `${view.id} "${view.name}": ${trigger} (${view.tz})`,
    view.status,
    view.nextDueAt && `next ${view.nextDueAt}`,
    view.expires && `expires ${view.expires}`,
    view.timeout && `timeout ${view.timeout}`,
    action,
    view.sessionID && `created by ${view.sessionID}`,
    view.lastOutput && `output: ${JSON.stringify(clip(view.lastOutput))}`,
  ]
    .filter(Boolean)
    .join(", ")
}

function triggerSummary(trigger: ToolTrigger) {
  switch (trigger.type) {
    case "at":
      return `at ${trigger.at}`
    case "every":
      return `every ${trigger.every}`
    case "cron":
      return `cron "${trigger.cron}"`
    case "event":
      return `on ${trigger.server} ${trigger.event}`
    default:
      return absurd<string>(trigger)
  }
}

function actionSummary(action: ToolAction) {
  switch (action.type) {
    case "prompt": {
      const target =
        action.to.session ??
        `subagent ${action.to.subagent}${action.to.model === undefined ? "" : ` on ${action.to.model}`}`
      return `prompt ${target}: ${JSON.stringify(clip(action.prompt))}`
    }
    case "shell":
      return `shell: ${JSON.stringify(clip(action.command))}`
    case "code":
      return `code: ${JSON.stringify(
        clip(
          action.code
            .split("\n")
            .find((line) => line.trim() !== "")
            ?.trim() ?? "",
        ),
      )}`
    default:
      return absurd<string>(action)
  }
}

function clip(text: string) {
  return text.length > 80 ? `${text.slice(0, 79)}…` : text
}

function toView(
  info: Automation.Info,
  stored: Automation.StoredZone | undefined,
  defaultTz: string | undefined,
): View {
  const rawTrigger = info.schedule.trigger
  const tz =
    rawTrigger.type === "cron"
      ? rawTrigger.tz
      : (stored?.tz ?? defaultTz ?? DateTime.zoneToString(DateTime.zoneMakeLocal()))
  const local = (time: DateTime.Utc | undefined) => {
    if (time === undefined) return undefined
    return Option.match(DateTime.zoneMakeNamed(tz), {
      onNone: () => DateTime.formatIso(time),
      onSome: (zone) => DateTime.formatIsoOffset(DateTime.setZone(time, zone)),
    })
  }
  const triggerTz = stored?.triggerTz === undefined ? {} : { tz: stored.triggerTz }
  const trigger: ToolTrigger =
    rawTrigger.type === "at"
      ? { type: "at", at: DateTime.formatIso(rawTrigger.at), ...triggerTz }
      : rawTrigger.type === "every"
        ? { type: "every", every: Automation.formatDuration(rawTrigger.every), ...triggerTz }
        : rawTrigger
  const rawAction = info.action
  const action: ToolAction =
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
  const nextDue =
    info.schedule.type === "timer" && info.schedule.state.type !== "done" ? info.schedule.state.nextDue : undefined
  const timeout =
    rawAction.type !== "prompt" && rawAction.timeout !== undefined
      ? Automation.formatDuration(rawAction.timeout)
      : undefined
  return {
    id: info.id,
    name: info.name,
    sessionID: info.sessionID,
    trigger,
    tz,
    action,
    status: info.schedule.state.type,
    nextDueAt: local(nextDue),
    expires: local(info.time.expires),
    timeout,
    runCount: info.runCount,
    lastRunAt: local(info.time.lastRun),
    lastOutcome: info.last?.type,
    lastOutput: info.last && "output" in info.last ? info.last.output : undefined,
    state: rawAction.type === "code" ? (rawAction.state ?? undefined) : undefined,
  }
}

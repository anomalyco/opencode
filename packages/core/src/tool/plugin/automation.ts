export * as AutomationTools from "./automation.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { optional } from "@opencode/schema/schema"
import { absurd, DateTime, Effect, Option, Schema } from "effect"
import { Automation } from "../../automation.js"
import { Config } from "../../config.js"
import { ConfigEntryObserver } from "../../config/plugin/entry-observer.js"
import { Environment } from "../../environment/index.js"
import { Permission } from "../../permission.js"
import PROMPT_AUTOMATION from "../../plugin/command/automation.txt"
import { Session } from "../../session.js"
import type { SessionSchema } from "../../session/schema.js"

/** An automation as the model reads it, with times in the automation's own zone. */
export const View = Schema.Struct({
  id: Automation.ID,
  name: Schema.String,
  sessionID: Automation.Info.fields.sessionID.annotate({ description: "The Session that created it, if any." }),
  trigger: Automation.Trigger,
  tz: Schema.String,
  status: Automation.Status,
  nextDueAt: Schema.String.pipe(optional),
  expires: Schema.String.pipe(optional),
  timeout: Schema.String.pipe(optional),
  runCount: Schema.Number,
  lastRunAt: Schema.String.pipe(optional),
  lastOutcome: Automation.Outcome.pipe(optional),
  action: Automation.Action,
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

const UpdateInput = Schema.Struct({ ...IDInput.fields, ...Automation.Update.fields })

const RemoveOutput = Schema.Struct({ id: Automation.ID, removed: Schema.Boolean })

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
          input: Automation.Request,
          output: View,
          options: { namespace: "automation", codemode: true },
          execute: (input, context) =>
            automations
              .create({ ...input, sessionID: context.sessionID }, Permission.invocation(context))
              .pipe(Effect.map(changed("Created")), Effect.mapError(failure)),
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
              Effect.andThen(
                Object.values(changes).some((value) => value !== undefined)
                  ? automations.update({ id, ...changes }, Permission.invocation(context))
                  : Effect.fail(
                      new Automation.InvalidError({
                        reason: `No changes given. Pass at least one of ${Object.keys(Automation.Update.fields).join(", ")}; a prompt goes under action, like { type: "prompt", prompt }.`,
                      }),
                    ),
              ),
              Effect.map(changed("Updated")),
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
              const list = (yield* automations.list({ projectID: session.projectID })).map(toView)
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
              Effect.map(changed("Paused")),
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
              Effect.map(changed("Resumed")),
              Effect.mapError(failure),
            ),
        })
        editor.add({
          name: "run",
          description:
            "Run an active timer automation once now using its stored approved action, without changing its schedule. Event automations run only when their event arrives.",
          input: IDInput,
          output: View,
          options: { namespace: "automation", codemode: true },
          execute: (input, context) =>
            owned(input.id, context.sessionID).pipe(
              Effect.andThen(automations.runNow(input.id)),
              Effect.map(changed("Ran")),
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
        description: "create an automation, or list, update, pause, resume, run and delete this project's automations",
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

/** What a tool returns for the automation it created, updated, paused, resumed or ran. */
function changed(verb: string) {
  return (info: Automation.Info) => {
    const view = toView(info)
    return { output: view, content: `${verb}: ${summary(view)}` }
  }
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

function triggerSummary(trigger: Automation.Trigger) {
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

function actionSummary(action: Automation.Action) {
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

function toView(info: Automation.Info): View {
  const local = (time: DateTime.Utc | undefined) => {
    if (time === undefined) return undefined
    return Option.match(DateTime.zoneMakeNamed(info.tz), {
      onNone: () => DateTime.formatIso(time),
      onSome: (zone) => DateTime.formatIsoOffset(DateTime.setZone(time, zone)),
    })
  }
  return {
    id: info.id,
    name: info.name,
    sessionID: info.sessionID,
    trigger: info.trigger,
    tz: info.tz,
    action: info.action,
    status: info.status,
    nextDueAt: local(info.nextDueAt),
    expires: local(info.expires),
    timeout: info.timeout,
    runCount: info.runCount,
    lastRunAt: local(info.lastRunAt),
    lastOutcome: info.lastOutcome,
    lastOutput: info.lastOutput,
    state: info.state,
  }
}

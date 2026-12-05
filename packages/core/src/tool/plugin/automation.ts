export * as AutomationTools from "./automation.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Automation as AutomationSchema } from "@opencode/schema/automation"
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
  trigger: Automation.Trigger,
  tz: Schema.String,
  status: Automation.Status,
  nextDueAt: Schema.String.pipe(optional),
  expires: Schema.String.pipe(optional),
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

const RemoveOutput = Schema.Struct({ id: Automation.ID, removed: Schema.Boolean })

// Code Mode passes a function in a tool argument as its source text, so a program writes a code action's code as a
// function. Its signature shows that function; the tool still receives a string.
const CodeModeCodeAction = Schema.Struct({
  ...AutomationSchema.CodeActionInput.fields,
  code: AutomationSchema.CodeActionInput.fields.code.annotate({
    tsType:
      "(input: { state: unknown; now: number; runs: number; args: unknown; event?: { id: string; timestamp: string; data: unknown } }) => Promise<void | { state?: unknown; done?: boolean; send?: { prompt: string; to?: { subagent: string } } }>",
    description: [
      "Runs on each trigger with no model (32 KB output cap).",
      "It runs on its own later: it can use its input, tools and globals, but not variables from this script, so pass values in args.",
      'Call tools statically as tools.<ns>.<tool>(...) or tools["ns-name"].tool(...); each is authorized once at creation to run unattended.',
      "A shell command still running at its timeout is stopped and the call throws; it never moves to the background.",
      "state starts null and is whatever the last run returned as state; now is epoch ms; runs counts earlier runs; event (event triggers only) has data following the event type's payloadSchema.",
      "done: true stops. Return at most one send per run: { send: { prompt } } steers the creating session; { send: { prompt, to: { subagent } } } starts a permitted child that does not report back. No session IDs. Return nothing to stay quiet. A rejected send commits neither state nor done.",
      'Example: code: async (input) => { if (input.runs < 2) return; return { done: true, send: { prompt: "Three checks elapsed. Review the build." } } }',
    ].join(" "),
  }),
})

const CodeModeRequest = Schema.Struct({
  ...AutomationSchema.Request.fields,
  action: Schema.Union([
    AutomationSchema.PromptActionInput,
    CodeModeCodeAction,
    AutomationSchema.ShellActionInput,
  ]).annotate({
    description:
      'What it does: { type: "prompt", prompt, to? } sends a prompt; { type: "code", code, args? } runs a function; { type: "shell", command } runs a fixed shell command.',
  }),
})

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
            "Schedule recurring or one-off jobs (cron jobs, timers, reminders). Each one runs a prompt or Code Mode action at a time, every interval, on a cron or when a connected MCP server pushes an event. Use these when the user asks you to schedule, remind, repeat or check back on something, instead of waiting, sleeping or polling.",
        })
        editor.add({
          name: "create",
          description:
            "Create an automation that runs a prompt, a Code Mode script, or a shell command once at a set time, on an interval, on a cron, or when an MCP server sends an event.",
          input: Automation.Request,
          output: View,
          options: { namespace: "automation", codemode: { input: CodeModeRequest } },
          execute: (input, context) =>
            automations
              .create({ ...input, sessionID: context.sessionID }, Permission.invocation(context))
              .pipe(Effect.map(changed("Created")), Effect.mapError(failure)),
        })
        editor.add({
          name: "list",
          description: "List this project's automations with their status and next run, and the current time.",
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
        description: "create an automation, or list, pause, resume and delete this project's automations",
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

/** What a tool returns for the automation it created, paused or resumed. */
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
    action,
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
    case "prompt":
      return `prompt ${action.to.session ?? `subagent ${action.to.subagent}`}: ${JSON.stringify(clip(action.prompt))}`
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
    trigger: info.trigger,
    tz: info.tz,
    action: info.action,
    status: info.status,
    nextDueAt: local(info.nextDueAt),
    expires: local(info.expires),
    runCount: info.runCount,
    lastRunAt: local(info.lastRunAt),
    lastOutcome: info.lastOutcome,
    lastOutput: info.lastOutput,
    state: info.state,
  }
}

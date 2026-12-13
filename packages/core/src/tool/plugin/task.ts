export * as TaskTools from "./task.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { Permission } from "../../permission.js"
import { PluginHooks } from "../../plugin/hooks.js"
import { Session } from "../../session.js"
import { Task } from "../../task.js"
import { Tool } from "../../tool.js"
import type { SessionSchema } from "../../session/schema.js"

/** What the task tools read from a tool call: the caller's session and the permission invocation fields. */
type CallContext = Pick<Tool.Context, "sessionID" | "agent" | "messageID" | "id">

const namespace = "task"

const CreateInput = Schema.Struct({
  subject: Schema.Trim.check(Schema.isNonEmpty()).annotate({
    description: "One-line summary of the task.",
  }),
  description: Schema.optionalKey(Schema.String).annotate({ description: "Longer description. Omit if not needed." }),
  status: Schema.optionalKey(Task.Status).annotate({
    description: "Initial status (pending, in_progress or completed). Defaults to pending.",
  }),
  activeForm: Schema.optionalKey(Schema.Trim.check(Schema.isNonEmpty())).annotate({
    description:
      'Present continuous form shown while the task is in_progress (e.g., "Running tests"). Omit to show the subject instead.',
  }),
  metadata: Schema.optionalKey(Schema.Record(Schema.String, Schema.Json)).annotate({
    description: "Arbitrary JSON metadata to attach to the task.",
  }),
})

const GetInput = Schema.Struct({
  id: Schema.String.annotate({ description: "Task id, from task.create or task.list." }),
})

const ListInput = Schema.Struct({
  status: Schema.optionalKey(Task.Status).annotate({ description: "Only tasks in this status." }),
  limit: Schema.optionalKey(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 200 }))).annotate({
    description: "Maximum tasks to return. Defaults to 50.",
  }),
})

const UpdateInput = Schema.Struct({
  id: Schema.String.annotate({ description: "Task id, from task.create or task.list." }),
  subject: Schema.optionalKey(Schema.Trim.check(Schema.isNonEmpty())).annotate({
    description: "New one-line summary. Omitted fields stay unchanged.",
  }),
  description: Schema.optionalKey(Schema.String).annotate({ description: "New longer description." }),
  status: Schema.optionalKey(Task.UpdateStatus).annotate({
    description:
      "New status (pending, in_progress, completed, or deleted — setting deleted permanently removes the task). Mark a task completed immediately once it is fully done — never batch completions; when blocked, keep it in_progress and create a task describing the blocker.",
  }),
  owner: Schema.optionalKey(Schema.String).annotate({
    description: "Session id that claimed the task, for hand-offs between agents.",
  }),
  activeForm: Schema.optionalKey(Schema.Trim.check(Schema.isNonEmpty())).annotate({
    description: 'New present-continuous form shown while the task is in_progress (e.g., "Running tests").',
  }),
  metadata: Schema.optionalKey(Schema.Record(Schema.String, Schema.Json)).annotate({
    description: "Metadata keys to merge into the task. Set a key to null to delete it.",
  }),
  addBlocks: Schema.optionalKey(Schema.Array(Schema.String)).annotate({
    description: "Task IDs that cannot start until this one completes.",
  }),
  addBlockedBy: Schema.optionalKey(Schema.Array(Schema.String)).annotate({
    description: "Task IDs that must complete before this one can start.",
  }),
})

const failure = (message: string, error?: unknown) => new ToolFailure({ message, error })

const summary = (task: Task.Info) => `${task.id} [${task.status}] ${task.subject}`

/** List lines mark open blockers; "next available" is a pending task with an empty blockedBy. */
const line = (task: Task.Info) =>
  task.blockedBy.length > 0 ? `${summary(task)} [blocked by ${task.blockedBy.join(", ")}]` : summary(task)

/** The hook payload for a task event: the task as saved, plus the calling session's context. */
const event = (context: CallContext, task: Task.Info) => ({
  task,
  sessionID: context.sessionID,
  agent: context.agent,
  messageID: context.messageID,
})

export const Plugin = {
  id: "opencode.tool.task",
  effect: Effect.fn("TaskTools.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const tasks = yield* Task.Service
    const permission = yield* Permission.Service
    const hooks = yield* PluginHooks.Service

    /** The project the calling session belongs to; tasks are scoped to it. */
    const projectFor = (context: CallContext) =>
      sessions
        .get(context.sessionID)
        .pipe(
          Effect.map((session) => session.projectID),
          Effect.mapError((error) => failure("Unable to read the task project", error)),
        )

    const assert = (context: CallContext) =>
      permission
        .assert({ action: namespace, resources: ["*"], save: ["*"], ...Permission.invocation(context) })
        .pipe(Effect.mapError((error) => failure("Unable to manage tasks", error)))

    yield* ctx.tool
      .transform((editor) => {
        editor.namespace({
          name: namespace,
          description:
            "A shared task ledger for the project. Tasks are visible to every session, subagent and automation in the project, so work can be coordinated and handed off across agents instead of living in one session's todo list. Statuses are pending, in_progress and completed: keep exactly one task in_progress at a time, mark a task complete immediately once it is fully done, and when blocked keep it in_progress and create a task describing the blocker. Subjects are imperative (\"Run tests\"); activeForm is the present-continuous form shown while a task is in_progress (\"Running tests\"). Dependencies: task_update's addBlocks/addBlockedBy wire tasks together — a task is available when it is pending and not blocked; status deleted removes a task that is no longer relevant.",
        })
        editor.add({
          name: "create",
          description:
            "Create one task in the project's shared task ledger. Write subject in imperative form (\"Ship the ledger\"); activeForm is its present-continuous form (\"Shipping the ledger\"), shown while the task is in_progress. Dependencies are set afterwards with task_update.",
          input: CreateInput,
          output: Task.Info,
          options: { namespace, codemode: false },
          execute: (input, context) =>
            Effect.gen(function* () {
              yield* assert(context)
              const projectID = yield* projectFor(context)
              const task = yield* tasks.create({
                projectID,
                sessionID: context.sessionID,
                subject: input.subject,
                description: input.description,
                status: input.status,
                activeForm: input.activeForm,
                metadata: input.metadata,
              })
              yield* hooks.trigger("task", "created", event(context, task))
              if (task.status === "completed")
                yield* hooks.trigger("task", "completed", event(context, task))
              return {
                output: task,
                content: `Created task ${summary(task)}`,
                metadata: { task },
              }
            }),
        })
        editor.add({
          name: "get",
          description: "Read one task by id, including the tasks it blocks and the tasks blocking it.",
          input: GetInput,
          output: Task.Info,
          options: { namespace, codemode: false },
          execute: (input, context) =>
            Effect.gen(function* () {
              const projectID = yield* projectFor(context)
              const task = yield* tasks
                .get({ id: input.id, projectID })
                .pipe(Effect.mapError((error) => failure(error.message, error)))
              return { output: task, content: summary(task), metadata: { task } }
            }),
        })
        editor.add({
          name: "list",
          description:
            "List the project's tasks, oldest first. Blocked tasks carry a [blocked by …] marker; next available work is pending and unblocked.",
          input: ListInput,
          output: Schema.Struct({
            tasks: Schema.Array(Task.Info).annotate({ description: "Matching tasks, oldest first." }),
          }),
          options: { namespace, codemode: false },
          execute: (input, context) =>
            Effect.gen(function* () {
              const projectID = yield* projectFor(context)
              const list = yield* tasks.list({ projectID, status: input.status, limit: input.limit })
              return {
                output: { tasks: list },
                content: list.length === 0 ? "No tasks." : list.map(line).join("\n"),
                metadata: { tasks: list },
              }
            }),
        })
        editor.add({
          name: "update",
          description:
            "Update a task; read it with task_get first — omitted fields stay unchanged and merges apply to its latest state. Metadata merges key-by-key (a null value deletes a key); addBlocks/addBlockedBy add dependency edges — a blocked task is not available until its blockers complete.",
          input: UpdateInput,
          output: Task.Info,
          options: { namespace, codemode: false },
          execute: (input, context) =>
            Effect.gen(function* () {
              yield* assert(context)
              const projectID = yield* projectFor(context)
              const before =
                input.status !== undefined && input.status !== "deleted"
                  ? yield* tasks
                      .get({ id: input.id, projectID })
                      .pipe(Effect.mapError((error) => failure(error.message, error)))
                  : undefined
              const task = yield* tasks
                .update({
                  id: input.id,
                  projectID,
                  subject: input.subject,
                  description: input.description,
                  status: input.status,
                  owner: input.owner as SessionSchema.ID | undefined,
                  activeForm: input.activeForm,
                  metadata: input.metadata,
                  addBlocks: input.addBlocks,
                  addBlockedBy: input.addBlockedBy,
                })
                .pipe(Effect.mapError((error) => failure(error.message, error)))
              if (input.status === "deleted")
                return { output: task, content: `Deleted task ${task.id} ${task.subject}.`, metadata: { task } }
              const completed = before !== undefined && before.status !== "completed" && task.status === "completed"
              const unblocked: Task.Info[] = []
              if (completed) {
                // The update result's `blocks` are the still-open dependents; a dependent whose
                // blockedBy is now empty was waiting on this completion alone.
                for (const blockedId of task.blocks) {
                  const blocked = yield* tasks.get({ id: blockedId, projectID }).pipe(
                    Effect.orElseSucceed(() => undefined),
                  )
                  if (blocked !== undefined && blocked.blockedBy.length === 0) unblocked.push(blocked)
                }
                yield* hooks.trigger("task", "completed", event(context, task))
              }
              return {
                output: task,
                content: completed
                  ? unblocked.length > 0
                    ? `Task completed. Unblocked ${unblocked.map((t) => `${t.id} ${t.subject}`).join(", ")}. Call task.list now to find your next available task.`
                    : "Task completed. Call task.list now to find your next available task."
                  : `Updated task ${summary(task)}`,
                metadata: { task },
              }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}
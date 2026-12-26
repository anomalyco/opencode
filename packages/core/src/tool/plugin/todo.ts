export * as TodoTool from "./todo.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { Flag } from "../../flag.js"
import { Permission } from "../../permission.js"
import DESCRIPTION from "../todowrite.txt"

export const name = "todowrite"

export const Info = Schema.Struct({
  content: Schema.String.annotate({ description: "Brief description of the task" }),
  status: Schema.Literals(["pending", "in_progress", "completed", "cancelled"]).annotate({
    description: "Current status of the task: pending, in_progress, completed, cancelled",
  }),
})
export type Info = typeof Info.Type

export const Input = Schema.Struct({
  todos: Schema.Array(Info).annotate({ description: "The updated todo list" }),
  replace: Schema.optional(Schema.Boolean).annotate({
    description: "When true, replace the entire existing todo list instead of preserving omitted unfinished items",
  }),
})

export const Output = Schema.Struct({
  todos: Schema.Array(Info),
})
export type Output = typeof Output.Type

export const mergeTodos = (
  previous: ReadonlyArray<Info>,
  incoming: ReadonlyArray<Info>,
  replace = false,
): ReadonlyArray<Info> => {
  if (replace || previous.length === 0) return incoming
  const incomingByContent = new Map(incoming.map((todo) => [todo.content, todo]))
  const preserved = previous.filter(
    (todo) => (todo.status === "pending" || todo.status === "in_progress") && !incomingByContent.has(todo.content),
  )
  return [...preserved, ...incoming]
}

export const summarize = (todos: ReadonlyArray<Info>) => {
  if (todos.length === 0) return "Todos cleared"
  const count = (status: Info["status"]) => todos.filter((todo) => todo.status === status).length
  const counts = [
    `${count("completed")}/${todos.length} completed`,
    ...(["in_progress", "pending", "cancelled"] as const).flatMap((status) =>
      count(status) ? [`${count(status)} ${status.replace("_", " ")}`] : [],
    ),
  ].join(", ")
  const active = todos.filter((todo) => todo.status === "in_progress").map((todo) => JSON.stringify(todo.content))
  return `Todos updated: ${counts}${active.length ? `. In progress: ${active.join(", ")}` : ""}`
}

export const Plugin = {
  id: "opencode.tool.todo",
  effect: Effect.fn("TodoTool.Plugin")(function* (ctx: Context) {
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service
    const enabled = () => flags.current().todo.enabled
    const bySession = new Map<string, ReadonlyArray<Info>>()

    yield* ctx.tool
      .transform((editor) => {
        if (!enabled()) return
        editor.add({
          name,
          options: { codemode: false },
          description: DESCRIPTION,
          input: Input,
          output: Output,
          execute: (input, context) =>
            permission
              .assert({
                action: name,
                resources: ["*"],
                save: ["*"],
                ...Permission.invocation(context),
              })
              .pipe(
                Effect.mapError((error) => new ToolFailure({ message: "Unable to update todos", error })),
                Effect.map(() => {
                  const key = String(context.sessionID)
                  const merged = mergeTodos(bySession.get(key) ?? [], input.todos, input.replace)
                  bySession.set(key, merged)
                  return {
                    output: { todos: merged },
                    content: summarize(merged),
                    metadata: { todos: merged },
                  }
                }),
              ),
        })
      })
      .pipe(Effect.orDie)
  }),
}

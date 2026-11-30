import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { Option, Schema } from "effect"

// The todo tool's output shape, mirrored here because the CLI must not depend on Core.
const Todo = Schema.Struct({
  content: Schema.String,
  status: Schema.Literals(["pending", "in_progress", "completed", "cancelled"]),
})
const Metadata = Schema.Struct({ todos: Schema.Array(Todo) })
const decodeMetadata = Schema.decodeUnknownOption(Metadata)

/**
 * Builds the plan_update for a todowrite result, or undefined when the metadata carries no usable todo list.
 * Cancelled entries are dropped: ACP plan entries have no cancelled status.
 */
export function update(planId: string, metadata: unknown): SessionUpdate | undefined {
  const decoded = decodeMetadata(metadata)
  if (Option.isNone(decoded)) return undefined
  return {
    sessionUpdate: "plan_update",
    plan: {
      type: "items",
      planId,
      entries: decoded.value.todos.flatMap((todo) =>
        todo.status === "cancelled"
          ? []
          : [{ content: todo.content, priority: "medium" as const, status: todo.status }],
      ),
    },
  }
}

export * as ACPPlan from "./plan"

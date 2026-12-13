import type { TaskEvent, TaskRecord } from "../effect/task.js"
import type { Hooks } from "./registration.js"

export type { TaskEvent, TaskRecord }

export interface TaskHooks {
  /** A task was created in the project's shared ledger. */
  readonly created: TaskEvent
  /** A task's status became "completed", whether on creation or on update. */
  readonly completed: TaskEvent
}

export interface TaskDomain {
  readonly hook: Hooks<TaskHooks>
}
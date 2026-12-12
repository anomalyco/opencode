import type { SessionMessageInfo } from "@opencode/client/promise"
import type { SessionDocument } from "@opencode/session-ui/document"
import { CURRENT_SESSION_ID, LAB_MODEL, LAB_TIME, editThenTestDocument } from "@opencode/session-ui/lab"
import { timelinePresets } from "@opencode/session-ui/timeline/detail"
import { createMemo, onMount } from "solid-js"
import { SessionPreview } from "@/session/lab-model"
import type { SessionActivityItem } from "./activity-chips"
import { sessionTodos, todoFinished, type Todo } from "./todos"

const timelineDetail = timelinePresets[2].value

const plan = [
  "Read the activity pill and the composer lane",
  "Derive todos from the latest todowrite call",
  "Share one lane between the activity and todo pills",
  "Build the todo pill",
  "Add a page for the todo pill",
  "Check RTL and the right-aligned lane",
  "Run the app typecheck",
]

type Scenario = "plan" | "cancelled" | "parallel" | "pending"

// `progress` todos are done, the next one is in progress and the rest are pending. `cancelled` drops the last todo,
// and `parallel` runs the two after `progress` at once.
const todosAt = (progress: number, scenario: Scenario): Todo[] =>
  plan.map((content, index) => ({
    content,
    status:
      index < progress
        ? "completed"
        : (scenario !== "pending" && index === progress) || (scenario === "parallel" && index === progress + 1)
          ? "in_progress"
          : scenario === "cancelled" && index === plan.length - 1
            ? "cancelled"
            : "pending",
  }))

const activity = {
  subagents: [
    {
      key: "ses_child_audit",
      type: "subagent",
      label: "Audit the composer lane",
      agent: "explore",
      model: { providerIcon: "anthropic", name: "Claude Opus 4.6", variant: "high" },
      sessionID: "ses_child_audit",
      target: "ses_child_audit",
      started: Date.now() - 42_000,
    },
  ],
  shells: [
    {
      key: "shl_dev",
      type: "shell",
      label: "bun run dev -- --port 4444",
      target: "shl_dev",
      started: Date.now() - 341_000,
    },
  ],
} satisfies { subagents: SessionActivityItem[]; shells: SessionActivityItem[] }

function document(todos: Todo[]): SessionDocument {
  const messages: SessionMessageInfo[] = [
    ...editThenTestDocument.messages,
    {
      id: "msg_user_todos",
      type: "user",
      text: "Bring the todo list back as a floating pill above the composer.",
      time: { created: LAB_TIME + 300_000 },
      metadata: { agent: "build", model: LAB_MODEL },
    },
    {
      id: "msg_assistant_todos",
      type: "assistant",
      agent: "build",
      model: LAB_MODEL,
      content: [
        { type: "text", text: "I'll plan the work, then build the pill next to the activity capsule." },
        {
          type: "tool",
          id: "tool_todowrite",
          name: "todowrite",
          state: {
            status: "completed",
            input: { todos },
            content: [{ type: "text", text: "Todos updated" }],
            metadata: { todos },
          },
          time: { created: LAB_TIME + 301_000, ran: LAB_TIME + 301_100 },
        },
      ],
      time: { created: LAB_TIME + 300_500 },
    },
  ]

  return { sessionID: CURRENT_SESSION_ID, messages, status: { type: "busy" }, diffs: [] }
}

type PreviewArgs = { progress: number; scenario: Scenario; open: boolean; activity: boolean }

function Preview(props: PreviewArgs) {
  const value = createMemo(() => document(todosAt(props.progress, props.scenario)))
  const todos = createMemo(() => sessionTodos(value().messages))

  onMount(() =>
    setTimeout(() => {
      const timeline = window.document.querySelector('[data-slot="lab-timeline"]')
      timeline?.scrollTo({ top: timeline.scrollHeight })
    }, 150),
  )

  return (
    <SessionPreview
      title="Bring back the todo dock"
      description="opencode · todo pill"
      document={value()}
      timelineDetail={timelineDetail}
      activity={props.activity ? activity : undefined}
      todos={todos().every(todoFinished) ? undefined : { items: todos(), open: props.open }}
    />
  )
}

export default {
  title: "OpenCode/Session/Todo pill",
  id: "session-todo-pill",
  render: (args: PreviewArgs) => <Preview {...args} />,
  args: { progress: 3, scenario: "plan", open: false, activity: true },
  argTypes: {
    progress: { control: { type: "range", min: 0, max: 7, step: 1 } },
    scenario: { control: { type: "select" }, options: ["plan", "cancelled", "parallel", "pending"] },
    open: { control: { type: "boolean" } },
    activity: { control: { type: "boolean" } },
  },
  parameters: {
    layout: "fullscreen",
    docs: {
      description: {
        component:
          "The latest todowrite plan as a capsule in the composer lane, beside the background activity capsule.",
      },
    },
  },
}

export const Collapsed = {}

export const Open = { args: { open: true } }

export const WithoutActivity = { args: { activity: false } }

export const Cancelled = { args: { scenario: "cancelled", open: true } }

export const SeveralInProgress = { args: { scenario: "parallel", open: true } }

export const PendingPlan = { args: { scenario: "pending", progress: 0 } }

export const FinishedPlan = { args: { progress: plan.length } }

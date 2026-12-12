import type { SessionMessageAssistantTool, SessionMessageInfo } from "@opencode/client/promise"
import type { SessionDocument } from "@opencode/session-ui/document"
import {
  CURRENT_SESSION_ID,
  LAB_MODEL,
  LAB_TIME,
  editThenTestDocument,
  largeCompletedDocument,
  subagentReport,
} from "@opencode/session-ui/lab"
import { timelinePresets } from "@opencode/session-ui/timeline/detail"
import { createEffect, createMemo, createSignal, on, onCleanup, onMount } from "solid-js"
import { SessionPreview } from "@/session/lab-model"
import type { SessionActivityItem } from "./activity-chips"

// The app's default timeline preset.
const timelineDetail = timelinePresets[2].value

// Ages in milliseconds, so the panel shows seconds, minutes and an hour-long run side by side.
const subagents = [
  {
    id: "ses_child_scroll",
    agent: "explore",
    description: "Investigate Linux scroll jacking",
    age: 12_000,
    model: { providerIcon: "anthropic", name: "Claude Opus 4.6", variant: "high" },
  },
  {
    id: "ses_child_audit",
    agent: "general",
    description: "Audit the timeline projection",
    age: 65_000,
    model: { providerIcon: "openai", name: "GPT-5.4", variant: "xhigh" },
  },
  {
    id: "ses_child_search",
    agent: "explore",
    description: "Search for shell metadata",
    age: 3_000,
    model: { providerIcon: "deepseek", name: "DeepSeek R1", variant: "default" },
  },
]

const shells = [
  { id: "shl_dev", command: "bun run dev -- --port 4444", age: 3_720_000 },
  { id: "shl_test", command: "bun test --watch src/session", age: 341_000 },
]

const subagentItem = (index: number): SessionActivityItem => {
  const value = subagents[index % subagents.length]

  return {
    key: `${value.id}_${index}`,
    type: "subagent",
    label: value.description,
    agent: value.agent,
    model: value.model,
    sessionID: value.id,
    target: value.id,
    started: Date.now() - value.age,
  }
}

const shellItem = (index: number): SessionActivityItem => ({
  key: `${shells[index % shells.length].id}_${index}`,
  type: "shell",
  label: shells[index % shells.length].command,
  target: shells[index % shells.length].id,
  started: Date.now() - shells[index % shells.length].age,
})

// The timeline follows new work at the bottom, like a pinned session.
// Rows measure after the first frame, so wait past it.
const pin = (behavior: ScrollBehavior) =>
  setTimeout(() => {
    const timeline = document.querySelector('[data-slot="lab-timeline"]')

    timeline?.scrollTo({ top: timeline.scrollHeight, behavior })
  }, 150)

type PreviewArgs = { stage: number; subagents: number; shells: number }

// Driven by args, so moving between these pages updates the same capsule and its transitions play.
function Preview(props: PreviewArgs) {
  const value = createMemo(() => liveDocument(stages[props.stage] ?? stages[0]))
  // Built once per count, so each item keeps the start time it had when it appeared.

  const activity = createMemo(() => ({
    subagents: Array.from({ length: props.subagents }, (_, index) => subagentItem(index)),
    shells: Array.from({ length: props.shells }, (_, index) => shellItem(index)),
  }))

  onMount(() => pin("auto"))
  createEffect(on(value, () => pin("smooth"), { defer: true }))

  return (
    <SessionPreview
      title="Run background work"
      description="opencode · activity chips"
      document={value()}
      timelineDetail={timelineDetail}
      activity={activity()}
    />
  )
}

// Each stage lists the work still running; finished subagents report back in the timeline.
const stages = [
  { started: 0, finished: 0, shells: 0, finishedShells: 0 },
  { started: 1, finished: 0, shells: 0, finishedShells: 0 },
  { started: 2, finished: 0, shells: 0, finishedShells: 0 },
  { started: 2, finished: 0, shells: 1, finishedShells: 0 },
  { started: 2, finished: 0, shells: 2, finishedShells: 0 },
  { started: 2, finished: 1, shells: 2, finishedShells: 0 },
  { started: 2, finished: 2, shells: 2, finishedShells: 0 },
  { started: 2, finished: 2, shells: 2, finishedShells: 1 },
  { started: 2, finished: 2, shells: 2, finishedShells: 2 },
]

type Stage = (typeof stages)[number]

function liveDocument(stage: Stage): SessionDocument {
  const done = stage.finished === stage.started && stage.finishedShells === stage.shells && stage.started > 0

  const tools = [
    ...subagents.slice(0, stage.started).map(
      (value, index): SessionMessageAssistantTool => ({
        type: "tool",
        id: `tool_${value.id}`,
        name: "subagent",
        state: {
          status: "completed",
          input: { agent: value.agent, description: value.description, prompt: value.description },
          content: [{ type: "text", text: "The subagent is working in the background." }],
          metadata: { sessionID: value.id, status: "running" },
        },
        time: {
          created: LAB_TIME + 301_000 + index * 1_000,
          ran: LAB_TIME + 301_100 + index * 1_000,
          completed: LAB_TIME + 301_200 + index * 1_000,
        },
      }),
    ),
    ...shells.slice(0, stage.shells).map(
      (value, index): SessionMessageAssistantTool => ({
        type: "tool",
        id: `tool_${value.id}`,
        name: "shell",
        state: {
          status: "completed",
          input: { command: value.command, description: value.command },
          content: [{ type: "text", text: index === 0 ? "Local: http://localhost:4444/" : "Watching src/session" }],
          metadata: { shellID: value.id, status: index < stage.finishedShells ? "exited" : "running" },
        },
        time: { created: LAB_TIME + 304_000 + index * 1_000, ran: LAB_TIME + 304_100 + index * 1_000 },
      }),
    ),
  ]

  const messages: SessionMessageInfo[] = [
    ...editThenTestDocument.messages,
    ...largeCompletedDocument.messages.slice(-8),
    {
      id: "msg_user_activity",
      type: "user",
      text: "Audit the activity chips and keep the dev server and tests running while you work.",
      time: { created: LAB_TIME + 300_000 },
      metadata: { agent: "build", model: LAB_MODEL },
    },
    {
      id: "msg_assistant_activity",
      type: "assistant",
      agent: "build",
      model: LAB_MODEL,
      content: [
        {
          type: "text",
          text: "I'll delegate the audit to subagents and keep the dev server and tests running in the background.",
        },
        ...tools,
      ],
      time: { created: LAB_TIME + 300_500, completed: stage.finished ? LAB_TIME + 306_000 : undefined },
    },
    ...subagents.slice(0, stage.finished).map((value, index) =>
      subagentReport(`msg_report_${value.id}`, LAB_TIME + 307_000 + index * 1_000, {
        childID: value.id,
        agent: value.agent,
        description: value.description,
        state: "completed",
        body: "No issues found.",
      }),
    ),
  ]

  if (done)
    messages.push({
      id: "msg_activity_summary",
      type: "assistant",
      agent: "build",
      model: LAB_MODEL,
      content: [{ type: "text", text: "Both audits passed and the background commands have exited." }],
      time: { created: LAB_TIME + 309_000, completed: LAB_TIME + 310_000 },
    })

  return { sessionID: CURRENT_SESSION_ID, messages, status: done ? { type: "idle" } : { type: "busy" }, diffs: [] }
}

// Scripted with `activity-lab-stage` events on `document` so a recording can step through the work.
function LiveActivity(props: PreviewArgs) {
  const [recorded, setRecorded] = createSignal<Stage>()
  const value = createMemo(() => liveDocument(recorded() ?? stages[props.stage] ?? stages[0]))

  createEffect(
    on(
      () => [props.stage, props.subagents, props.shells],
      () => setRecorded(undefined),
      { defer: true },
    ),
  )

  onMount(() => {
    const step = (event: Event) => {
      if (!(event instanceof CustomEvent)) return

      const stage = stages[Number(event.detail)]

      if (!stage) return
      setRecorded(stage)
      pin("smooth")
    }

    document.addEventListener("activity-lab-stage", step)
    onCleanup(() => document.removeEventListener("activity-lab-stage", step))
    pin("auto")
  })

  return (
    <SessionPreview
      title="Audit the activity chips"
      description="opencode · activity chips"
      document={value()}
      timelineDetail={timelineDetail}
      activity={{
        subagents: Array.from({ length: recorded()?.started ?? props.subagents }, (_, index) =>
          subagentItem(index),
        ).slice(recorded()?.finished ?? 0),
        shells: Array.from({ length: recorded()?.shells ?? props.shells }, (_, index) => shellItem(index)).slice(
          recorded()?.finishedShells ?? 0,
        ),
        onOpen: (item) => {
          // The preview has no child route, so show the launch in its timeline.
          const part = document.querySelector(
            `[data-slot="lab-timeline"] [data-timeline-part-ids*="tool_${item.target}"]`,
          )

          const trigger = part?.querySelector<HTMLElement>('[data-slot="collapsible-trigger"][aria-expanded="false"]')

          trigger?.click()
          requestAnimationFrame(() => part?.scrollIntoView({ block: "center", behavior: "smooth" }))
        },
      }}
    />
  )
}

export default {
  title: "OpenCode/Session/Activity chips",
  id: "session-activity-chips",
  render: (args: PreviewArgs) => <Preview {...args} />,
  args: { stage: 0, subagents: 0, shells: 0 },
  argTypes: {
    stage: { control: { type: "range", min: 0, max: 8, step: 1 } },
    subagents: { control: { type: "range", min: 0, max: 12, step: 1 } },
    shells: { control: { type: "range", min: 0, max: 4, step: 1 } },
  },
  parameters: {
    layout: "fullscreen",
    docs: {
      description: {
        component:
          "Running subagents and background shells in one capsule above the production Composer. It opens a menu of the work.",
      },
    },
  },
}

export const NoActivity = { args: { stage: 0, subagents: 0, shells: 0 } }

export const OneSubagent = { args: { stage: 1, subagents: 1, shells: 0 } }

export const TwoSubagents = { args: { stage: 2, subagents: 2, shells: 0 } }

export const OneShell = { args: { stage: 7, subagents: 0, shells: 1 } }

export const SubagentsAndShells = { args: { stage: 4, subagents: 2, shells: 2 } }

export const ManySubagents = { args: { stage: 4, subagents: 12, shells: 2 } }

export const Live = { render: (args: PreviewArgs) => <LiveActivity {...args} /> }

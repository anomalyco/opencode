import type { SessionMessageInfo } from "@opencode/client/promise"
import { For } from "solid-js"
import type { SessionDocument } from "../../document"
import { CURRENT_SESSION_ID, STORY_MODEL, STORY_TIME } from "../../storybook/current-session-fixtures"
import { CurrentSessionProviders } from "../../storybook/current-session-story"
import { timelinePresets } from "../../timeline/detail"
import { NextSessionTimeline } from "./session-timeline"

// Runs of session notices before one prompt, from local session history (how often each came up). Each case draws in
// the New timeline as it does now; `before` says what it drew before switches of one kind collapsed into the last.

type Case = { name: string; seen: string; before: string; notices: SessionMessageInfo[] }

const opus = { id: "claude-opus-5-5", providerID: "anthropic" }

const nano = { id: "fast-nano", providerID: "company-gateway" }

const agent = (id: string, name: string, offset: number): SessionMessageInfo => ({
  id,
  type: "agent-switched",
  agent: name,
  time: { created: STORY_TIME + offset },
})

const model = (
  id: string,
  next: { id: string; providerID: string; variant?: string },
  previous: { id: string; providerID: string; variant?: string },
  offset: number,
): SessionMessageInfo => ({ id, type: "model-switched", model: next, previous, time: { created: STORY_TIME + offset } })

const moved = (id: string, from: string, to: string, offset: number): SessionMessageInfo => ({
  id,
  type: "location-switched",
  location: { directory: to },
  previous: { location: { directory: from } },
  time: { created: STORY_TIME + offset },
})

const cases: Case[] = [
  {
    name: "Agent → model → model",
    seen: "12 times",
    before: "Two separators: Switched to Build · Claude Opus 5.5, then Switched to GPT-5.4 nano",
    notices: [agent("agent", "build", 10), model("model", opus, STORY_MODEL, 11), model("again", nano, opus, 12)],
  },
  {
    name: "Model → model",
    seen: "3 times",
    before: "Two separators, one per model",
    notices: [model("model", opus, STORY_MODEL, 10), model("again", nano, opus, 11)],
  },
  {
    name: "Agent → agent",
    seen: "3 times",
    before: "Two separators, one per agent",
    notices: [agent("agent", "plan", 10), agent("again", "build", 11)],
  },
  {
    name: "Location → location",
    seen: "2 times",
    before: "Two separators, one per move",
    notices: [
      moved("moved", "~/Developer/opencode", "~/worktree/opencode/calm-orchid", 10),
      moved("again", "~/worktree/opencode/calm-orchid", "~/worktree/opencode/quiet-garden", 11),
    ],
  },
  {
    name: "Location → agent → model",
    seen: "11 times",
    before: "Three separators: the move, the agent and the model",
    notices: [
      moved("moved", "~/Developer/opencode", "~/worktree/opencode/calm-orchid", 10),
      agent("agent", "build", 11),
      model("model", opus, STORY_MODEL, 12),
    ],
  },
  {
    name: "Compaction → compaction",
    seen: "1–2 times",
    before: "Three separators and the error: Session compaction started, Session compaction failed, Compacted",
    notices: [
      {
        id: "failed",
        type: "compaction",
        status: "failed",
        reason: "auto",
        error: { type: "compaction.failed", message: "The provider rejected the summary." },
        time: { created: STORY_TIME + 10 },
      },
      {
        id: "retried",
        type: "compaction",
        status: "completed",
        reason: "auto",
        summary: "Planned the parser, the projection and two new stories.",
        time: { created: STORY_TIME + 11 },
      },
    ],
  },
  {
    name: "Model → variant",
    seen: "with the model before",
    before: "Two separators: Switched to Claude Opus 5.5, then Switched variant to High",
    notices: [model("model", opus, STORY_MODEL, 10), model("variant", { ...opus, variant: "high" }, opus, 11)],
  },
  {
    name: "Model → back",
    seen: "switched away and back",
    before: "Two separators, though the model ends where it started",
    notices: [model("model", opus, STORY_MODEL, 10), model("back", STORY_MODEL, opus, 11)],
  },
  {
    name: "Compaction failed",
    seen: "on its own",
    before: "Two separators and the error: Session compaction started, then Session compaction failed",
    notices: [
      {
        id: "failed",
        type: "compaction",
        status: "failed",
        reason: "manual",
        error: { type: "compaction.failed", message: "The provider rejected the summary." },
        time: { created: STORY_TIME + 10 },
      },
    ],
  },
  {
    name: "Compaction cancelled",
    seen: "on its own",
    before: "Two separators: Session compaction started, then Session compaction cancelled",
    notices: [
      {
        id: "cancelled",
        type: "compaction",
        status: "failed",
        reason: "manual",
        error: { type: "aborted", message: "Cancelled." },
        time: { created: STORY_TIME + 10 },
      },
    ],
  },
]

const presets = timelinePresets.map((preset) => preset.id)

type Args = { preset: (typeof presets)[number] }

export default {
  title: "App/Design review/Timeline notice runs",
  id: "review-timeline-notice-runs",
  args: { preset: "compact" } satisfies Args,
  argTypes: { preset: { options: presets } },
  parameters: { layout: "fullscreen" },
}

export const AllRuns = { render: (args: Args) => <Review args={args} cases={cases} /> }

export const AgentModelModel = {
  name: cases[0]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[0]!]} />,
}

export const ModelModel = {
  name: cases[1]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[1]!]} />,
}

export const AgentAgent = {
  name: cases[2]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[2]!]} />,
}

export const LocationLocation = {
  name: cases[3]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[3]!]} />,
}

export const LocationAgentModel = {
  name: cases[4]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[4]!]} />,
}

export const CompactionCompaction = {
  name: cases[5]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[5]!]} />,
}

export const ModelVariant = {
  name: cases[6]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[6]!]} />,
}

export const ModelBack = {
  name: cases[7]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[7]!]} />,
}

export const CompactionFailed = {
  name: cases[8]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[8]!]} />,
}

export const CompactionCancelled = {
  name: cases[9]!.name,
  render: (args: Args) => <Review args={args} cases={[cases[9]!]} />,
}

function Review(props: { args: Args; cases: Case[] }) {
  const detail = () => timelinePresets.find((preset) => preset.id === props.args.preset)!.value

  return (
    <main class="min-h-screen w-full bg-v2-background-bg-base p-6">
      <div class="mx-auto flex max-w-[720px] flex-col gap-10">
        <For each={props.cases}>
          {(item) => {
            const document = documentFor(item)

            return (
              <section class="flex flex-col gap-3">
                <header class="flex flex-col gap-0.5">
                  <h2 class="text-14-medium text-v2-text-text-base">
                    {item.name} <span class="text-v2-text-text-faint">· {item.seen}</span>
                  </h2>
                  <p class="text-12-regular text-v2-text-text-muted">Before: {item.before}</p>
                </header>
                <div class="rounded-lg border border-v2-border-border-muted py-4">
                  <CurrentSessionProviders document={document}>
                    <NextSessionTimeline document={document} timelineDetail={detail()} />
                  </CurrentSessionProviders>
                </div>
              </section>
            )
          }}
        </For>
      </div>
    </main>
  )
}

function documentFor(item: Case) {
  return {
    sessionID: CURRENT_SESSION_ID,
    status: { type: "idle" },
    diffs: [],
    messages: [
      {
        id: "user",
        type: "user",
        text: "Plan the notice change.",
        metadata: { agent: "plan", model: STORY_MODEL },
        time: { created: STORY_TIME },
      },
      {
        id: "plan",
        type: "assistant",
        agent: "plan",
        model: STORY_MODEL,
        content: [{ type: "text", text: "The plan covers the parser, the projection and two new stories." }],
        time: { created: STORY_TIME + 1, completed: STORY_TIME + 2 },
      },
      ...item.notices,
      {
        id: "next",
        type: "user",
        text: "Go ahead and build it.",
        metadata: { agent: "build", model: opus },
        time: { created: STORY_TIME + 20 },
      },
      {
        id: "build",
        type: "assistant",
        agent: "build",
        model: opus,
        content: [{ type: "text", text: "Starting with the parser." }],
        time: { created: STORY_TIME + 21, completed: STORY_TIME + 22 },
      },
    ],
  } satisfies SessionDocument
}

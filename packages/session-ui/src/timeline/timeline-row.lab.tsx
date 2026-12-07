import type {
  PromptAttachment,
  SessionMessageAssistant,
  SessionMessageInfo,
  SessionMessageUser,
} from "@opencode/client/promise"
import { createEffect, createMemo, For, onCleanup, onMount } from "solid-js"
import { Dynamic } from "solid-js/web"
import { createStore } from "solid-js/store"
import type { SessionDocument } from "../document"
import { SessionTimeline } from "./session-timeline"
import { CommentCard, commentCardTarget } from "../message/comment-card"
import type { ReasoningMode } from "./projection"
import { CurrentSessionProviders, CurrentSessionTimelineLab } from "../lab/current-session-lab"
import {
  CURRENT_SESSION_ID,
  LAB_MODEL,
  LAB_TIME,
  attachmentsAndCommentsDocument,
  attachmentsAndCommentsPresentation,
  compactionCancelledDocument,
  compactionDocument,
  compactionFailedDocument,
  compactionManualDocument,
  compactionRunningDocument,
  instructionsUpdatedMultipleDocument,
  instructionsUpdatedSingleDocument,
  requestHistoryDocument,
  retryDocument,
  revertDocument,
  streamingDocument,
  thinkingDocument,
  voiceDocument,
  voicePresentation,
} from "../lab/current-session-fixtures"

export default {
  title: "OpenCode/Conversation/Message states",
  id: "current-session-timeline-rows",
  component: SessionTimeline,
  parameters: {
    layout: "fullscreen",
    docs: {
      description: {
        component:
          "Focused current-message states rendered through the production timeline projection and message components.",
      },
    },
  },
}

export const AgentThinking = {
  args: { mode: "compact", reasoning: "heading", tool: false, text: "" },
  argTypes: {
    mode: { options: ["hidden", "compact", "full"] },
    reasoning: { options: ["none", "blank", "heading"] },
  },
  render: (args: { mode: ReasoningMode; reasoning: string; tool: boolean; text: string }) => (
    <AgentReasoningLab {...args} />
  ),
}

export const StreamingReasoningAndText = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Streaming reasoning and text"
      description="The active turn contains a reasoning summary and a partial response."
      document={streamingDocument}
      width="560px"
    />
  ),
}

export const ResponseSpeed = {
  args: { measured: true, steered: false },
  render: (args: { measured: boolean; steered: boolean }) => (
    <CurrentSessionTimelineLab
      title="Response speed"
      description="Hover the response to reveal tokens per second across both model steps."
      width="720px"
      document={{
        sessionID: CURRENT_SESSION_ID,
        status: { type: "idle" },
        diffs: [],
        messages: [
          {
            id: "msg_speed_user",
            type: "user",
            text: "Check the timeline performance.",
            time: { created: LAB_TIME },
          },
          {
            id: "msg_speed_inspect",
            type: "assistant",
            agent: "build",
            model: LAB_MODEL,
            content: [{ type: "text", text: "I'll inspect the timeline before checking the results." }],
            tokens: { input: 1000, output: 270, reasoning: 30, cache: { read: 0, write: 0 } },
            time: {
              created: LAB_TIME + 100,
              streamed: args.measured ? LAB_TIME + 3100 : undefined,
              completed: LAB_TIME + 290_000,
            },
          },
          ...(args.steered
            ? [
                {
                  id: "msg_speed_steer",
                  type: "user" as const,
                  text: "Include narrow layouts in the check.",
                  time: { created: LAB_TIME + 290_000 },
                },
              ]
            : []),
          {
            id: "msg_speed_reply",
            type: "assistant",
            agent: "build",
            model: LAB_MODEL,
            content: [{ type: "text", text: "The timeline checks passed. No performance regressions were found." }],
            tokens: { input: 2000, output: 500, reasoning: 100, cache: { read: 0, write: 0 } },
            time: {
              created: LAB_TIME + 290_000,
              streamed: LAB_TIME + 302_000,
              completed: LAB_TIME + 302_000,
            },
          },
          { id: "msg_speed_idle", type: "idle", outcome: "succeeded", time: { created: LAB_TIME + 302_000 } },
        ],
      }}
    />
  ),
}

function AgentReasoningLab(props: { mode: ReasoningMode; reasoning: string; tool: boolean; text: string }) {
  const content = createMemo(
    () =>
      [
        ...(props.reasoning === "none"
          ? []
          : [
              {
                type: "reasoning" as const,
                text:
                  props.reasoning === "blank"
                    ? "   "
                    : "## Inspecting stability\n\nI will inspect the timeline before changing its state.",
                time: {
                  created: LAB_TIME + 100,
                  completed: props.tool || props.text ? LAB_TIME + 7100 : undefined,
                },
              },
            ]),
        ...(props.tool
          ? [
              {
                type: "tool" as const,
                id: "tool_reasoning_projection_skill",
                name: "skill",
                state: { status: "running" as const, input: { name: "inspect" }, metadata: {} },
                time: { created: LAB_TIME + 7200, ran: LAB_TIME + 7250 },
              },
            ]
          : []),
        ...(props.text ? [{ type: "text" as const, text: props.text }] : []),
      ] satisfies SessionMessageAssistant["content"],
  )

  const document = createMemo(
    () =>
      ({
        sessionID: CURRENT_SESSION_ID,
        messages: [
          ...thinkingDocument.messages,
          {
            id: "msg_projection_assistant",
            type: "assistant",
            agent: "build",
            model: LAB_MODEL,
            content: content(),
            time: { created: LAB_TIME },
          },
        ],
        status: { type: "busy" },
        diffs: [],
      }) satisfies SessionDocument,
  )

  return (
    <section class="mx-auto w-full max-w-[720px] p-6">
      <CurrentSessionProviders document={document()}>
        <SessionTimeline document={document()} reasoningMode={props.mode} />
      </CurrentSessionProviders>
    </section>
  )
}

function HiddenReasoningLab() {
  const [state, setState] = createStore({ phase: "thinking" })

  const document = createMemo(() => {
    const finished = state.phase === "idle"
    const running = state.phase === "running"

    return {
      sessionID: CURRENT_SESSION_ID,
      messages: [
        ...thinkingDocument.messages,
        {
          id: "msg_hidden_reasoning_lifecycle",
          type: "assistant",
          agent: "build",
          model: LAB_MODEL,
          content: [
            { type: "reasoning", text: "## Inspecting stability", time: { created: LAB_TIME + 100 } },
            ...(running || finished
              ? [
                  {
                    type: "tool" as const,
                    id: "tool_hidden_reasoning_shell",
                    name: "shell",
                    state: finished
                      ? {
                          status: "completed" as const,
                          input: { command: "printf done" },
                          content: [{ type: "text" as const, text: "done" }],
                          metadata: {},
                        }
                      : { status: "running" as const, input: { command: "printf done" }, metadata: {} },
                    time: {
                      created: LAB_TIME + 200,
                      ran: LAB_TIME + 250,
                      completed: finished ? LAB_TIME + 300 : undefined,
                    },
                  },
                ]
              : []),
          ],
          time: { created: LAB_TIME, completed: finished ? LAB_TIME + 400 : undefined },
        },
      ],
      status: { type: finished ? "idle" : "busy" },
      diffs: [],
    } satisfies SessionDocument
  })

  return (
    <section class="mx-auto flex w-full max-w-[720px] flex-col gap-4 p-6">
      <div class="flex gap-3">
        <button type="button" onClick={() => setState("phase", "running")}>
          Start shell
        </button>
        <button type="button" onClick={() => setState("phase", "idle")}>
          Finish session
        </button>
      </div>
      <CurrentSessionProviders document={document()}>
        <SessionTimeline document={document()} reasoningMode="compact" />
      </CurrentSessionProviders>
    </section>
  )
}

const WorkingWithoutReasoningDetails = { render: () => <HiddenReasoningLab /> }

function RetryAndRecoverLab() {
  const [state, setState] = createStore({ phase: "thinking" })

  const document = createMemo(() => {
    const retry = state.phase === "retry"
    const finished = state.phase === "idle"

    return {
      sessionID: CURRENT_SESSION_ID,
      messages: [
        ...thinkingDocument.messages,
        {
          id: "msg_retry_recovery_lifecycle",
          type: "assistant",
          agent: "build",
          model: LAB_MODEL,
          content: finished ? [{ type: "text" as const, text: "Recovered response" }] : [],
          retry: retry
            ? {
                attempt: 2,
                at: 1_900_000_000_000,
                error: {
                  type: "ProviderRateLimitError" as const,
                  message: "Rate limit reached. Retrying with backoff.",
                },
              }
            : undefined,
          time: { created: LAB_TIME, completed: finished ? LAB_TIME + 300 : undefined },
        },
      ],
      status: { type: finished ? "idle" : "busy" },
      diffs: [],
    } satisfies SessionDocument
  })

  return (
    <section class="mx-auto flex w-full max-w-[720px] flex-col gap-4 p-6">
      <div class="flex gap-3">
        <button type="button" onClick={() => setState("phase", "retry")}>
          Retry request
        </button>
        <button type="button" onClick={() => setState("phase", "thinking")}>
          Recover request
        </button>
        <button type="button" onClick={() => setState("phase", "idle")}>
          Finish response
        </button>
      </div>
      <CurrentSessionProviders document={document()}>
        <SessionTimeline document={document()} />
      </CurrentSessionProviders>
    </section>
  )
}

const RetryAndRecover = { render: () => <RetryAndRecoverLab /> }

export const ProviderRetry = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Provider retry"
      description="A temporary provider limit keeps the turn active and explains the scheduled retry."
      document={retryDocument}
      width="520px"
    />
  ),
}

const noticeUser = { id: "msg_notice_user", type: "user", text: "Run it", time: { created: LAB_TIME } } as const

const noticeAssistant = {
  id: "msg_notice_assistant",
  type: "assistant",
  agent: "build",
  model: LAB_MODEL,
  content: [{ type: "text", text: "Working" }],
  time: { created: LAB_TIME + 1, completed: LAB_TIME + 2 },
} satisfies SessionMessageInfo

const AgentActivityNotices = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Agent activity and Session notices"
      description="Agent changes, delegated work, restarted Sessions, and loaded skills appear in their original order."
      document={{
        sessionID: CURRENT_SESSION_ID,
        status: { type: "idle" },
        diffs: [],
        messages: [
          noticeUser,
          { id: "msg_notice_agent", type: "agent-switched", agent: "explore", time: { created: LAB_TIME + 1 } },
          noticeAssistant,
          {
            id: "msg_notice_subagent",
            type: "synthetic",
            text: "done",
            description: "Search code",
            metadata: { source: "subagent", agent: "explore", state: "completed" },
            time: { created: LAB_TIME + 3 },
          },
          {
            id: "msg_notice_restart",
            type: "synthetic",
            text: "continue",
            description: "Continuing after restart",
            time: { created: LAB_TIME + 4 },
          },
          {
            id: "msg_notice_skill",
            type: "skill",
            skill: "review",
            name: "Review",
            text: "instructions",
            time: { created: LAB_TIME + 5 },
          },
        ],
      }}
      width="720px"
    />
  ),
}

function CompactSessionLab() {
  const [state, setState] = createStore({ phase: "running", summary: "", second: false })

  const document = createMemo(() => {
    const failed = state.phase === "failed"
    const completed = state.phase === "completed"

    const message = {
      id: "msg_notice_compaction",
      type: "compaction" as const,
      status: failed ? ("failed" as const) : completed ? ("completed" as const) : ("running" as const),
      reason: "auto" as const,
      ...(failed
        ? {
            error: {
              type: "compaction.failed",
              message: 'Error: {"error":{"type":"ProviderError","message":"The provider rejected the summary."}}',
            },
          }
        : { summary: state.summary }),
      time: { created: LAB_TIME + 10 },
    }

    const cancelled = {
      id: "msg_notice_compaction_cancelled",
      type: "compaction" as const,
      status: "failed" as const,
      reason: "manual" as const,
      error: { type: "aborted", message: "Cancellation detail should stay hidden." },
      time: { created: LAB_TIME + 20 },
    }

    return {
      sessionID: CURRENT_SESSION_ID,
      messages: [noticeUser, noticeAssistant, message, ...(state.second ? [cancelled] : [])],
      status: { type: completed || failed ? "idle" : "busy" },
      diffs: [],
    } satisfies SessionDocument
  })

  return (
    <section class="mx-auto flex w-full max-w-[760px] flex-col gap-4 p-6">
      <div class="flex flex-wrap gap-3">
        <button type="button" onClick={() => setState("summary", "## Checkpoint\n\nStreamed implementation details.")}>
          Stream summary
        </button>
        <button
          type="button"
          onClick={() => setState({ phase: "completed", summary: "## Checkpoint\n\nFinal implementation details." })}
        >
          Complete summary
        </button>
        <button type="button" onClick={() => setState("phase", "failed")}>
          Fail compaction
        </button>
        <button type="button" onClick={() => setState("second", true)}>
          Cancel next compaction
        </button>
      </div>
      <CurrentSessionProviders document={document()}>
        <SessionTimeline document={document()} />
      </CurrentSessionProviders>
    </section>
  )
}

const CompactSession = { render: () => <CompactSessionLab /> }

export const CompactionInProgress = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Compaction in progress"
      description="An automatic compaction is one quiet divider whose lines carry light toward Compacting."
      document={compactionRunningDocument}
      width="600px"
    />
  ),
}

export const CompactionAndContinuation = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Compaction and continuation"
      description="A finished automatic compaction reads Compacted; clicking it opens the summary."
      document={compactionDocument}
      width="600px"
    />
  ),
}

export const CompactionManual = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Manual compaction"
      description="A /compact keeps the full record: started divider, summary and usage."
      document={compactionManualDocument}
      width="600px"
    />
  ),
}

/** Replays an automatic compaction live: Working, then the divider for `duration` ms, then the continued reply. */
function CompactionReplayLab(props: { duration: number }) {
  // The fixture's earlier reply was cut off for the compaction; here it finished, so no Interrupted divider shows first.
  const prelude = compactionDocument.messages
    .slice(0, 2)
    .map((message) => (message.type === "assistant" ? { ...message, error: undefined } : message))

  const [compaction, continuation] = [compactionDocument.messages[2], compactionDocument.messages[3]]
  const [state, setState] = createStore({ phase: "working", created: 0, run: 0 })

  const start = () => {
    const run = state.run + 1
    setState({ phase: "working", created: 0, run })
    const at = (ms: number, apply: () => void) => setTimeout(() => state.run === run && apply(), ms)
    at(1_500, () => setState({ phase: props.duration > 0 ? "running" : "completed", created: Date.now() }))
    at(1_500 + props.duration, () => setState("phase", "completed"))
    at(2_900 + props.duration, () => setState("phase", "continued"))
  }

  onMount(start)
  onCleanup(() => setState("run", -1))

  const document = createMemo(() => {
    if (state.phase === "working" || compaction?.type !== "compaction" || compaction.status !== "completed")
      return { ...compactionDocument, messages: prelude, status: { type: "busy" } } satisfies SessionDocument

    const message =
      state.phase === "running"
        ? { ...compaction, status: "running" as const, time: { created: state.created } }
        : { ...compaction, time: { created: state.created } }

    return {
      ...compactionDocument,
      messages: [...prelude, message, ...(state.phase === "continued" && continuation ? [continuation] : [])],
      status: { type: state.phase === "continued" ? "idle" : "busy" },
    } satisfies SessionDocument
  })

  return (
    <section class="mx-auto flex w-full max-w-[640px] flex-col gap-4 p-6">
      <div class="flex gap-3">
        <button type="button" onClick={start}>
          Replay
        </button>
      </div>
      <CurrentSessionProviders document={document()}>
        <SessionTimeline document={document()} />
      </CurrentSessionProviders>
    </section>
  )
}

// `instant` arrives finished, as when started and ended land in one flush; `quick` ends inside the 400 ms grace.
const replayDurations = { instant: 0, quick: 150, short: 1_200, long: 20_000 }

export const CompactionReplay = {
  args: { run: "long" },
  argTypes: { run: { control: "select", options: Object.keys(replayDurations) } },
  render: (args: { run: string }) => (
    // SAFETY: the run control only offers replayDurations keys.
    <CompactionReplayLab duration={replayDurations[args.run as keyof typeof replayDurations]} />
  ),
}

export const CompactionFailed = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Compaction failed"
      description="A failed compaction keeps the production divider and shows the provider error."
      document={compactionFailedDocument}
      width="600px"
    />
  ),
}

export const CompactionCancelled = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Compaction cancelled"
      description="An interrupted compaction keeps the production divider without an empty error block."
      document={compactionCancelledDocument}
      width="600px"
    />
  ),
}

export const AnsweredQuestionAndDeclinedCommand = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Answered question and declined command"
      description="The chosen answer remains in history, and the declined command keeps its user-visible result."
      document={requestHistoryDocument}
      width="620px"
      shellToolDefaultOpen
    />
  ),
}

export const RevertBoundary = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Revert boundary"
      description="The latest user message exposes the production revert action for choosing a rollback point."
      document={revertDocument}
      width="620px"
    />
  ),
}

export const PromptWithAttachments = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Prompt with attachments"
      description="A user message combines text, two files, an agent mention, and a selected-line comment."
      document={attachmentsAndCommentsDocument}
      presentation={attachmentsAndCommentsPresentation}
      width="480px"
    />
  ),
}

export const NoteAttachments = {
  render: () => {
    const [state, setState] = createStore({ selected: "None" })

    const notes = [
      { name: "Named", label: "button#save", title: "button#save", subtitle: "Browser annotation" },
      { name: "Unnamed", label: "button", title: "button.icon-only", subtitle: "Browser annotation", comment: " \t " },
      { name: "Legacy", label: "Legacy element" },
      { name: "Whitespace", label: "Fallback element", title: " \n ", subtitle: " \t " },
      { name: "Title only", label: "Original label", title: "button#save" },
      {
        name: "Commented",
        label: "button#delete.danger",
        title: "#delete",
        subtitle: "Browser annotation",
        comment: "Fix this",
      },
      { name: "RTL subtitle", label: "زر الحفظ", title: "button#save", subtitle: "تعليق المتصفح", rtl: true },
      { name: "RTL legacy", label: "العنصر الأصلي", rtl: true },
      {
        name: "Long selector",
        label: 'main > section.settings-panel > form > button[data-action="save-all-account-preferences"]',
        title: 'main > section.settings-panel > form > button[data-action="save-all-account-preferences"]',
        subtitle: "Browser annotation",
      },
    ]

    return (
      <div style={{ padding: "24px", display: "flex", "flex-wrap": "wrap", gap: "24px", "max-width": "800px" }}>
        <For each={notes}>
          {(note) => (
            <section aria-label={note.name} dir={note.rtl ? "rtl" : "ltr"}>
              <h2 style={{ "font-size": "13px", "margin-bottom": "8px" }}>{note.name}</h2>
              <CommentCard
                target={commentCardTarget({ type: "note", icon: "code", ...note })}
                comment={note.comment ?? ""}
                tooltip
                onClick={() => setState("selected", note.name)}
              />
            </section>
          )}
        </For>
        <output aria-label="Selected attachment">{state.selected}</output>
      </div>
    )
  },
}

export const VoiceMessages = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Voice messages"
      description="A voice call's agent prompts on the user's behalf: its framing, or the user's spoken words, with a Voice badge on the bubble."
      document={voiceDocument}
      presentation={voicePresentation}
      width="480px"
    />
  ),
}

export const MixedDirectionRtl = {
  globals: { direction: "rtl" },
  render: () => (
    <CurrentSessionTimelineLab
      title="Mixed-direction prompt in RTL"
      description="Forced RTL keeps file paths and code readable without changing the message order."
      document={attachmentsAndCommentsDocument}
      presentation={attachmentsAndCommentsPresentation}
      width="480px"
    />
  ),
}

const MovedLocation = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Moved Session location"
      description="A changed working directory renders as a timeline divider, truncates, and exposes its tooltip."
      document={{
        ...thinkingDocument,
        status: { type: "idle" },
        messages: [
          ...thinkingDocument.messages,
          {
            id: "msg_lab_location",
            type: "location-switched",
            location: { directory: `/Users/usrnk1/Developer/opencode/${"nested-directory/".repeat(24)}session` },
            time: { created: 1_735_689_633_000 },
          },
        ],
      }}
      width="480px"
    />
  ),
}

const InterruptedTurn = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Interrupted assistant turn"
      description="The interruption divider stays between the original response and its continuation."
      document={{
        ...thinkingDocument,
        status: { type: "idle" },
        messages: [
          ...thinkingDocument.messages,
          {
            id: "msg_lab_interrupted_before",
            type: "assistant",
            agent: "build",
            model: { id: "claude-sonnet-4", providerID: "anthropic" },
            content: [{ type: "text", text: "Before" }],
            error: { type: "MessageAbortedError", message: "Stopped" },
            time: { created: 1_735_689_633_000, completed: 1_735_689_634_000 },
          },
          {
            id: "msg_lab_interrupted_after",
            type: "assistant",
            agent: "build",
            model: { id: "claude-sonnet-4", providerID: "anthropic" },
            content: [{ type: "text", text: "After" }],
            time: { created: 1_735_689_635_000, completed: 1_735_689_636_000 },
          },
        ],
      }}
      width="560px"
    />
  ),
}

const AliasedModelNotices = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Aliased model notices"
      description="Provider display names, model variants, and long-name truncation use the production notice component."
      document={{
        ...thinkingDocument,
        status: { type: "idle" },
        messages: [
          {
            id: "msg_lab_fast_nano",
            type: "model-switched",
            model: { providerID: "company-gateway", id: "fast-nano", variant: "xhigh" },
            previous: { providerID: "company-gateway", id: "long-context" },
            time: { created: 1_735_689_590_000 },
          },
          {
            id: "msg_lab_fast_nano_default",
            type: "model-switched",
            model: { providerID: "company-gateway", id: "fast-nano" },
            previous: { providerID: "company-gateway", id: "fast-nano", variant: "xhigh" },
            time: { created: 1_735_689_590_100 },
          },
          {
            id: "msg_lab_fast_nano_high",
            type: "model-switched",
            model: { providerID: "company-gateway", id: "fast-nano", variant: "high" },
            previous: { providerID: "company-gateway", id: "fast-nano" },
            time: { created: 1_735_689_590_200 },
          },
          {
            id: "msg_lab_long_context",
            type: "model-switched",
            model: { providerID: "company-gateway", id: "long-context" },
            time: { created: 1_735_689_591_000 },
          },
          ...thinkingDocument.messages,
        ],
      }}
      width="420px"
    />
  ),
}

const RichUserAttachments = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Prompt with rich attachments"
      description="An image, JSON attachment, source-file reference, and agent mention remain individually visible."
      document={{
        ...thinkingDocument,
        status: { type: "idle" },
        messages: [
          {
            id: "msg_lab_rich_user",
            type: "user",
            text: "Use @explore with @src/a.ts and inspect the attachments",
            agents: [{ name: "explore", mention: { text: "@explore", start: 4, end: 12 } }],
            files: [
              {
                data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
                mime: "image/png",
                name: "pixel.png",
                source: { type: "inline" },
              },
              { data: "e30=", mime: "application/json", name: "tsconfig.json", source: { type: "inline" } },
              {
                data: "",
                mime: "text/plain",
                name: "a.ts",
                source: { type: "uri", uri: "src/a.ts" },
                mention: { text: "@src/a.ts", start: 18, end: 27 },
              },
            ],
            time: { created: 1_735_689_633_000 },
          },
        ],
      }}
      width="620px"
    />
  ),
}

const UserMessageLinks = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Prompt with links"
      description="URLs in a prompt open externally; trailing punctuation and mentions stay plain text."
      document={{
        ...thinkingDocument,
        status: { type: "idle" },
        messages: [
          {
            id: "msg_lab_user_links",
            type: "user",
            text: "set it up on this pc https://github.com/Hona/mesh, then compare @src/a.ts with (https://opencode.ai/docs).",
            agents: [],
            files: [
              {
                data: "",
                mime: "text/plain",
                name: "a.ts",
                source: { type: "uri", uri: "src/a.ts" },
                mention: { text: "@src/a.ts", start: 64, end: 73 },
              },
            ],
            time: { created: 1_735_689_633_000 },
          },
        ],
      }}
      width="620px"
    />
  ),
}

const labChart = `data:image/svg+xml,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="120" viewBox="0 0 160 120"><rect width="160" height="120" fill="#f3f4f6"/><path d="M16 96h128" stroke="#9ca3af"/><rect x="28" y="56" width="20" height="40" fill="#009fff"/><rect x="60" y="36" width="20" height="60" fill="#009fff"/><rect x="92" y="68" width="20" height="28" fill="#009fff"/><rect x="124" y="24" width="12" height="72" fill="#009fff"/></svg>',
)}`

const flakyMedia = `media:${"a".repeat(64)}`

const mediaFiles: PromptAttachment[] = [
  { mime: "image/svg+xml", name: "flaky.svg", source: { type: "inline" }, uri: flakyMedia },
  { mime: "image/svg+xml", name: "ready.svg", source: { type: "inline" }, uri: `media:${"b".repeat(64)}` },
]

const MediaAttachmentRetry = {
  render: () => {
    // The first read of `flakyMedia` fails, as an offline server would; a retry reads it.
    const failed = new Set<string>()

    return (
      <CurrentSessionTimelineLab
        title="Prompt with unreadable media"
        description="A stored image that fails to load shows a failed tile; clicking it reads the image again."
        readMedia={(uri) => {
          if (uri !== flakyMedia || failed.has(uri)) return Promise.resolve(labChart)
          failed.add(uri)

          return Promise.reject(new Error("offline"))
        }}
        document={{
          ...thinkingDocument,
          status: { type: "idle" },
          messages: [
            {
              id: "msg_lab_media_user",
              type: "user",
              text: "Compare these charts",
              agents: [],
              // SAFETY: stored files reach the timeline as `media:` refs, a variant the generated message type does not list.
              files: mediaFiles as SessionMessageUser["files"],
              time: { created: 1_735_689_633_000 },
            },
          ],
        }}
        width="620px"
      />
    )
  },
}

const replyImage = (label: string, fill: string) =>
  `data:image/svg+xml,${encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400" viewBox="0 0 640 400"><rect width="640" height="400" fill="${fill}"/><text x="320" y="230" font-family="sans-serif" font-size="96" text-anchor="middle" fill="#fff">${label}</text></svg>`,
  )}`

/**
 * An agent reply with images across two of its messages, then a later reply with its own: the arrow keys step through
 * one reply's images and stop at its ends.
 */
export const ReplyImages = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Agent reply images"
      description="Open an image, then use the left and right arrow keys to step through this reply's images."
      document={{
        ...thinkingDocument,
        status: { type: "idle" },
        messages: [
          {
            id: "msg_lab_images_user",
            type: "user",
            text: "Render the three layouts",
            time: { created: LAB_TIME },
            metadata: { agent: "build", model: LAB_MODEL },
          },
          {
            id: "msg_lab_images_first",
            type: "assistant",
            agent: "build",
            model: LAB_MODEL,
            content: [
              {
                type: "text",
                text: `Here are the first two layouts.\n\n![Layout one](${replyImage("One", "#0f62fe")})\n\n![Layout two](${replyImage("Two", "#198038")})`,
              },
            ],
            time: { created: LAB_TIME + 1_000, completed: LAB_TIME + 2_000 },
          },
          {
            id: "msg_lab_images_second",
            type: "assistant",
            agent: "build",
            model: LAB_MODEL,
            content: [{ type: "text", text: `And the third.\n\n![Layout three](${replyImage("Three", "#8a3ffc")})` }],
            time: { created: LAB_TIME + 3_000, completed: LAB_TIME + 4_000 },
          },
          {
            id: "msg_lab_images_user_next",
            type: "user",
            text: "And the old one?",
            time: { created: LAB_TIME + 5_000 },
            metadata: { agent: "build", model: LAB_MODEL },
          },
          {
            id: "msg_lab_images_next",
            type: "assistant",
            agent: "build",
            model: LAB_MODEL,
            content: [{ type: "text", text: `The old layout.\n\n![Old layout](${replyImage("Old", "#da1e28")})` }],
            time: { created: LAB_TIME + 6_000, completed: LAB_TIME + 7_000 },
          },
        ],
      }}
      width="620px"
    />
  ),
}

const conversationScenarios = {
  reasoning: AgentThinking,
  hidden: WorkingWithoutReasoningDetails,
  retry: RetryAndRecover,
  notices: AgentActivityNotices,
  compaction: CompactSession,
  location: MovedLocation,
  interruption: InterruptedTurn,
  models: AliasedModelNotices,
  attachments: RichUserAttachments,
  links: UserMessageLinks,
  media: MediaAttachmentRetry,
}

/**
 * A stack of three prompts arriving, a prompt sent with another model that stands alone, then two steers waiting behind
 * the running turn. Send next adds the next prompt; Deliver next delivers the oldest steer.
 */
export const PromptRuns = {
  args: { count: 1 },
  argTypes: { count: { control: { type: "range", min: 1, max: 6, step: 1 } } },
  render: (args: { count: number }) => {
    const start = Date.now() - 10 * 60_000

    const prompt = (id: string, text: string, minute: number, variant?: string) => ({
      id,
      type: "user" as const,
      text,
      time: { created: start + minute * 60_000 },
      metadata: {
        agent: "build",
        model: { providerID: "anthropic", id: "claude-opus-5-5", variant: variant ?? "high" },
      },
    })

    const prompts = [
      prompt("msg_end_0", "You don't need to update the tests yet", 0),
      prompt("msg_end_1", "just play this back against the old fixture first", 1),
      prompt("msg_end_2", "So that we can see what actually changed", 2),
      prompt("msg_end_3", "Now try it with max effort", 5, "max"),
      prompt("msg_end_4", "Also check the retry path", 7, "max"),
      prompt("msg_end_5", "And rebase on beta first", 8, "max"),
    ]

    const steers = ["msg_end_4", "msg_end_5"]

    const [state, setState] = createStore<{ count: number; delivered: string[]; removed: string[] }>({
      count: args.count,
      delivered: [],
      removed: [],
    })

    createEffect(() => setState({ count: args.count, delivered: [], removed: [] }))

    const session = createMemo(
      (): SessionDocument => ({
        sessionID: CURRENT_SESSION_ID,
        messages: prompts.slice(0, state.count).filter((message) => !state.removed.includes(message.id)),
        status: { type: "busy" },
        diffs: [],
      }),
    )

    const take = async (input: { messageID: string }) => setState("removed", (ids) => [...ids, input.messageID])

    const actions = {
      revert: () => {},
      fork: () => {},
      pending: {
        status: (messageID: string) =>
          steers.includes(messageID) && !state.delivered.includes(messageID) ? ("steering" as const) : undefined,
        queue: take,
        remove: take,
      },
    }

    const deliverNext = () => {
      const next = steers.find((id) => !state.delivered.includes(id) && !state.removed.includes(id))

      if (next) setState("delivered", (ids) => [...ids, next])
    }

    return (
      <section class="mx-auto flex w-full max-w-[760px] flex-col gap-4 p-6 pb-0">
        <div class="flex gap-2">
          <button type="button" onClick={() => setState("count", (value) => Math.min(value + 1, prompts.length))}>
            Send next
          </button>
          <button type="button" onClick={deliverNext}>
            Deliver next
          </button>
        </div>
        {/* Room above, as in a real session, so menus open upward. */}
        <div class="h-56" />
        <CurrentSessionProviders document={session()}>
          <SessionTimeline document={session()} actions={actions} />
        </CurrentSessionProviders>
      </section>
    )
  },
}

export const Conversation = {
  args: { ...AgentThinking.args, scenario: "notices" },
  argTypes: {
    ...AgentThinking.argTypes,
    scenario: { control: "select", options: Object.keys(conversationScenarios) },
  },
  render: (args: {
    scenario: keyof typeof conversationScenarios
    mode: ReasoningMode
    reasoning: string
    tool: boolean
    text: string
  }) => (
    <Dynamic
      component={conversationScenarios[args.scenario]?.render ?? conversationScenarios.notices.render}
      {...args}
    />
  ),
}

export const InstructionsUpdatedSingle = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Instructions updated (single)"
      description="A system notice in the timeline showing a single updated instruction source."
      document={instructionsUpdatedSingleDocument}
      width="600px"
    />
  ),
}

export const InstructionsUpdatedMultiple = {
  render: () => (
    <CurrentSessionTimelineLab
      title="Instructions updated (multiple)"
      description="A system notice in the timeline showing multiple updated instruction sources."
      document={instructionsUpdatedMultipleDocument}
      width="600px"
    />
  ),
}

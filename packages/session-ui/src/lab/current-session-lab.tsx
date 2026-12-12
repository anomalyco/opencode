import type { SessionDocument } from "../document"
import type { TimelineDetail } from "../timeline/detail"
import { File } from "../components/file"
import { DataProvider, type McpAppSource, type ReadMediaUrlFn, type TurnDiffSource } from "../context/data"
import type { SessionUserActions } from "../message/current-message"
import type { SessionUserPresentation } from "../timeline/session-timeline"
import { SessionTimeline } from "../timeline/session-timeline"
import { FileComponentProvider } from "@opencode/ui/context/file"
import { Button } from "@opencode/ui/button"
import { Show, createMemo, createSignal, type JSX } from "solid-js"
import { CURRENT_SESSION_ID, LAB_TIME } from "./current-session-fixtures"

export function CurrentSessionProviders(props: {
  document: SessionDocument
  /** The session's directory, which paths in the timeline are shown relative to. */
  directory?: string
  /** The location's resolved feature flags, as the app passes them. */
  flags?: Readonly<Record<string, boolean>>
  readMedia?: ReadMediaUrlFn
  turnDiff?: TurnDiffSource
  mcpApp?: McpAppSource
  children: JSX.Element
}) {
  return (
    <DataProvider
      directory={props.directory ?? "C:/workspaces/opencode"}
      sessionID={props.document.sessionID}
      flags={props.flags}
      readMedia={props.readMedia}
      mcpApp={props.mcpApp}
      data={{
        agent: [
          { name: "build", color: "blue" },
          { name: "review", color: "purple" },
          { name: "test", color: "green" },
        ],
        provider: {
          all: new Map<string, { models: Record<string, { name: string }> }>([
            [
              "anthropic",
              {
                models: {
                  "claude-sonnet-4": { name: "Claude Sonnet 4" },
                  "claude-opus-5-5": { name: "Claude Opus 5.5" },
                },
              },
            ],
            [
              "company-gateway",
              {
                models: {
                  "fast-nano": { name: "GPT-5.4 nano" },
                  "long-context": { name: "Company Gateway Extra Long Context Model for Narrow Timeline Layouts" },
                },
              },
            ],
          ]),
          connected: ["anthropic", "company-gateway"],
          default: { anthropic: "claude-sonnet-4" },
        },
        session: [
          {
            id: CURRENT_SESSION_ID,
            title: "Current Session UI",
            time: { created: LAB_TIME, updated: LAB_TIME + 300_000 },
          },
          {
            id: "session_child_review",
            parentID: CURRENT_SESSION_ID,
            title: "Review current Session fixtures",
            time: { created: LAB_TIME + 71_000, updated: LAB_TIME + 72_000 },
          },
          {
            id: "session_child_tests",
            parentID: CURRENT_SESSION_ID,
            title: "Check the Storybook scenarios",
            time: { created: LAB_TIME + 73_000, updated: LAB_TIME + 74_000 },
          },
        ],
        session_status: {
          [CURRENT_SESSION_ID]: props.document.status,
          session_child_review: { type: "idle" },
          session_child_tests: { type: "busy" },
        },
        session_diff: { [CURRENT_SESSION_ID]: props.document.diffs },
      }}
      turnDiff={props.turnDiff ?? { state: () => ({ status: "ready", diffs: props.document.diffs }), load: () => {} }}
    >
      <FileComponentProvider component={File}>{props.children}</FileComponentProvider>
    </DataProvider>
  )
}

export function CurrentSessionTimelineLab(props: {
  title: string
  description: string
  document: SessionDocument
  presentation?: Record<string, SessionUserPresentation | undefined>
  width?: string
  shellToolDefaultOpen?: boolean
  editToolDefaultOpen?: boolean
  turnDiffs?: boolean
  turnDiff?: TurnDiffSource
  readMedia?: ReadMediaUrlFn
  timelineDetail?: TimelineDetail
  timeline?: (document: SessionDocument) => JSX.Element
}) {
  // Inline page documents rebuild their messages on every prop read, and the timeline projection keys text by identity.
  const document = createMemo(() => props.document)
  const [revision, setRevision] = createSignal(1)
  const [activity, setActivity] = createSignal("No local action")

  const actions = {
    openAttachment: (file) => {
      setActivity(`Opened ${file.name ?? file.mime}`)
    },
    revert: (input) => {
      setActivity(`Reverted to ${input.messageID}`)
    },
    fork: (input) => {
      setActivity(`Forked from ${input.messageID}`)
    },
  } satisfies SessionUserActions

  const reset = () => {
    setActivity("No local action")
    setRevision((value) => value + 1)
  }

  return (
    <section class="mx-auto flex w-full flex-col gap-4 p-6" style={{ "max-width": props.width ?? "840px" }}>
      <header class="flex items-start justify-between gap-4 border-b border-border-weak-base pb-3">
        <div class="min-w-0">
          <h1 class="text-16-medium text-text-strong">{props.title}</h1>
          <p class="mt-1 text-13-regular text-text-weak">{props.description}</p>
        </div>
        <Button size="small" variant="neutral" onClick={reset}>
          Reset
        </Button>
      </header>
      <div class="min-h-24 overflow-hidden rounded-lg border border-border-weak-base bg-background-base py-4">
        <Show when={revision()} keyed>
          {(revision) => (
            <div data-lab-revision={revision}>
              <CurrentSessionProviders document={document()} readMedia={props.readMedia} turnDiff={props.turnDiff}>
                <Show
                  when={props.timeline}
                  fallback={
                    <SessionTimeline
                      document={document()}
                      presentation={props.presentation}
                      actions={actions}
                      shellToolDefaultOpen={props.shellToolDefaultOpen}
                      editToolDefaultOpen={props.editToolDefaultOpen}
                      turnDiffs={props.turnDiffs}
                      timelineDetail={props.timelineDetail}
                    />
                  }
                >
                  {(timeline) => timeline()(document())}
                </Show>
              </CurrentSessionProviders>
            </div>
          )}
        </Show>
      </div>
      <output class="text-12-regular text-text-weak">Page action: {activity()}</output>
    </section>
  )
}

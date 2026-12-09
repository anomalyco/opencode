import type { ModelSelection } from "@/providers/models/selection"
import { Composer } from "@/composer/composer"
import type { ComposerModel } from "@/composer/model"
import { SessionHeaderActions } from "@/session/header/session-header-actions"
import {
  SessionComposerRegion,
  type SessionComposerRegionViewController,
} from "@/session/composer/session-composer-region"
import { SessionActivityChips, type SessionActivityItem } from "@/session/composer/activity-chips"
import { SessionComposerLane } from "@/session/composer/composer-lane"
import { SessionTodoPill } from "@/session/composer/todo-pill"
import type { Todo } from "@/session/composer/todos"
import { SettingsProvider } from "@/settings/model"
import { SubagentBar } from "@/session/composer/subagent-bar"
import { SessionPanelFrame, SessionRouteFrame } from "@/session/session-frame"
import type { FormInfo, PermissionRequest, SessionStatus } from "@opencode/client/promise"
import type { SessionDocument } from "@opencode/session-ui/document"
import type { McpAppSource } from "@opencode/session-ui/context"
import type { TimelineDetail } from "@opencode/session-ui/timeline/detail"
import { CurrentSessionProviders, LAB_MODEL } from "@opencode/session-ui/lab"
import { SessionTimeline } from "@opencode/session-ui/timeline"
import { createComposerEditor } from "@/composer/editor/interaction"
import type { ComposerPersistedState } from "@/composer/types"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query"
import { children, Show, type ComponentProps, type JSX } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import type { WebSearchRequestModel } from "./requests/websearch"

const modelReady = Object.assign(() => true, { promise: undefined }) satisfies ModelSelection["ready"]

const labComposerModel = {
  id: LAB_MODEL.id,
  providerID: LAB_MODEL.providerID,
  api: { id: LAB_MODEL.id, url: "https://api.anthropic.com", npm: "@ai-sdk/anthropic" },
  name: "Claude Sonnet 4",
  family: "claude-sonnet",
  capabilities: {
    temperature: true,
    reasoning: true,
    attachment: true,
    toolcall: true,
    input: { text: true, audio: false, image: true, video: false, pdf: true },
    output: { text: true, audio: false, image: false, video: false, pdf: false },
    interleaved: true,
  },
  cost: { input: 3, output: 15, cache: { read: 0.3, write: 3.75 } },
  limit: { context: 200_000, output: 64_000 },
  status: "active",
  options: {},
  headers: {},
  release_date: "2025-05-22",
  variants: { balanced: {} },
  provider: {
    id: LAB_MODEL.providerID,
    name: "Anthropic",
    source: "custom",
    env: [],
    options: {},
    models: {},
  },
  latest: true,
} satisfies NonNullable<ReturnType<ModelSelection["current"]>>

const modelSelection = {
  ready: modelReady,
  key: () => ({ providerID: labComposerModel.provider.id, modelID: labComposerModel.id }),
  current: () => labComposerModel,
  recent: () => [labComposerModel],
  favorite: { list: () => [], toggle() {} },
  list: () => [labComposerModel],
  cycle() {},
  set() {},
  visible: () => true,
  setVisibility() {},
  variant: {
    configured: () => LAB_MODEL.variant,
    current: () => LAB_MODEL.variant,
    list: () => [LAB_MODEL.variant],
    set() {},
    cycle() {},
  },
} satisfies ModelSelection

export type SessionPreviewProps = {
  title: string
  description: string
  document: SessionDocument
  draft?: string
  composerPreview?: (finish: (activity: string) => void) => JSX.Element
  request?:
    | { type: "permission"; value: PermissionRequest }
    | { type: "question" | "websearch" | "elicitation"; value: FormInfo }
  reviewOpened?: boolean
  child?: Omit<ComponentProps<typeof SubagentBar>, "onBack">
  activity?: {
    subagents: SessionActivityItem[]
    shells: SessionActivityItem[]
    shell?: ComponentProps<typeof SessionActivityChips>["shell"]
    onOpen?: (item: SessionActivityItem) => void
    onStop?: (item: SessionActivityItem) => Promise<boolean>
  }
  todos?: { items: Todo[]; open?: boolean }
  timelineDetail?: TimelineDetail
  /** Content for the side panel, shown beside the timeline while present. */
  side?: JSX.Element
  /** The location's feature flags, as the app passes them to the timeline. */
  flags?: Readonly<Record<string, boolean>>
  /** Shows MCP Apps' views, as the desktop app does. */
  mcpApp?: McpAppSource
}

export function SessionPreview(props: SessionPreviewProps) {
  const [state, setState] = createStore({ revision: 1 })
  const queryClient = new QueryClient({ defaultOptions: { mutations: { retry: false } } })

  return (
    <QueryClientProvider client={queryClient}>
      <Show when={state.revision} keyed>
        {(revision) => (
          <div data-lab-revision={revision}>
            <SessionSurfaceState
              {...props}
              request={
                props.request?.type === "question" || props.request?.type === "elicitation"
                  ? {
                      type: props.request.type,
                      value: { ...props.request.value, id: `${props.request.value.id}:${revision}` },
                    }
                  : props.request
              }
              onReset={() => setState("revision", (value) => value + 1)}
            />
          </div>
        )}
      </Show>
    </QueryClientProvider>
  )
}

export function createPromptController(input: {
  initial: string
  placeholder: string
  status: () => SessionStatus
  onActivity: (activity: string) => void
  onSubmit: (text: string) => void
  onStop: () => void
}) {
  const draft = createStore<ComposerPersistedState>({
    prompt: [{ type: "text", content: input.initial, start: 0, end: input.initial.length }],
    cursor: input.initial.length,
    model: { providerID: LAB_MODEL.providerID, modelID: LAB_MODEL.id, variant: LAB_MODEL.variant },
    context: { items: [] },
  })

  const interaction = createComposerEditor({
    store: draft,
    commands: () => [],
    context: () => [],
    searchContextFiles: () => [],
    view: {
      placeholder: () => input.placeholder,
      add: { onAttach: () => input.onActivity("Opened the local attachment picker") },
      submit: {
        stopping: () => false,
        working: () => input.status().type !== "idle",
        onSubmit: () => {
          const value = interaction.value().trim()

          if (!value) return
          input.onSubmit(value)
          draft[1]("prompt", [{ type: "text", content: "", start: 0, end: 0 }])
          draft[1]("cursor", 0)
        },
        onStop: input.onStop,
      },
      shell: {
        onOpen: () => input.onActivity("Changed the composer to shell mode"),
        onClose: () => input.onActivity("Changed the composer to prompt mode"),
      },
    },
  })

  return {
    controller: {
      ...interaction,
      model: { selection: modelSelection, providerName: labComposerModel.provider.name, paid: true, loading: false },
    } satisfies ComposerModel,
    setValue(value: string) {
      draft[1]("prompt", [{ type: "text", content: value, start: 0, end: value.length }])
      draft[1]("cursor", value.length)
    },
  }
}

function SessionSurfaceState(props: SessionPreviewProps & { onReset: () => void }) {
  const language = useLanguage()
  const side = children(() => props.side)

  const [state, setState] = createStore<{
    activity: string
    reviewOpened: boolean
    request: SessionPreviewProps["request"]
    searchProvider: string
    composerPreviewOpen: boolean
  }>({
    activity: "Ready",
    reviewOpened: props.reviewOpened ?? false,
    request: props.request,
    searchProvider: "random",
    composerPreviewOpen: !!props.composerPreview,
  })

  const prompt = createPromptController({
    initial: props.draft ?? "",
    placeholder: language.t(
      props.document.status.type === "idle"
        ? "ui.promptInput.placeholder.normal"
        : "ui.promptInput.placeholder.followUp",
      { slash: "/", at: "@" },
    ),
    status: () => props.document.status,
    onActivity: (activity) => setState("activity", activity),
    onSubmit: (text) => setState("activity", `Submitted locally: ${text}`),
    onStop: () => setState("activity", "Requested a local stop"),
  })

  const region = {
    state: {
      questionRequest: () => (state.request?.type === "question" ? state.request.value : undefined),
      elicitationRequest: () => (state.request?.type === "elicitation" ? state.request.value : undefined),
      websearch: {
        request: () => (state.request?.type === "websearch" ? state.request.value : undefined),
        options: () => [
          { value: "exa", label: "Exa" },
          { value: "parallel", label: "Parallel" },
          { value: "tavily", label: "Tavily" },
        ],
        selected: () => state.searchProvider,
        specific: () => false,
        loading: () => false,
        loadFailed: () => false,
        failed: () => false,
        optionUnavailable: () => false,
        sending: () => false,
        connected: () => true,
        select: (value) => setState("searchProvider", value),
        retry() {},
        submit: async (value) => {
          setState("request", undefined)
          setState("activity", `Web search selection (local only): ${value}`)
        },
      } satisfies WebSearchRequestModel,
      permissionRequest: () => (state.request?.type === "permission" ? state.request.value : undefined),
      permissionResponding: () => false,
      decide: (response) => {
        setState("request", undefined)
        setState("activity", `Permission response: ${response}`)
      },
      blocked: () => state.request !== undefined,
    },
    centered: () => true,
    onResponseSubmit: () => {
      setState("request", undefined)
      setState("activity", "Submitted the answer locally")
    },
    setDockRef() {},
    child: () => !!props.child,
    showComposer: () => true,
  } satisfies SessionComposerRegionViewController

  // Contain the composer region's z-index as the app's session chat panel does, so portaled menus open above it.
  return (
    <div class="mx-auto h-screen min-h-[640px] w-full max-w-[1440px] isolate">
      <SessionRouteFrame padded>
        <SessionPanelFrame raised>
          <main class="flex min-h-0 flex-1 flex-col">
            <SessionSurfaceHeader
              title={props.title}
              description={props.description}
              reviewVisible
              reviewOpened={state.reviewOpened}
              onReviewToggle={() => setState("reviewOpened", (value) => !value)}
              onReset={props.onReset}
            />
            <CurrentSessionProviders document={props.document} flags={props.flags} mcpApp={props.mcpApp}>
              <div class="flex min-h-0 flex-1">
                <section
                  classList={{
                    "min-w-0 flex-1 flex-col bg-v2-background-bg-base": true,
                    flex: !state.reviewOpened,
                    "hidden md:flex": state.reviewOpened,
                  }}
                >
                  {/* The padding is inside the scroller, so a tall dock below can shrink the timeline to nothing. */}
                  <div data-slot="lab-timeline" class="min-h-0 flex-1 overflow-y-auto">
                    <div class="py-6">
                      <SessionTimeline
                        document={props.document}
                        timelineDetail={props.timelineDetail}
                        editToolDefaultOpen
                        shellToolDefaultOpen
                        class="mx-auto w-full max-w-[840px]"
                      />
                    </div>
                  </div>
                  <SessionComposerRegion
                    controller={region}
                    subagent={
                      <Show when={props.child}>
                        {(child) => (
                          <SubagentBar
                            {...child()}
                            onBack={() => setState("activity", "Opened the parent Session locally")}
                          />
                        )}
                      </Show>
                    }
                    above={
                      <SettingsProvider>
                        <SessionComposerLane>
                          <SessionActivityChips
                            subagents={props.activity?.subagents ?? []}
                            shells={props.activity?.shells ?? []}
                            onOpen={(item) =>
                              props.activity?.onOpen
                                ? props.activity.onOpen(item)
                                : setState("activity", `Opened ${item.label ?? item.key}`)
                            }
                            shell={props.activity?.shell ?? labShell}
                            onStop={(item) => {
                              if (props.activity?.onStop) return props.activity.onStop(item)
                              setState("activity", `Stopped ${item.label ?? item.key}`)

                              return Promise.resolve(true)
                            }}
                            // The page's only editor is its composer.
                            onEmpty={() => document.querySelector<HTMLElement>('[contenteditable="true"]')?.focus()}
                          />
                          <Show when={props.todos} keyed>
                            {(todos) => <SessionTodoPill todos={todos.items} defaultOpen={todos.open} />}
                          </Show>
                        </SessionComposerLane>
                      </SettingsProvider>
                    }
                    composer={
                      <Show
                        when={state.composerPreviewOpen && props.composerPreview}
                        fallback={
                          <SettingsProvider>
                            <Composer model={prompt.controller} borderUnderlay />
                          </SettingsProvider>
                        }
                      >
                        {(preview) =>
                          preview()((activity) => {
                            setState("activity", activity)
                            setState("composerPreviewOpen", false)
                            queueMicrotask(() => prompt.controller.restoreFocus())
                          })
                        }
                      </Show>
                    }
                  />
                </section>
                <Show when={side()}>
                  <aside class="flex w-[400px] min-w-0 flex-none flex-col border-l border-v2-border-border-base">
                    {side()}
                  </aside>
                </Show>
                <Show when={!side() && state.reviewOpened}>
                  <aside
                    id="review-panel"
                    class="min-w-0 flex-1 flex flex-col gap-2 border-l border-v2-border-border-base md:max-w-[52%]"
                  >
                    <div class="min-h-0 flex-1" />
                  </aside>
                </Show>
              </div>
            </CurrentSessionProviders>
            <output class="sr-only" aria-live="polite">
              {state.activity}
            </output>
          </main>
        </SessionPanelFrame>
      </SessionRouteFrame>
    </div>
  )
}

function SessionSurfaceHeader(props: {
  title: string
  description: string
  reviewVisible: boolean
  reviewOpened: boolean
  onReviewToggle: () => void
  onReset: () => void
}) {
  const language = useLanguage()

  return (
    <header class="flex min-h-14 shrink-0 items-center justify-between gap-4 border-b border-v2-border-border-base px-4 py-2">
      <div class="flex min-w-0 items-center gap-3">
        <span class="flex size-8 shrink-0 items-center justify-center rounded-md bg-background-stronger text-icon-base">
          <Icon name="folder" />
        </span>
        <div class="min-w-0">
          <h1 class="truncate text-14-medium text-text-strong">{props.title}</h1>
          <p class="truncate text-12-regular text-text-weak">{props.description}</p>
        </div>
      </div>
      <div class="flex shrink-0 items-center gap-2">
        <SessionHeaderActions
          state={{
            reviewLabel: language.t("command.review.toggle"),
            reviewKeybind: [],
            reviewVisible: props.reviewVisible,
            reviewOpened: props.reviewOpened,
            onReviewToggle: props.onReviewToggle,
          }}
        />
        <Button size="small" variant="neutral" onClick={props.onReset}>
          {language.t("common.reset")}
        </Button>
      </div>
    </header>
  )
}

// Background shells in pages print a fixed transcript and report a clean exit once they leave the list.
const labShell: ComponentProps<typeof SessionActivityChips>["shell"] = {
  directory: "/lab",
  output: (input) => {
    const output = `$ ${input.id}\nReady.\n`
    const cursor = input.cursor ?? 0

    return Promise.resolve({
      location: { directory: "/lab" },
      data: { output: output.slice(cursor), cursor: output.length, size: output.length, truncated: false },
    })
  },
  ended: () => Promise.resolve({ status: "exited", exit: 0 }),
}

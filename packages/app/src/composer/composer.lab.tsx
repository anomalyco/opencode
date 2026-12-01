import { Show, createEffect, createMemo, on, onCleanup, onMount, type JSX } from "solid-js"
import { createStore } from "solid-js/store"
import type { ModelSelection } from "@/providers/models/selection"
import type { ModelBadge } from "@/usage/limits"
import { STORY_MODEL, emptySessionDocument, pendingAndQueuedDocument } from "@opencode/session-ui/storybook"
import { Composer } from "./composer"
import type { ComposerModel } from "./model"
import { createComposerEditor } from "./editor/interaction"
import type { ComposerHistory, ComposerPersistedState, ComposerSuggestion } from "./types"
import { buildPromptRequest } from "./request"
import { promptLength } from "./prompt-parts"
import { SessionPreview } from "@/session/story-model"
import { Skill } from "@opencode/schema/skill"
import { resolveSessionComposerSelection } from "@/session/composer/selection"
import { useSettings } from "@/settings/model"
import { PROMPT_KEYBINDS } from "./keybinds"

const pixel = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="

const selectedModel = {
  id: STORY_MODEL.id,
  providerID: STORY_MODEL.providerID,
  api: { id: STORY_MODEL.id, url: "https://api.anthropic.com", npm: "@ai-sdk/anthropic" },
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
  variants: { balanced: {}, high: {} },
  provider: {
    id: STORY_MODEL.providerID,
    name: "Anthropic",
    source: "custom",
    env: [],
    options: {},
    models: {},
  },
  latest: true,
} satisfies NonNullable<ReturnType<ModelSelection["current"]>>

function ComposerStory(props: {
  prompt?: ComposerPersistedState["prompt"]
  comments?: ComposerPersistedState["context"]["items"]
  working?: boolean
  stopping?: boolean
  sending?: boolean
  suggestions?: "command" | "context" | "none"
  failure?: boolean
  label?: string
  inspectRequest?: boolean
  continueOnStop?: boolean
  longLabels?: boolean
  alternate?: "none" | "queue" | "steer"
  manySuggestions?: boolean
  history?: boolean
  many?: boolean
  badge?: ModelBadge
  /** File search waits for the story's "Return files" button, like a slow server. */
  fileSearch?: boolean
  suggestionBoundary?: () => HTMLElement | undefined
}) {
  const [fileSearch, setFileSearch] = createStore<{ pending?: string }>({})
  let returnFiles: (() => void) | undefined

  const [draft, setDraft] = createStore<ComposerPersistedState>({
    prompt: props.prompt ?? [{ type: "text", content: "", start: 0, end: 0 }],
    cursor: props.prompt ? promptLength(props.prompt) : 0,
    model: { providerID: STORY_MODEL.providerID, modelID: STORY_MODEL.id, variant: STORY_MODEL.variant },
    context: { items: props.comments ?? [] },
  })

  const [story, setStory] = createStore({
    activity: props.label ?? "Ready",
    variant: STORY_MODEL.variant,
  })

  const modelOption = createMemo(() => ({
    ...selectedModel,
    name: props.longLabels ? "Claude Sonnet with an unusually long model name" : selectedModel.name,
  }))

  const modelSelection = {
    ready: Object.assign(() => true, { promise: undefined }),
    key: () => ({ providerID: modelOption().provider.id, modelID: modelOption().id }),
    current: () => modelOption(),
    recent: () => [modelOption()],
    favorite: { list: () => [], toggle() {} },
    list: () => [modelOption()],
    cycle() {},
    set() {},
    visible: () => true,
    setVisibility() {},
    variant: {
      configured: () => STORY_MODEL.variant,
      current: () => story.variant,
      list: () => ["balanced", "high"],
      set: (variant: string | undefined) => setStory("variant", variant ?? "balanced"),
      cycle() {},
    },
  } satisfies ModelSelection

  const commands: ComposerSuggestion[] = [
    { id: "command.test", kind: "command", label: "/test", trigger: "test", title: "Run tests" },
    { id: "command.review", kind: "command", label: "/review", trigger: "review", title: "Review changes" },
    ...(props.manySuggestions
      ? Array.from({ length: 12 }, (_, index) => ({
          id: `command.example-${index}`,
          kind: "command" as const,
          label: `/example-${index}`,
          trigger: `example-${index}`,
          title: `Run example ${index}`,
        }))
      : []),
  ]

  const context: ComposerSuggestion[] = [
    {
      id: "file:src/app.tsx",
      kind: "file",
      label: "src/app.tsx",
      path: "src/app.tsx",
      mention: { type: "file", path: "src/app.tsx", content: "@src/app.tsx", start: 0, end: 0 },
    },
    {
      id: "agent:review",
      kind: "agent",
      label: "@review",
      mention: { type: "agent", name: "review", content: "@review", start: 0, end: 0 },
    },
    {
      id: "skill:effect",
      kind: "skill",
      label: "@effect",
      description: "Build Effect applications",
      mention: {
        type: "skill",
        id: Skill.ID.make("effect"),
        name: Skill.Name.make("Effect"),
        content: "@effect",
        start: 0,
        end: 0,
      },
    },
  ]

  const editor = createComposerEditor({
    store: [draft, setDraft],
    commands: () => commands,
    context: () => context,
    searchContextFiles: (query, signal) => {
      if (!props.fileSearch) return []

      return new Promise<ComposerSuggestion[]>((resolve) => {
        returnFiles = () => resolve(query.includes("z") ? [] : storyFiles(query))
        setFileSearch("pending", query)
        signal?.addEventListener("abort", () => setFileSearch("pending", undefined), { once: true })
      })
    },
    get history(): ComposerHistory | undefined {
      if (!props.history && !props.many) return undefined

      return {
        entries: (mode) =>
          mode === "shell"
            ? [{ prompt: text("bun typecheck") }]
            : [
                { prompt: text("Explain the latest changes") },
                {
                  prompt: [
                    ...text("Review the composer layout\nKeep keyboard navigation accessible"),
                    {
                      type: "path",
                      id: "history-layout",
                      filename: "layout.png",
                      mime: "image/png",
                      path: "C:/shots/layout.png",
                    },
                  ],
                  metadata: "review",
                },
                { prompt: text("Run the focused tests") },
                ...(props.many
                  ? Array.from({ length: 16 }, (_, index) => ({ prompt: text(`Earlier prompt ${index + 1}`) }))
                  : []),
              ],
        add() {},
        capture: () => (draft.context.items.some((item) => item.key === "history-comment") ? "review" : undefined),
        restore: (metadata) =>
          setDraft(
            "context",
            "items",
            metadata === "review"
              ? [
                  {
                    type: "file",
                    key: "history-comment",
                    path: "src/composer.tsx",
                    selection: { startLine: 12, startChar: 0, endLine: 14, endChar: 0 },
                    comment: "Keep the search separate from the draft",
                  },
                ]
              : [],
          ),
      }
    },
    readImage: async () => pixel,
    view: {
      placeholder: () => "Ask anything, / for commands, @ for context...",
      agent: {
        options: () => [
          { id: "build", label: props.longLabels ? "Build agent with an unusually long name" : "build" },
          { id: "review", label: "review" },
        ],
        current: () => "build",
        onSelect: (agent) => setStory("activity", `Selected ${agent}`),
      },
      variant: {
        options: () => [
          { id: "default", label: "default" },
          { id: "balanced", label: props.longLabels ? "Balanced reasoning with an extended label" : "balanced" },
          { id: "high", label: "high" },
        ],
        current: () => story.variant,
        onSelect: (variant) => setStory("variant", variant),
      },
      submit: {
        stopping: () => !!props.stopping,
        working: () => !!props.working,
        busy: () => !!props.sending,
        get queue() {
          const alternate = props.alternate

          if (!alternate || alternate === "none") return undefined

          return {
            count: () => 0,
            delivery: () => (alternate === "queue" ? "steer" : "queue"),
            alternate: () => alternate,
            editing: () => undefined,
            confirmEdit() {},
            undoing: () => false,
            cancelEdit() {},
            editFirst: () => false,
            first() {},
            steerFirst() {},
          }
        },
        onSubmit: () => {
          const value = draft.prompt.map((part) => ("content" in part ? part.content : `[${part.filename}]`)).join("")

          const request = props.inspectRequest
            ? buildPromptRequest({
                prompt: draft.prompt,
                context: draft.context.items,
                images: [],
                text: value,
                sessionDirectory: "C:/repo",
              })
            : undefined

          setDraft("prompt", [{ type: "text", content: "", start: 0, end: 0 }])
          setDraft("cursor", 0)

          if (props.failure) {
            setDraft("prompt", props.prompt ?? [{ type: "text", content: "", start: 0, end: 0 }])
            setStory("activity", "Submission failed; draft restored")

            return
          }

          setStory(
            "activity",
            request
              ? JSON.stringify({ files: request.files, agents: request.agents, skills: request.skills })
              : `Submitted: ${value}`,
          )
        },
        onStop: () => setStory("activity", props.continueOnStop ? "POST /interrupt · resume: true" : "Stop requested"),
      },
    },
  })

  const model = {
    ...editor,
    model: {
      selection: modelSelection,
      paid: true,
      loading: false,
      get badge() {
        return props.badge
      },
    },
  } satisfies ComposerModel

  const suggest = (kind: typeof props.suggestions) => {
    if (kind === "command") return model.openCommands()

    if (kind === "context") return model.openContext()

    model.dispatch({ type: "popover.close" })
  }

  onMount(() => {
    if (props.suggestions === "command" || props.suggestions === "context") suggest(props.suggestions)
  })

  // The Lab keeps this story mounted across states that differ only in args, so the composer follows them
  // in place and its own transitions play. The prompt is compared by value: the lab updates its args store in place.
  // One effect, so the prompt lands before the suggestions open on it: an empty draft opens them inline, typing the
  // trigger, so a change of either starts over from the state's prompt.
  createEffect(
    on(
      () => [JSON.stringify(props.prompt ?? null), props.suggestions] as const,
      ([json, kind]) => {
        const prompt: ComposerPersistedState["prompt"] = JSON.parse(json) ?? text("")

        setDraft({ prompt, cursor: promptLength(prompt) })
        suggest(kind)
      },
      { defer: true },
    ),
  )
  createEffect(
    on(
      () => props.label,
      (label) => setStory("activity", label ?? "Ready"),
      { defer: true },
    ),
  )

  return (
    <div
      class="mx-auto flex min-h-80 w-full max-w-200 flex-col justify-end gap-3 rounded-xl bg-v2-background-bg-deep p-6"
      style={{ "min-height": props.many ? "512px" : undefined }}
    >
      <output class="text-12-regular text-text-weak" aria-live="polite">
        {story.activity}
      </output>
      <Composer model={model} borderUnderlay suggestionBoundary={props.suggestionBoundary} />
      <Show when={props.fileSearch}>
        <button
          type="button"
          class="self-start text-12-regular text-text-weak"
          disabled={!fileSearch.pending}
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => {
            setFileSearch("pending", undefined)
            returnFiles?.()
          }}
        >
          {fileSearch.pending === undefined ? "No file search pending" : `Return files for ${fileSearch.pending}`}
        </button>
      </Show>
    </div>
  )
}

const text = (content: string): ComposerPersistedState["prompt"] => [
  { type: "text", content, start: 0, end: content.length },
]

const storyFiles = (query: string): ComposerSuggestion[] =>
  ["plan.md", "notes.md", "capture.ts", "corpus.ts", "cursor.png", "claude.png"].map((name) => {
    const path = `${query}/${name}`

    return {
      id: `file:${path}`,
      kind: "file",
      label: path,
      path,
      mention: { type: "file", path, content: `@${path}`, start: 0, end: 0 },
    }
  })

type FlowArgs = {
  prompt?: ComposerPersistedState["prompt"]
  working: boolean
  stopping: boolean
  failure: boolean
  sending: boolean
  label: string
  suggestions: "command" | "context" | "none"
  alternate: "none" | "queue" | "steer"
  many: boolean
  badge?: ModelBadge
}

export default {
  title: "OpenCode/Composer/Flow",
  component: Composer,
  parameters: { layout: "centered" },
  // States that only change the composer's props share this render, so moving between them keeps one composer.
  args: {
    working: false,
    stopping: false,
    failure: false,
    sending: false,
    label: "Ready",
    suggestions: "none",
    alternate: "none",
    many: false,
  },
  argTypes: {
    suggestions: { control: "select", options: ["none", "command", "context"] },
    alternate: { control: "select", options: ["none", "queue", "steer"] },
  },
  render: (args: FlowArgs) => <ComposerStory {...args} />,
}

export const EmptyDraft = {}

export const ConfigurableShortcuts = {
  render: () => {
    const settings = useSettings()

    const original = {
      submit: settings.keybinds.get(PROMPT_KEYBINDS.submit.id),
      newline: settings.keybinds.get(PROMPT_KEYBINDS.newline.id),
    }

    onCleanup(() => {
      for (const action of ["submit", "newline"] as const) {
        const value = original[action]

        if (value === undefined) settings.keybinds.reset(PROMPT_KEYBINDS[action].id)

        if (value !== undefined) settings.keybinds.set(PROMPT_KEYBINDS[action].id, value)
      }
    })

    return (
      <div>
        <button
          onClick={() => {
            settings.keybinds.reset(PROMPT_KEYBINDS.submit.id)
            settings.keybinds.reset(PROMPT_KEYBINDS.newline.id)
          }}
        >
          Default shortcuts
        </button>
        <button
          onClick={() => {
            settings.keybinds.set(PROMPT_KEYBINDS.submit.id, "ctrl+enter")
            settings.keybinds.set(PROMPT_KEYBINDS.newline.id, "enter")
          }}
        >
          Enter for newline
        </button>
        <button
          onClick={() => {
            settings.keybinds.set(PROMPT_KEYBINDS.submit.id, "none")
            settings.keybinds.set(PROMPT_KEYBINDS.newline.id, "none")
          }}
        >
          Disable shortcuts
        </button>
        <ComposerStory prompt={text("Explain this change")} />
      </div>
    )
  },
}

export const PromptHistory = {
  args: { many: false },
  render: (args: FlowArgs) => (
    <div class="w-[min(640px,calc(100vw-32px))]">
      <ComposerStory {...args} history />
    </div>
  ),
}

export const FreeModel = { args: { badge: { kind: "free" } } }

export const LowBudget = { args: { badge: { kind: "left", left: 2.5, danger: false } } }

export const AlmostOut = { args: { badge: { kind: "left", left: 0.5, danger: true } } }

export const TextDraft = { args: { prompt: text("Explain this change") } }

export const MultilineDraft = { args: { prompt: text("Review the implementation\nThen run the focused tests") } }

export const MixedAttachments = {
  render: (args: FlowArgs) => (
    <ComposerStory
      {...args}
      prompt={[
        { type: "text", content: "Review ", start: 0, end: 7 },
        { type: "file", path: "src/app.tsx", content: "@src/app.tsx", start: 7, end: 19 },
        { type: "text", content: " with ", start: 19, end: 25 },
        { type: "agent", name: "review", content: "@review", start: 25, end: 32 },
        { type: "text", content: " and ", start: 32, end: 37 },
        {
          type: "skill",
          id: Skill.ID.make("effect"),
          name: Skill.Name.make("Effect"),
          content: "@effect",
          start: 37,
          end: 44,
        },
        {
          type: "image",
          id: "image-story",
          filename: "layout.png",
          mime: "image/png",
          blob: { id: "image-story", url: pixel },
        },
        {
          type: "path",
          id: "path-image-story",
          filename: "screenshot.png",
          mime: "image/png",
          path: "C:/shots/screenshot.png",
        },
      ]}
      comments={[
        {
          type: "file",
          key: "comment:src/app.tsx",
          path: "src/app.tsx",
          selection: { startLine: 12, startChar: 0, endLine: 14, endChar: 0 },
          comment: "Keep the normal flow flat",
        },
      ]}
    />
  ),
}

export const BrowserElementComment = {
  render: (args: FlowArgs) => (
    <ComposerStory
      {...args}
      prompt={text("Tidy up the settings page")}
      comments={[
        {
          type: "note",
          key: "note:story:c=save",
          origin: "story",
          label: "button.btn.primary",
          icon: "select-element",
          subject:
            'the "button.btn.primary" element in browser tab tab_00000000-0000-4000-8000-000000000000 at http://localhost:5173/settings (role button; accessible name "Save changes"; selector "#settings > form > button.btn.primary")',
          comment: "Match the secondary button height",
          commentID: "save",
        },
        {
          type: "file",
          key: "comment:src/app.tsx",
          path: "src/app.tsx",
          selection: { startLine: 12, startChar: 0, endLine: 14, endChar: 0 },
          comment: "Keep the normal flow flat",
        },
      ]}
    />
  ),
}

export const ModelAndVariant = { args: { prompt: text("Compare both variants") } }

export const SlashSuggestions = { args: { suggestions: "command" } }

export const ContextSuggestions = { args: { suggestions: "context" } }

export const SlowFileSearch = { render: (args: FlowArgs) => <ComposerStory {...args} fileSearch /> }

function ConstrainedCommandSuggestionsStory(props: FlowArgs) {
  let boundary: HTMLDivElement | undefined

  return (
    <div class="mx-auto w-full max-w-200">
      <div ref={boundary} data-slot="composer-suggestion-boundary-story" class="h-60" />
      <ComposerStory {...props} manySuggestions suggestionBoundary={() => boundary} />
    </div>
  )
}

export const ConstrainedCommandSuggestions = {
  args: { suggestions: "command" },
  render: (args: FlowArgs) => <ConstrainedCommandSuggestionsStory {...args} />,
}

export const DetachedCommandSuggestionBoundary = {
  args: { suggestions: "command" },
  render: (args: FlowArgs) => {
    const detached = document.createElement("div")

    return <ComposerStory {...args} manySuggestions suggestionBoundary={() => detached} />
  },
}

export const RunningAndStopping = { args: { working: true, stopping: true, label: "Session is running" } }

export const SteeringFollowUp = { args: { prompt: text("Use this correction at the next boundary"), working: true } }

export const FailedSubmissionRestoration = { args: { prompt: text("Preserve this draft on failure"), failure: true } }

export const Sending = { args: { prompt: text("Run the focused tests"), sending: true } }

export const NewSessionFirstPrompt = {
  args: { prompt: text("Create the Session and implement the change"), label: "New Session draft" },
}

export const ActiveSessionFollowUp = {
  args: { prompt: text("Now add focused coverage"), label: "Active Session follow-up" },
}

export const RightToLeft = {
  globals: { direction: "rtl" },
  args: { prompt: text("راجع src/app.tsx ثم شغّل bun test") },
}

export const NarrowLayout = {
  parameters: { viewport: { defaultViewport: "mobile1" } },
  args: { prompt: text("Verify the narrow Composer") },
  render: (args: FlowArgs) => (
    <div class="w-[340px]">
      <ComposerStory {...args} />
    </div>
  ),
}

export const ToolbarOverflow = {
  args: { alternate: "queue", working: true, prompt: text("Keep all controls reachable when the toolbar overflows") },
  render: (args: FlowArgs) => (
    <div class="w-[min(420px,calc(100vw-80px))]">
      <ComposerStory {...args} longLabels />
    </div>
  ),
}

export const DemoFirstClassSkillIDs = {
  name: "Demo: First-class skill IDs",
  args: { suggestions: "context", label: "Select a skill from the context menu" },
  render: (args: FlowArgs) => (
    <DemoFrame
      title="First-class skill IDs"
      description="Choose @effect, then Send. The output shows the durable skill ID sent to the prompt API."
    >
      <ComposerStory {...args} inspectRequest />
    </DemoFrame>
  ),
}

export const DemoStructuredCustomCommand = {
  name: "Demo: Structured custom command",
  render: (args: FlowArgs) => (
    <DemoFrame
      title="Structured custom-command input"
      description="Send the draft. Files, agents, and skills remain structured instead of becoming plain command text."
    >
      <ComposerStory
        {...args}
        inspectRequest
        prompt={[
          { type: "text", content: "/review ", start: 0, end: 8 },
          { type: "file", path: "src/app.tsx", content: "@src/app.tsx", start: 8, end: 20 },
          { type: "text", content: " ", start: 20, end: 21 },
          { type: "agent", name: "review", content: "@review", start: 21, end: 28 },
          { type: "text", content: " ", start: 28, end: 29 },
          {
            type: "skill",
            id: Skill.ID.make("effect"),
            name: Skill.Name.make("Effect"),
            content: "@effect",
            start: 29,
            end: 36,
          },
        ]}
      />
    </DemoFrame>
  ),
}

export const DemoPendingInboxHydration = {
  name: "Demo: Pending inbox hydration",
  render: () => <PendingInboxDemo />,
}

export const DemoServerOwnedExecutionStatus = {
  name: "Demo: Server-owned execution status",
  render: () => <ServerStatusDemo />,
}

export const DemoDurableSelectionPrecedence = {
  name: "Demo: Durable selection precedence",
  args: { label: "Composer is ready", prompt: text("Continue with the resolved Session selection") },
  render: (args: FlowArgs) => <SelectionPrecedenceDemo {...args} />,
}

export const DemoContinueOnStop = {
  name: "Demo: Continue on Stop",
  args: { working: true, stopping: true, label: "Session execution is running" },
  render: (args: FlowArgs) => (
    <DemoFrame
      title="Continue admitted work after Stop"
      description="Press Stop. The output shows the interrupt request used by the active Session adapter."
    >
      <ComposerStory {...args} continueOnStop />
    </DemoFrame>
  ),
}

function DemoFrame(props: { title: string; description: string; children: JSX.Element }) {
  return (
    <section class="flex w-[min(920px,calc(100vw-32px))] flex-col gap-3 rounded-xl bg-v2-background-bg-deep p-4">
      <div class="flex flex-col gap-1">
        <h2 class="text-16-medium text-text-strong">{props.title}</h2>
        <p class="text-13-regular text-text-weak">{props.description}</p>
      </div>
      {props.children}
    </section>
  )
}

function PendingInboxDemo() {
  const [store, setStore] = createStore({ hydrated: false })

  return (
    <DemoFrame
      title="Active pending-inbox hydration"
      description="Toggle hydration to simulate the active Session loading durable pending inbox rows with its messages."
    >
      <div class="flex flex-col gap-3">
        <button
          type="button"
          class="self-start rounded-md bg-background-base px-3 py-2 text-13-medium text-text-strong"
          onClick={() => setStore("hydrated", (value) => !value)}
        >
          {store.hydrated ? "Clear pending data" : "Hydrate pending data"}
        </button>
        <Show
          when={store.hydrated}
          fallback={<SessionPreview title="Pending inbox" description="Not hydrated" document={emptySessionDocument} />}
        >
          <SessionPreview
            title="Pending inbox"
            description="Hydrated from Client Data"
            document={pendingAndQueuedDocument}
          />
        </Show>
      </div>
    </DemoFrame>
  )
}

function ServerStatusDemo() {
  const [store, setStore] = createStore({ running: false, activity: "Idle from server projection" })

  const document = createMemo(() => ({
    ...emptySessionDocument,
    status: store.running ? ({ type: "busy" } as const) : ({ type: "idle" } as const),
  }))

  return (
    <DemoFrame
      title="Server-owned execution status"
      description="Submitting does not force running or idle. Only the simulated execution event changes status."
    >
      <div class="flex flex-col gap-3">
        <div class="flex gap-2">
          <button
            type="button"
            class="rounded-md bg-background-base px-3 py-2 text-13-medium text-text-strong"
            onClick={() => setStore("activity", "Prompt admitted; status unchanged")}
          >
            Admit prompt
          </button>
          <button
            type="button"
            class="rounded-md bg-background-base px-3 py-2 text-13-medium text-text-strong"
            onClick={() => {
              setStore("running", (value) => !value)
              setStore("activity", store.running ? "execution.started" : "execution.succeeded")
            }}
          >
            Toggle execution event
          </button>
        </div>
        <output class="text-12-regular text-text-weak">{store.activity}</output>
        <SessionPreview title="Execution status" description={store.activity} document={document()} />
      </div>
    </DemoFrame>
  )
}

function SelectionPrecedenceDemo(props: FlowArgs) {
  const [store, setStore] = createStore({ durable: true })

  const selection = createMemo(() =>
    resolveSessionComposerSelection(
      store.durable ? { agent: "build", model: { id: "claude-sonnet-4", providerID: "anthropic" } } : undefined,
      { agent: "review", model: { modelID: "gpt-5", providerID: "openai" } },
    ),
  )

  return (
    <DemoFrame
      title="Durable Session selection precedence"
      description="The current Session model wins over historical message metadata. Clear it to see the history fallback."
    >
      <div class="flex flex-col gap-3">
        <div class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-13-regular">
          <span class="text-text-weak">SessionInfo.model</span>
          <strong class="text-text-strong">{store.durable ? "anthropic/claude-sonnet-4" : "Unavailable"}</strong>
          <span class="text-text-weak">Last message metadata</span>
          <strong class="text-text-strong">openai/gpt-5</strong>
          <span class="text-text-weak">Resolved selection</span>
          <strong class="text-text-strong">
            {selection().model ? `${selection().model?.providerID}/${selection().model?.modelID}` : "Unavailable"}
          </strong>
        </div>
        <button
          type="button"
          class="self-start rounded-md bg-background-base px-3 py-2 text-13-medium text-text-strong"
          onClick={() => setStore("durable", (value) => !value)}
        >
          {store.durable ? "Remove durable Session state" : "Restore durable Session state"}
        </button>
        <ComposerStory {...props} />
      </div>
    </DemoFrame>
  )
}

// Current Session tool presentation grouped by visual family.
import {
  type Accessor,
  Component,
  batch,
  createComputed,
  createEffect,
  createMemo,
  createSignal,
  createContext,
  createUniqueId,
  For,
  Match,
  onCleanup,
  onMount,
  Show,
  Switch,
  Index,
  on,
  untrack,
  useContext,
  type JSX,
} from "solid-js"
import { createStore } from "solid-js/store"
import { createResizeObserver } from "@solid-primitives/resize-observer"
import { Effect, Option, Schema } from "effect"
import { createTwoFilesPatch, diffLines } from "diff"
import { Dynamic } from "solid-js/web"
import { type SessionSummary, useData } from "../context"
import { useFileComponent } from "@opencode/ui/context/file"
import { type UiI18n, useI18n } from "@opencode/ui/context/i18n"
import { BasicTool, GenericTool } from "../components/basic-tool"
import { createDisclosure } from "../components/disclosure"
import { FileIcon } from "@opencode/ui/file-icon"
import { Icon } from "@opencode/ui/icon"
import { ToolErrorCard } from "../components/tool-error-card"
import { DiffChanges } from "@opencode/ui/diff-changes"
import { Markdown } from "../components/markdown"
import { createMarkdownImages } from "../components/markdown-image"
import { createImagePreview } from "../components/image-preview"
import { useMarkdown } from "../context/markdown"
import { getDirectory, getFilename } from "@opencode/util/path"
import { checksum } from "@opencode/util/encode"
import { formatExecuteOutput } from "@opencode/util/execute-output"
import { Badge } from "@opencode/ui/badge"
import { Tooltip } from "@opencode/ui/tooltip"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogHeader, DialogTitle } from "@opencode/ui/dialog"
import { IconButton } from "@opencode/ui/icon-button"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { AnimatedNumber } from "@opencode/ui/animated-number"
import { changedFileDiff, patchFileGroups } from "../components/apply-patch-file"
import { animate } from "@kitlangton/solid-motion"
import { SessionProgressIndicatorV2 } from "../v2/components/session-progress-indicator-v2"
import type {
  FileDiffInfo,
  SessionMessageAssistantReasoning,
  SessionMessageAssistantTool,
  SessionMessageShell,
} from "@opencode/client/promise"
import {
  currentToolError,
  currentToolGroupedRead,
  currentToolImages,
  currentToolInput,
  currentToolMetadata,
  currentToolOutput,
  executeToolCallArgs,
  executeToolCallCount,
  executeToolCalls,
  executeToolErrorIndex,
  executeToolSubtitle,
  readImagePath,
  type ExecuteToolCall,
} from "../message/current-tool-state"
import { AssistantReasoningContent } from "../message/message-content"
import { createCopyFeedback } from "../components/copy"
import { stripAnsi } from "./ansi"
import { relativizeProjectPath } from "./project-path"
import { createShellFollower } from "./shell-output"
import {
  createShellRunState,
  shellRunProps,
  subagentRunProps,
  transitionShellRun,
  transitionSubagentRun,
  viewShellRun,
  viewSubagentRun,
  INITIAL_SUBAGENT_RUN_STATE,
  stoppedShell,
  type ShellRunEvent,
  type SubagentRunState,
} from "./run-machine"
import { LinkedText } from "../components/linked-text"
import { GroupMcpApps, ToolMcpApp } from "./mcp-app-view"
import { ToolResultImages, type ToolImage } from "./tool-result-images"
import { isCancelledSecretError, SecretRequestTool } from "./secret"

export function ShellSubmessage(props: { text: string; animate?: boolean }) {
  let widthRef: HTMLSpanElement | undefined
  let valueRef: HTMLSpanElement | undefined

  onMount(() => {
    if (!props.animate) return
    requestAnimationFrame(() => {
      if (widthRef) {
        animate(widthRef, { width: "auto" }, { type: "spring", visualDuration: 0.25, bounce: 0 })
      }

      if (valueRef) {
        valueRef.animate?.(
          { opacity: [0, 1], filter: ["blur(2px)", "blur(0px)"] },
          { duration: 320, easing: "cubic-bezier(0.16, 1, 0.3, 1)" },
        )
        valueRef.style.opacity = "1"
        valueRef.style.filter = "blur(0px)"
      }
    })
  })

  return (
    <span data-component="shell-submessage" dir="ltr">
      <span ref={widthRef} data-slot="shell-submessage-width" style={{ width: props.animate ? "0px" : undefined }}>
        <span data-slot="basic-tool-tool-subtitle">
          <span
            ref={valueRef}
            data-slot="shell-submessage-value"
            style={props.animate ? { opacity: 0, filter: "blur(2px)" } : undefined}
          >
            {props.text}
          </span>
        </span>
      </span>
    </span>
  )
}

// Tool input and metadata are open records shared by every tool. Each field decodes on its own,
// so a malformed value drops only that field. Plugin tools are untyped at runtime, so a record that
// is not an object reads as empty instead of failing the render.
function optional<S extends Schema.ConstraintCodec<unknown, unknown>>(schema: S) {
  const field = Schema.optional(schema)

  return Schema.catchDecoding<typeof field>(() => Effect.succeed(Option.none()))(field)
}

export const toolInput = Schema.decodeUnknownSync(
  Schema.Struct({
    path: optional(Schema.String),
    pattern: optional(Schema.String),
    include: optional(Schema.String),
    offset: optional(Schema.Number),
    limit: optional(Schema.Number),
    url: optional(Schema.String),
    query: optional(Schema.String),
    agent: optional(Schema.String),
    description: optional(Schema.String),
    command: optional(Schema.String),
    code: optional(Schema.String),
    oldString: optional(Schema.String),
    newString: optional(Schema.String),
    content: optional(Schema.String),
    id: optional(Schema.String),
    name: optional(Schema.String),
    role: optional(Schema.String),
    type: optional(Schema.String),
    prompt: optional(Schema.String),
    model: optional(Schema.String),
    workspace: optional(Schema.String),
    action: optional(Schema.String),
    taskId: optional(Schema.String),
    input: optional(Schema.Unknown),
    conversationIds: optional(Schema.Array(Schema.Unknown)),
    questions: optional(Schema.Array(Schema.Unknown)),
  }).pipe(Schema.catchDecoding(() => Effect.succeed(Option.some({})))),
)

export const toolMetadata = Schema.decodeUnknownSync(
  Schema.Struct({
    name: optional(Schema.String),
    title: optional(Schema.String),
    provider: optional(Schema.String),
    sessionID: optional(Schema.String),
    command: optional(Schema.String),
    shellID: optional(Schema.String),
    status: optional(Schema.String),
    interrupted: optional(Schema.Boolean),
    notice: optional(Schema.String),
    count: optional(Schema.Finite),
    matches: optional(Schema.Finite),
    files: optional(Schema.Array(Schema.Unknown)),
    loaded: optional(Schema.Array(Schema.Unknown)),
    answers: optional(Schema.Array(Schema.Unknown)),
    acpInput: optional(Schema.Unknown),
    diagnostics: optional(Schema.Record(Schema.String, Schema.Array(Schema.Unknown))),
  }).pipe(Schema.catchDecoding(() => Effect.succeed(Option.some({})))),
)

type ToolInput = ReturnType<typeof toolInput>

type ToolMetadata = ReturnType<typeof toolMetadata>

const decodeString = Schema.decodeUnknownOption(Schema.String)

const decodeQuestion = Schema.decodeUnknownOption(Schema.Struct({ question: Schema.String }))

const decodeAnswer = Schema.decodeUnknownOption(Schema.Array(Schema.String))

const decodeDiagnostic = Schema.decodeUnknownOption(
  Schema.Struct({
    range: Schema.Struct({ start: Schema.Struct({ line: Schema.Number, character: Schema.Number }) }),
    message: Schema.String,
    severity: Schema.optional(Schema.Number),
  }),
)

type Diagnostic = Option.Option.Value<ReturnType<typeof decodeDiagnostic>>

function questions(input: ToolInput) {
  return (input.questions ?? []).flatMap((question) => Option.toArray(decodeQuestion(question)))
}

function getDiagnostics(diagnosticsByFile: ToolMetadata["diagnostics"], filePath: string | undefined) {
  if (!filePath) return []

  return (diagnosticsByFile?.[filePath] ?? [])
    .flatMap((value) => Option.toArray(decodeDiagnostic(value)).filter((diagnostic) => diagnostic.severity === 1))
    .slice(0, 3)
}

function DiagnosticsDisplay(props: { diagnostics: readonly Diagnostic[] }): JSX.Element {
  const i18n = useI18n()

  return (
    <Show when={props.diagnostics.length > 0}>
      <div data-component="diagnostics">
        <For each={props.diagnostics}>
          {(diagnostic) => (
            <div data-slot="diagnostic">
              <span data-slot="diagnostic-label">{i18n.t("ui.messagePart.diagnostic.error")}</span>
              <span data-slot="diagnostic-location">
                [{diagnostic.range.start.line + 1}:{diagnostic.range.start.character + 1}]
              </span>
              <span data-slot="diagnostic-message">{diagnostic.message}</span>
            </div>
          )}
        </For>
      </div>
    </Show>
  )
}

export function displayDirectory(path: string | undefined) {
  const data = useData()

  return relativizeProjectPath(getDirectory(path), data.directory)
}

/** A folder a tool searched or listed, relative to the project; `/` for the project itself. */
export function displayFolder(path: string | undefined) {
  const data = useData()

  return relativizeProjectPath(path ?? "/", data.directory) || "/"
}

import { resolveFileDiff } from "../components/session-diff"
import { factsOf, sameFileFact, summarize, type FileFact } from "../timeline/facts"
import { contextGroupLabel, webSearchProviderLabel } from "./context-group-label"
import type { FileRun } from "./file-runs"

export function taskAgentName(raw: string | undefined, list?: readonly { name: string }[]) {
  if (!raw) return undefined
  const key = raw.toLowerCase()

  return (
    list?.find((entry) => entry.name === raw || entry.name.toLowerCase() === key)?.name ??
    `${raw[0].toUpperCase()}${raw.slice(1)}`
  )
}

function readArgs(input: ToolInput) {
  return [
    ...(input.offset === undefined ? [] : [`offset=${input.offset}`]),
    ...(input.limit === undefined ? [] : [`limit=${input.limit}`]),
  ]
}

function skillToolName(input: ToolInput, metadata: ToolMetadata) {
  return metadata.name ?? input.id ?? input.name
}

export function currentSkillName(tool: SessionMessageAssistantTool) {
  return skillToolName(toolInput(currentToolInput(tool)), toolMetadata(currentToolMetadata(tool)))
}

export function urls(text: string | undefined) {
  if (!text) return []

  return [
    ...new Set(Array.from(text.matchAll(/https?:\/\/[^\s<>"'`)\]]+/g), (item) => item[0].replace(/[),.;:!?]+$/g, ""))),
  ]
}

export function sessionLink(id: string | undefined, href?: (id: string) => string | undefined) {
  if (!id) return undefined

  return href?.(id)
}

function taskSession(
  description: string | undefined,
  parentID: string | undefined,
  sessions: SessionSummary[] | undefined,
) {
  if (!parentID) return undefined

  return (sessions ?? [])
    .filter((session) => session.parentID === parentID && !session.time?.archived)
    .filter((session) => (description ? session.title?.startsWith(description) : true))
    .sort((a, b) => (b.time.created ?? 0) - (a.time.created ?? 0))[0]?.id
}

export function ExaOutput(props: { output?: string }) {
  const i18n = useI18n()
  const [showAll, setShowAll] = createSignal(false)
  let firstRevealedRef: HTMLAnchorElement | undefined
  const links = createMemo(() => urls(props.output))

  const visibleLinks = createMemo(() => {
    const all = links()

    if (showAll() || all.length <= 10) return all

    return all.slice(0, 10)
  })

  const remaining = createMemo(() => Math.max(0, links().length - 10))

  const expand = (event: MouseEvent) => {
    event.stopPropagation()
    setShowAll(true)
    requestAnimationFrame(() => {
      firstRevealedRef?.focus()
    })
  }

  return (
    <Show when={links().length > 0}>
      <div data-component="exa-tool-output">
        <div data-slot="exa-tool-links">
          <For each={visibleLinks()}>
            {(url, index) => (
              <a
                ref={(el) => {
                  if (index() === 10) firstRevealedRef = el
                }}
                data-slot="exa-tool-link"
                class="webfetch-link"
                href={url}
                target="_blank"
                rel="noopener noreferrer"
                onClick={(event) => event.stopPropagation()}
              >
                <span data-slot="webfetch-link-text">{url}</span>
                <Icon name="outline-square-arrow" class="webfetch-link-icon" />
              </a>
            )}
          </For>
          <Show when={!showAll() && remaining() > 0}>
            <button type="button" data-slot="exa-tool-more" onClick={expand}>
              {i18n.plural("ui.common.moreCount", remaining())}
            </button>
          </Show>
        </div>
      </div>
    </Show>
  )
}

export type ContextGroupPart =
  | SessionMessageAssistantTool
  | (SessionMessageAssistantReasoning & { id: string; streaming?: boolean })
  | { type: "notice" | "shell" | "text"; id: string; render: () => JSX.Element }
  | { type: "file"; id: string; file: FileFact; render: () => JSX.Element }

export function CurrentContextToolGroup(props: {
  parts: ContextGroupPart[]
  busy: boolean
  open: boolean
  onOpenChange: (open: boolean) => void
  onSizeChange?: () => void
  reasoningDefaultOpen?: boolean
  reasoningOpen?: (id: string) => boolean | undefined
  onReasoningOpenChange?: (id: string, open: boolean) => void
  toolDefaultOpen?: (tool: SessionMessageAssistantTool) => boolean | undefined
  toolOpen?: (id: string) => boolean | undefined
  onToolOpenChange?: (id: string, open: boolean) => void
  fileOpen?: (path: string) => boolean | undefined
  onFileOpenChange?: (path: string, open: boolean) => void
  patchGroupKey?: (tools: SessionMessageAssistantTool[]) => string
}) {
  const i18n = useI18n()
  const data = useData()
  const tools = createMemo(() => props.parts.filter((part) => part.type === "tool"))

  const pending = createMemo(
    () => props.busy || tools().some((tool) => tool.state.status === "streaming" || tool.state.status === "running"),
  )

  const reasoning = createMemo(() => props.parts.flatMap((part) => (part.type === "reasoning" ? [part] : [])))
  // Thoughts alone are not finished work yet, so the live group reads as Thinking, in place of Working, rather than
  // "Used 1 Thought".
  const thinking = createMemo(() => props.busy && reasoning().length > 0 && reasoning().length === props.parts.length)
  const [now, setNow] = createSignal(Date.now())

  createEffect(() => {
    if (!thinking()) return
    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 1000)
    onCleanup(() => clearInterval(timer))
  })

  const elapsed = createMemo(() => {
    const started = reasoning()[0]?.time?.created

    if (!thinking() || started === undefined) return ""
    const total = Math.max(0, Math.floor((now() - started) / 1000))
    const numfmt = new Intl.NumberFormat(i18n.locale())

    if (total < 60) return i18n.t("ui.message.duration.seconds", { count: numfmt.format(total) })

    if (total < 3600)
      return i18n.t("ui.message.duration.minutesSeconds", {
        minutes: numfmt.format(Math.floor(total / 60)),
        seconds: numfmt.format(total % 60),
      })

    return i18n.t("ui.message.duration.hoursMinutes", {
      hours: numfmt.format(Math.floor(total / 3600)),
      minutes: numfmt.format(Math.floor(total / 60) % 60),
    })
  })

  const label = createMemo(() => {
    if (thinking()) {
      const text = i18n.t("ui.sessionTurn.status.thinking")

      return { text, title: text, before: "", count: undefined, between: "", after: "" }
    }

    return contextGroupLabel(props.parts, i18n, data.flag("full_codemode"))
  })

  const items = createMemo(() =>
    (props.open ? props.parts : []).reduce<
      (SessionMessageAssistantTool[] | Exclude<ContextGroupPart, SessionMessageAssistantTool>)[]
    >((groups, tool) => {
      if (tool.type !== "tool") {
        groups.push(tool)

        return groups
      }

      const previous = groups.at(-1)

      if (isFileChangeTool(tool) && Array.isArray(previous) && previous[0] && isFileChangeTool(previous[0])) {
        previous.push(tool)

        return groups
      }

      if (
        currentToolGroupedRead(tool) &&
        Array.isArray(previous) &&
        previous[0] &&
        currentToolGroupedRead(previous[0])
      ) {
        previous.push(tool)

        return groups
      }

      if (
        tool.name === "skill" &&
        tool.state.status !== "error" &&
        currentSkillName(tool) &&
        Array.isArray(previous) &&
        previous?.[0]?.name === "skill" &&
        previous[0].state.status !== "error" &&
        currentSkillName(previous[0])
      ) {
        previous.push(tool)

        return groups
      }

      groups.push([tool])

      return groups
    }, []),
  )

  const patchKeys = createMemo(() => {
    const keys = new Map<SessionMessageAssistantTool, string>()
    items().forEach((item) => {
      if (!Array.isArray(item) || !item[0] || !isFileChangeTool(item[0])) return
      const key = props.patchGroupKey?.(item) ?? item[0].id
      item.forEach((tool) => keys.set(tool, key))
    })

    return keys
  })

  let root: HTMLDivElement | undefined

  const change = (open: boolean) => {
    // Collapsing from the stuck header would leave the viewport far below the group, so keep the header in place.
    // Scroll before collapsing because the shorter content would clamp the scroll position first.
    const trigger = root?.querySelector(':scope > [data-component="collapsible"] > [data-slot="collapsible-trigger"]')

    // The header rests its top margin away from the group's top, above it here. Anything past that is how far it is stuck.
    const stuck =
      !open && root && trigger
        ? trigger.getBoundingClientRect().top -
          root.getBoundingClientRect().top -
          parseFloat(getComputedStyle(trigger).marginTop)
        : 0

    if (stuck > 0 && root) scrollParent(root)?.scrollBy({ top: -stuck, behavior: "instant" })
    props.onOpenChange(open)
    props.onSizeChange?.()
  }

  return (
    <div
      ref={root}
      data-component="collapsed-tool-group"
      data-timeline-part-ids={props.parts.map((part) => part.id).join(",")}
    >
      <BasicTool
        icon="glasses"
        status={pending() ? "running" : "completed"}
        compact
        hasContent
        allowOpenWhilePending
        open={props.open}
        onOpenChange={change}
        trigger={
          <div data-component="context-tool-group-trigger" aria-label={label().text}>
            <span data-slot="context-tool-group-title">
              <Show when={label().before || label().count || label().between}>
                <span data-slot="context-tool-group-usage">
                  <Show when={label().before}>
                    {(before) => <span data-slot="context-tool-group-prefix">{before()}</span>}
                  </Show>
                  <Show when={label().count}>
                    {(count) => (
                      <span data-slot="context-tool-group-count">
                        <AnimatedNumber value={count()} />
                      </span>
                    )}
                  </Show>
                  <Show when={label().between}>
                    {(between) => <span data-slot="context-tool-group-prefix">{between()}</span>}
                  </Show>
                </span>
              </Show>
              <Show when={label().title}>
                {(title) => (
                  <span data-slot="basic-tool-tool-title">
                    <Show when={thinking()} fallback={title()}>
                      <TextShimmer text={title()} active />
                    </Show>
                  </span>
                )}
              </Show>
              <Show when={elapsed()}>{(value) => <span data-slot="basic-tool-tool-subtitle">{value()}</span>}</Show>
              <Show when={label().after}>
                {(after) => <span data-slot="context-tool-group-prefix">{after()}</span>}
              </Show>
            </span>
          </div>
        }
      >
        <div data-component="context-tool-group-list">
          <Index each={items()}>
            {(item) => {
              const group = createMemo(() => {
                const value = item()

                return Array.isArray(value) ? value : undefined
              })

              const reasoning = createMemo(() => {
                const value = item()

                return !Array.isArray(value) && value.type === "reasoning" ? value : undefined
              })

              // A change keeps its card while progress reports rebuild the list around it.
              const file = createMemo(
                () => {
                  const value = item()

                  return !Array.isArray(value) && value.type === "file" ? value : undefined
                },
                undefined,
                {
                  equals: (previous, next) =>
                    previous === next || (!!previous && !!next && sameFileFact(previous.file, next.file)),
                },
              )

              const callback = createMemo(() => {
                const value = item()

                return !Array.isArray(value) &&
                  (value.type === "notice" || value.type === "shell" || value.type === "text")
                  ? value
                  : undefined
              })

              return (
                <Show
                  when={group()}
                  fallback={
                    <Show
                      when={reasoning()}
                      fallback={
                        <Show
                          when={file()}
                          keyed
                          fallback={
                            <Show when={callback()}>
                              {(part) => <div data-slot="context-tool-group-item">{part().render()}</div>}
                            </Show>
                          }
                        >
                          {(part) => (
                            <div
                              data-slot="context-tool-group-item"
                              data-script-change={part.file.via === "script" ? "" : undefined}
                            >
                              {part.render()}
                            </div>
                          )}
                        </Show>
                      }
                    >
                      {(part) => (
                        <div data-slot="context-tool-group-item">
                          <AssistantReasoningContent
                            id={part().id}
                            content={part()}
                            streaming={part().streaming ?? false}
                            // The group already reads as Thinking, so opening it shows the thoughts themselves.
                            defaultOpen={thinking() || props.reasoningDefaultOpen}
                            open={props.reasoningOpen?.(part().id)}
                            onOpenChange={(open) => props.onReasoningOpenChange?.(part().id, open)}
                            onContentRendered={props.onSizeChange}
                          />
                        </div>
                      )}
                    </Show>
                  }
                >
                  {(group) => {
                    const tool = createMemo(() => group()[0]!)
                    const trigger = createMemo(() => currentContextToolTrigger(tool(), i18n))

                    const skills = createMemo(() =>
                      group().flatMap((item) => {
                        const name = currentSkillName(item)

                        return name ? [name] : []
                      }),
                    )

                    const marker = "__OPENCODE_LOADED_SKILL__"

                    const loaded = createMemo(() =>
                      i18n.plural("ui.tool.loadedSkills", skills().length, { name: marker }),
                    )

                    return (
                      <div data-slot="context-tool-group-item">
                        <Show
                          when={!currentToolGroupedRead(tool())}
                          fallback={
                            <CurrentReadToolGroup
                              tools={group()}
                              open={props.toolOpen?.(tool().id)}
                              onOpenChange={(open) => props.onToolOpenChange?.(tool().id, open)}
                              onSizeChange={props.onSizeChange}
                            />
                          }
                        >
                          <Show
                            when={tool().state.status !== "error" && ["glob", "grep", "list"].includes(tool().name)}
                            fallback={
                              <Show
                                when={
                                  tool().name === "skill" && group().length > 1 && skills().length === group().length
                                }
                                fallback={
                                  <Show
                                    when={isFileChangeTool(tool())}
                                    fallback={
                                      <ToolDisplay
                                        id={tool().id}
                                        tool={tool().name}
                                        input={currentToolInput(tool())}
                                        metadata={currentToolMetadata(tool())}
                                        output={currentToolOutput(tool())}
                                        error={currentToolError(tool())}
                                        status={tool().state.status}
                                        defaultOpen={props.toolDefaultOpen?.(tool()) ?? false}
                                        open={props.toolOpen?.(tool().id) ?? props.toolDefaultOpen?.(tool())}
                                        onOpenChange={(open) => props.onToolOpenChange?.(tool().id, open)}
                                        deferContent
                                        virtualizeDiff={false}
                                        onContentRendered={props.onSizeChange}
                                        grouped
                                      />
                                    }
                                  >
                                    <CurrentFileToolGroup
                                      tools={group()}
                                      fileOpen={
                                        props.fileOpen &&
                                        ((path) => props.fileOpen?.(`${patchKeys().get(tool())}:${path}`))
                                      }
                                      onFileOpenChange={
                                        props.onFileOpenChange &&
                                        ((path, open) =>
                                          props.onFileOpenChange?.(`${patchKeys().get(tool())}:${path}`, open))
                                      }
                                      onSizeChange={props.onSizeChange}
                                    />
                                  </Show>
                                }
                              >
                                <div
                                  data-component="tool-loaded-item"
                                  data-timeline-part-ids={group()
                                    .map((item) => item.id)
                                    .join(",")}
                                  aria-label={i18n.plural("ui.tool.loadedSkills", skills().length, {
                                    name: skills().join(", "),
                                  })}
                                >
                                  <span data-slot="tool-loaded-label" aria-hidden="true">
                                    {loaded().split(marker)[0]?.trim()}
                                  </span>
                                  <span data-slot="tool-loaded-value" aria-hidden="true">
                                    <For each={skills()}>
                                      {(name, index) => (
                                        <>
                                          <Show when={index() > 0}>, </Show>
                                          <TextShimmer
                                            as="span"
                                            text={name}
                                            active={["streaming", "running"].includes(group()[index()]!.state.status)}
                                          />
                                        </>
                                      )}
                                    </For>
                                  </span>
                                  <Show when={loaded().split(marker)[1]?.trim()}>
                                    {(suffix) => (
                                      <span data-slot="tool-loaded-kind" aria-hidden="true">
                                        {suffix()}
                                      </span>
                                    )}
                                  </Show>
                                </div>
                              </Show>
                            }
                          >
                            <div data-component="tool-trigger">
                              <div data-slot="basic-tool-tool-trigger-content">
                                <div data-slot="basic-tool-tool-info">
                                  <div data-slot="basic-tool-tool-info-structured">
                                    <div data-slot="basic-tool-tool-info-main">
                                      <span data-slot="basic-tool-tool-title">
                                        <TextShimmer
                                          text={trigger().title}
                                          active={
                                            tool().state.status === "streaming" || tool().state.status === "running"
                                          }
                                        />
                                      </span>
                                      <Show when={trigger().subtitle}>
                                        {(subtitle) => <span data-slot="basic-tool-tool-subtitle">{subtitle()}</span>}
                                      </Show>
                                      <For each={trigger().args}>
                                        {(arg) => <span data-slot="basic-tool-tool-arg">{arg}</span>}
                                      </For>
                                    </div>
                                    <Show when={trigger().matches}>
                                      {(matches) => (
                                        <>
                                          <span data-slot="context-tool-group-dot" />
                                          <span data-slot="context-tool-group-matches">{matches()}</span>
                                        </>
                                      )}
                                    </Show>
                                  </div>
                                </div>
                              </div>
                            </div>
                          </Show>
                        </Show>
                      </div>
                    )
                  }}
                </Show>
              )
            }}
          </Index>
        </div>
      </BasicTool>
      <ToolResultImages images={tools().flatMap(currentToolImages)} onContentRendered={props.onSizeChange} />
      <GroupMcpApps tools={tools()} onContentRendered={props.onSizeChange} />
    </div>
  )
}

export function CurrentReadToolGroup(props: {
  tools: SessionMessageAssistantTool[]
  open?: boolean
  onOpenChange?: (open: boolean) => void
  onSizeChange?: () => void
  /** Names each file once, and up to this many while closed; past that the closed row says how many files. */
  names?: number
}) {
  const i18n = useI18n()
  const [state, setState] = createStore({ truncated: false })
  const disclosure = createDisclosure({ open: () => props.open, onOpenChange: (open) => props.onOpenChange?.(open) })
  const open = disclosure.open

  const pending = createMemo(() =>
    props.tools.some((tool) => tool.state.status === "streaming" || tool.state.status === "running"),
  )

  const files = createMemo(() => {
    const reads = props.tools.flatMap((tool) => {
      const input = toolInput(currentToolInput(tool))
      const name = getFilename(input.path ?? "")

      return name ? [{ id: tool.id, path: input.path ?? "", name, args: readArgs(input) }] : []
    })

    if (props.names === undefined) return reads

    // A file read in several ranges is named once, without one range standing for the rest.
    return [
      ...reads
        .reduce((unique, file) => {
          const seen = unique.get(file.path)

          return unique.set(file.path, seen ? { ...seen, args: [] } : file)
        }, new Map<string, (typeof reads)[number]>())
        .values(),
    ]
  })

  const summary = createMemo(() => {
    const count = summarize(factsOf(props.tools)).readFiles.length

    return props.names !== undefined && !open() && count > props.names
      ? i18n.plural("ui.timeline.activity.files", count)
      : undefined
  })

  const expandable = () => open() || state.truncated || !!summary()

  let list: HTMLSpanElement | undefined

  const measure = () => {
    if (!list || open()) return
    setState("truncated", list.scrollWidth > list.clientWidth)
  }

  createResizeObserver(() => list, measure)
  createEffect(on(files, measure))

  const toggle = () => {
    if (!expandable()) return
    disclosure.toggle()
    props.onSizeChange?.()
  }

  return (
    <div
      data-component="read-tool-group"
      data-timeline-part-ids={props.tools.map((tool) => tool.id).join(",")}
      data-expanded={open() ? "true" : undefined}
      role={expandable() ? "button" : undefined}
      tabIndex={expandable() ? 0 : undefined}
      aria-expanded={expandable() ? open() : undefined}
      onClick={toggle}
      onKeyDown={(event) => {
        if (event.key !== "Enter" && event.key !== " ") return
        event.preventDefault()
        toggle()
      }}
    >
      <div data-component="tool-trigger">
        <div data-slot="basic-tool-tool-trigger-content">
          <div data-slot="basic-tool-tool-info">
            <div data-slot="basic-tool-tool-info-structured">
              <div data-slot="basic-tool-tool-info-main">
                <span data-slot="basic-tool-tool-title">
                  <TextShimmer text={i18n.t("ui.tool.read")} active={pending()} />
                </span>
                <span ref={list} data-slot="basic-tool-tool-subtitle">
                  <Show
                    when={summary()}
                    fallback={
                      <Index each={files()}>
                        {(file, index) => (
                          <>
                            <Show when={index > 0}> </Show>
                            <span data-slot="read-tool-group-file" data-timeline-part-id={file().id}>
                              {file().name}
                              <For each={file().args}>
                                {(arg) => <span data-slot="basic-tool-tool-arg">{` ${arg}`}</span>}
                              </For>
                              <Show when={index < files().length - 1}>,</Show>
                            </span>
                          </>
                        )}
                      </Index>
                    }
                  >
                    {(text) => text()}
                  </Show>
                </span>
              </div>
            </div>
          </div>
        </div>
        <Show when={expandable()}>
          <span data-slot="read-tool-group-arrow" aria-hidden="true">
            <Icon name="fill-triangle-down" />
          </span>
        </Show>
      </div>
    </div>
  )
}

export function CurrentFileToolGroup(props: {
  tools: SessionMessageAssistantTool[]
  fileOpen?: (path: string) => boolean | undefined
  onFileOpenChange?: (path: string, open: boolean) => void
  onSizeChange?: () => void
}) {
  const files = createMemo((previous: { key: string; toolID: string; value: FileDiffInfo }[]) => {
    const next = props.tools.flatMap((tool) => {
      const files = toolMetadata(currentToolMetadata(tool)).files ?? []

      // Invalid entries render nothing, but metadata files still replace the input-derived preview.
      if (files.length > 0)
        return files.flatMap((value, index) =>
          changedFileDiff(value) ? [{ key: `${tool.id}:${index}`, toolID: tool.id, value }] : [],
        )
      const input = toolInput(currentToolInput(tool))

      if (input.path === undefined) return []

      if (tool.name === "edit" && input.oldString !== undefined && input.newString !== undefined) {
        const changes = diffLines(input.oldString, input.newString)

        const additions = changes
          .filter((change) => change.added)
          .reduce((total, change) => total + (change.count ?? 0), 0)

        const deletions = changes
          .filter((change) => change.removed)
          .reduce((total, change) => total + (change.count ?? 0), 0)

        if (additions === 0 && deletions === 0) return []

        return [
          {
            key: `${tool.id}:0`,
            toolID: tool.id,
            value: {
              file: input.path,
              patch: createTwoFilesPatch(input.path, input.path, input.oldString, input.newString),
              additions,
              deletions,
              status: "modified" as const,
            },
          },
        ]
      }

      if (tool.name !== "write" || !input.content) return []

      return [
        {
          key: `${tool.id}:0`,
          toolID: tool.id,
          value: {
            file: input.path,
            patch: createTwoFilesPatch(input.path, input.path, "", input.content),
            additions: input.content.split("\n").length - Number(input.content.endsWith("\n")),
            deletions: 0,
            status: "modified" as const,
          },
        },
      ]
    })

    const updates = new Map(next.map((entry) => [entry.key, entry.value]))
    const existing = new Set(previous.map((entry) => entry.key))
    const owners = new Set(props.tools.map((tool) => tool.id))

    const result = [
      ...previous.flatMap((entry) => {
        if (!owners.has(entry.toolID)) return []
        const value = updates.get(entry.key)

        if (!value || samePatchFile(value, entry.value)) return [entry]

        return [{ ...entry, value }]
      }),
      ...next.filter((entry) => !existing.has(entry.key)),
    ]

    return result.length === previous.length && result.every((entry, index) => entry === previous[index])
      ? previous
      : result
  }, [])

  const metadata = createMemo(() => ({
    files: files().map((entry) => entry.value),
  }))

  const pending = createMemo(() =>
    props.tools.some((tool) => tool.state.status === "streaming" || tool.state.status === "running"),
  )

  const render = ToolRegistry.render("patch") ?? GenericTool

  const tool = createMemo(() => {
    const name = props.tools[0]?.name

    return name === "edit" || name === "write" ? name : "patch"
  })

  return (
    <div
      data-component="tool-part-wrapper"
      data-timeline-part-id={props.tools.length === 1 ? props.tools[0]?.id : undefined}
      data-timeline-part-ids={props.tools.length > 1 ? props.tools.map((tool) => tool.id).join(",") : undefined}
    >
      <Dynamic
        component={render}
        tool={tool()}
        input={{}}
        metadata={metadata()}
        status={pending() ? "running" : "completed"}
        fileOpen={props.fileOpen}
        onFileOpenChange={props.onFileOpenChange}
        deferContent
        virtualizeDiff={false}
        onContentRendered={props.onSizeChange}
      />
    </div>
  )
}

/**
 * Where a script's Output row goes, from the timeline's rows (`scriptOutputLayout`): after its last change when its
 * changes are drawn right after it, else under its steps.
 */
export type ScriptOutputPlacement = {
  afterChanges: (partID: string) => boolean
  outputAfter: (fileID: string) => SessionMessageAssistantTool | undefined
}

const ScriptOutputContext = createContext<ScriptOutputPlacement>({
  afterChanges: () => false,
  outputAfter: () => undefined,
})

export const ScriptOutputProvider = ScriptOutputContext.Provider

// What a script returned, shown as its Output row. A failure shows on its failing row instead.
function scriptOutputText(status: string | undefined, output: string | undefined, metadata: ToolProps["metadata"]) {
  if (status === "error" || metadata.error === true) return ""

  return stripAnsi(output ?? "")
    .replace(/\r\n?/g, "\n")
    .trim()
}

/** A file group holding a script's changes: each run in order, direct calls drawn as their own group. */
export function FileChangeRuns(props: {
  runs: readonly FileRun[]
  tools: (tools: Accessor<SessionMessageAssistantTool[]>) => JSX.Element
  render: Component<ToolProps>
  fileOpen?: (key: string) => boolean | undefined
  onFileOpenChange?: (key: string, open: boolean) => void
  onSizeChange?: () => void
}) {
  return (
    <Index each={props.runs}>
      {(run) => {
        const tools = createMemo(() => {
          const value = run()

          return value.type === "tools" ? value.tools : undefined
        })

        const files = createMemo(() => {
          const value = run()

          return value.type === "script" ? value.files : undefined
        })

        return (
          <Show
            when={tools()}
            fallback={
              <Show when={files()}>
                {(list) => (
                  <ScriptChanges
                    files={list()}
                    render={props.render}
                    fileOpen={props.fileOpen}
                    onFileOpenChange={props.onFileOpenChange}
                    onSizeChange={props.onSizeChange}
                  />
                )}
              </Show>
            }
          >
            {(list) => props.tools(list)}
          </Show>
        )
      }}
    </Index>
  )
}

// A change's part id: the fact id less its message.
function scriptChangePartID(file: FileFact) {
  return file.id.slice(file.id.indexOf(":") + 1)
}

// A script change as the patch view draws it, or undefined for one it can't: no diff, past the size cap, binary, a
// copy or a delete.
function scriptChangeDiff(file: FileFact): FileDiffInfo | undefined {
  const value = {
    file: file.path,
    patch: file.patch,
    additions: file.additions ?? 0,
    deletions: file.deletions ?? 0,
    status: file.change ?? "modified",
  }

  return changedFileDiff(value) ? value : undefined
}

type ScriptChangeRun = { type: "patch"; files: FileFact[] } | { type: "counts"; file: FileFact }

// Changes with a diff that follow one another share one group, as a patch's files do; each other change stands alone.
function scriptChangeRuns(files: readonly FileFact[]): ScriptChangeRun[] {
  const runs: ScriptChangeRun[] = []

  for (const file of files) {
    const last = runs.at(-1)

    if (!scriptChangeDiff(file)) runs.push({ type: "counts", file })
    else if (last?.type === "patch") last.files.push(file)
    else runs.push({ type: "patch", files: [file] })
  }

  return runs
}

/**
 * The changes a script made, in order. Changes with a diff that follow one another share one group, a row per file, as
 * a patch's files do: a script that changes a file more than once lists it once per change, and the group draws each
 * of those diffs under the file's one row. A change without a diff shows what it did as a patch's file header does.
 * Each file opens by the id of its first change.
 */
export function ScriptChanges(props: {
  files: readonly FileFact[]
  render: Component<ToolProps>
  fileOpen?: (key: string) => boolean | undefined
  onFileOpenChange?: (key: string, open: boolean) => void
  onSizeChange?: () => void
}) {
  const placement = useContext(ScriptOutputContext)

  // The Output row of a script whose last change this is, when its changes are drawn right after it.
  const outputAfter = (file: FileFact) => {
    const script = placement.outputAfter(file.id)

    return script
      ? scriptOutputText(script.state.status, currentToolOutput(script), currentToolMetadata(script))
      : undefined
  }

  const runs = createMemo(() => scriptChangeRuns(props.files))

  // One wrapper, as a direct patch's files share one, so the turn's gap falls around the list and not between changes.
  return (
    <div data-component="tool-part-wrapper" data-script-changes="">
      <Index each={runs()}>
        {(run) => {
          const group = createMemo(() => {
            const value = run()

            return value.type === "patch" ? value.files : undefined
          })

          const single = createMemo(() => {
            const value = run()

            return value.type === "counts" ? value.file : undefined
          })

          return (
            <Show
              when={group()}
              fallback={<Show when={single()}>{(file) => <ScriptChangeCounts file={file()} />}</Show>}
            >
              {(files) => (
                <ScriptChangeGroup
                  files={files()}
                  render={props.render}
                  fileOpen={props.fileOpen}
                  onFileOpenChange={props.onFileOpenChange}
                  onSizeChange={props.onSizeChange}
                />
              )}
            </Show>
          )
        }}
      </Index>
      <Show when={props.files.at(-1) && outputAfter(props.files.at(-1)!)}>
        {(value) => (
          <div data-component="execute-tool-calls" data-execute-layout="flat" data-script-output="">
            <ExecuteOutputRow output={value()} flat />
          </div>
        )}
      </Show>
    </div>
  )
}

// Changes with a diff that follow one another, drawn as one patch's files are: a row per file, its diffs under it.
function ScriptChangeGroup(props: {
  files: readonly FileFact[]
  render: Component<ToolProps>
  fileOpen?: (key: string) => boolean | undefined
  onFileOpenChange?: (key: string, open: boolean) => void
  onSizeChange?: () => void
}) {
  const diffs = createMemo(
    () =>
      props.files.flatMap((file) => {
        const diff = scriptChangeDiff(file)

        return diff ? [diff] : []
      }),
    [],
    {
      // A progress report reads each change again; the same diffs keep their parsed views.
      equals: (previous, next) =>
        previous.length === next.length && previous.every((value, index) => samePatchFile(value, next[index]!)),
    },
  )

  // A file's row opens by the id of its first change, so a later change to it keeps the row as it was.
  const key = (path: string) => props.files.find((file) => file.path === path)?.id ?? path

  return (
    <div
      data-script-change="patch"
      data-timeline-part-id={scriptChangePartID(props.files[0]!)}
      data-timeline-part-ids={props.files.length > 1 ? props.files.map(scriptChangePartID).join(",") : undefined}
    >
      <Dynamic
        component={props.render}
        tool="patch"
        input={{}}
        metadata={{ files: diffs() }}
        status="completed"
        fileOpen={props.fileOpen && ((path: string) => props.fileOpen?.(key(path)))}
        onFileOpenChange={
          props.onFileOpenChange && ((path: string, open: boolean) => props.onFileOpenChange?.(key(path), open))
        }
        deferContent
        virtualizeDiff={false}
        onContentRendered={props.onSizeChange}
      />
    </div>
  )
}

// A change without a diff, shown as a patch's file header shows what it did.
function ScriptChangeCounts(props: { file: FileFact }) {
  const i18n = useI18n()

  return (
    <div
      data-component="file-counts"
      data-type={props.file.change}
      data-timeline-part-id={scriptChangePartID(props.file)}
    >
      <FileIcon node={{ path: props.file.path, type: "file" }} />
      <span data-slot="file-counts-name">
        <Show when={props.file.path.includes("/")}>
          <span data-slot="file-counts-directory">{`\u202A${displayDirectory(props.file.path)}\u202C`}</span>
        </Show>
        <span data-slot="file-counts-filename">{getFilename(props.file.path)}</span>
      </span>
      <Switch>
        <Match when={props.file.change === "added"}>
          <span data-component="diff-changes" data-appearance="standard">
            <span data-slot="diff-changes-additions">{i18n.t("ui.patch.action.created")}</span>
          </span>
        </Match>
        <Match when={props.file.change === "deleted"}>
          <span data-component="diff-changes" data-appearance="standard">
            <span data-slot="diff-changes-deletions">{i18n.t("ui.patch.action.deleted")}</span>
          </span>
        </Match>
        <Match when={(props.file.additions ?? 0) + (props.file.deletions ?? 0) > 0}>
          <DiffChanges
            appearance="standard"
            markEmpty
            changes={{ additions: props.file.additions ?? 0, deletions: props.file.deletions ?? 0 }}
          />
        </Match>
      </Switch>
    </div>
  )
}

export { fileRuns, runDisclosureKey, type FileRun } from "./file-runs"

export function scrollParent(element: HTMLElement): HTMLElement | undefined {
  const parent = element.parentElement

  if (!parent) return

  if (/auto|scroll/.test(getComputedStyle(parent).overflowY)) return parent

  return scrollParent(parent)
}

function isFileChangeTool(tool: SessionMessageAssistantTool) {
  return tool.state.status !== "error" && (tool.name === "edit" || tool.name === "write" || tool.name === "patch")
}

export function samePatchFile(a: FileDiffInfo, b: FileDiffInfo) {
  return (
    a === b ||
    (a.file === b.file &&
      a.patch === b.patch &&
      a.additions === b.additions &&
      a.deletions === b.deletions &&
      a.status === b.status)
  )
}

function currentContextToolTrigger(tool: SessionMessageAssistantTool, i18n: ReturnType<typeof useI18n>) {
  const input = toolInput(currentToolInput(tool))
  const metadata = toolMetadata(currentToolMetadata(tool))
  const subtitle = displayFolder(input.path)

  const matches = (count: number | undefined) =>
    count ? i18n.plural("ui.messagePart.context.match", count) : undefined

  if (tool.name === "list") return { title: i18n.t("ui.tool.list"), subtitle, args: [], matches: undefined }

  if (tool.name === "glob")
    return {
      title: i18n.t("ui.tool.glob"),
      subtitle,
      args: input.pattern ? [`pattern=${input.pattern}`] : [],
      matches: matches(metadata.count),
    }

  return {
    title: i18n.t("ui.tool.grep"),
    subtitle,
    args: [
      ...(input.pattern ? [`pattern=${input.pattern}`] : []),
      ...(input.include ? [`include=${input.include}`] : []),
    ],
    matches: matches(metadata.matches),
  }
}

// SAFETY: tool input and metadata are open per-tool records. GenericTool shows arbitrary input keys, and
// renderers decode the fields they read with `toolInput` and `toolMetadata`.
export interface ToolProps {
  /** The call's part id, where the timeline passes it. */
  id?: string
  // oxlint-disable-next-line anti-slop/no-unsafe-dictionary-type -- see SAFETY above
  input: Record<string, unknown>
  error?: string
  // oxlint-disable-next-line anti-slop/no-unsafe-dictionary-type -- see SAFETY above
  metadata: Record<string, unknown>
  tool: string
  sessionID?: string
  output?: string
  status?: string
  hideDetails?: boolean
  defaultOpen?: boolean
  open?: boolean
  onOpenChange?: (open: boolean) => void
  fileOpen?: (path: string) => boolean | undefined
  onFileOpenChange?: (path: string, open: boolean) => void
  deferContent?: boolean
  virtualizeDiff?: boolean
  onContentRendered?: () => void
  /** Paths the patch view lists, without change counts or diffs, instead of `metadata.files`. */
  pendingFiles?: readonly string[]
  forceOpen?: boolean
  locked?: boolean
  /** Rendered beside the trigger rather than inside it, so it can be its own button. Shown on hover or focus. */
  action?: JSX.Element
}

type ToolComponent = Component<ToolProps>

const state: Record<
  string,
  {
    name: string
    render?: ToolComponent
  }
> = {}

function registerTool(input: { name: string; render?: ToolComponent }) {
  state[input.name] = input

  return input
}

function getTool(name: string) {
  return state[name]?.render
}

export const ToolRegistry = {
  register: registerTool,
  render: getTool,
}

export function FileTool(props: ToolProps & { title: string; count: number; children?: JSX.Element }) {
  const i18n = useI18n()

  return (
    <BasicTool
      {...props}
      open
      onOpenChange={undefined}
      locked
      icon="code-lines"
      hasContent
      defer={false}
      rail={false}
      trigger={{
        title: props.title,
        subtitle: props.count > 0 ? `${props.count} ${i18n.plural("ui.common.file", props.count)}` : "",
      }}
    >
      {props.children}
    </BasicTool>
  )
}

export function FileAccordionGroup(props: { children: JSX.Element }) {
  return (
    <div
      data-component="accordion"
      data-scope="apply-patch"
      onKeyDown={(event) => {
        if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return

        if (!["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) return

        if (!(event.target instanceof HTMLButtonElement) || event.target.dataset.slot !== "accordion-trigger") return

        if (event.target.closest('[data-component="accordion"]') !== event.currentTarget) return

        const triggers = [
          ...event.currentTarget.querySelectorAll<HTMLButtonElement>(
            ':scope > [data-slot="accordion-item"] > [data-slot="accordion-header"] > [data-slot="accordion-trigger"]',
          ),
        ]

        const index = triggers.indexOf(event.target)

        if (index < 0) return
        event.preventDefault()

        if (event.key === "Home") return triggers[0]?.focus()

        if (event.key === "End") return triggers.at(-1)?.focus()
        triggers[(index + (event.key === "ArrowDown" ? 1 : -1) + triggers.length) % triggers.length]?.focus()
      }}
    >
      {props.children}
    </div>
  )
}

function FileAccordionItem(props: {
  open: boolean
  onOpenChange: (open: boolean) => void
  type?: string
  header: JSX.Element
  children: JSX.Element
}) {
  const id = createUniqueId()

  return (
    <div
      data-slot="accordion-item"
      data-type={props.type}
      data-expanded={props.open ? "" : undefined}
      data-closed={!props.open ? "" : undefined}
    >
      <h3
        data-slot="accordion-header"
        data-component="sticky-accordion-header"
        data-expanded={props.open ? "" : undefined}
        data-closed={!props.open ? "" : undefined}
      >
        <button
          type="button"
          id={`${id}-trigger`}
          data-slot="accordion-trigger"
          data-expanded={props.open ? "" : undefined}
          data-closed={!props.open ? "" : undefined}
          aria-expanded={props.open}
          aria-controls={props.open ? `${id}-content` : undefined}
          onClick={() => batch(() => props.onOpenChange(!props.open))}
        >
          {props.header}
        </button>
      </h3>
      <Show when={props.open}>
        <div
          id={`${id}-content`}
          role="region"
          aria-labelledby={`${id}-trigger`}
          data-slot="accordion-content"
          data-expanded=""
        >
          {props.children}
        </div>
      </Show>
    </div>
  )
}

function ToolFileAccordion(props: {
  path: string
  actions?: JSX.Element
  children: JSX.Element
  defaultOpen?: boolean
  open?: boolean
  onOpenChange?: (open: boolean) => void
  forceOpen?: boolean
  defer?: boolean
}) {
  const disclosure = createDisclosure({
    open: () => props.open,
    defaultOpen: () => props.defaultOpen ?? false,
    forceOpen: () => props.forceOpen ?? false,
    defer: () => props.defer ?? false,
    onOpenChange: (open) => props.onOpenChange?.(open),
  })

  return (
    <FileAccordionGroup>
      <FileAccordionItem
        open={disclosure.open()}
        onOpenChange={disclosure.setOpen}
        header={
          <div data-slot="apply-patch-trigger-content">
            <div data-slot="apply-patch-file-info">
              <FileIcon node={{ path: props.path, type: "file" }} />
              <div data-slot="apply-patch-file-name-container">
                <Show when={props.path.includes("/")}>
                  <span data-slot="apply-patch-directory">{`\u202A${displayDirectory(props.path)}\u202C`}</span>
                </Show>
                <span data-slot="apply-patch-filename">{getFilename(props.path)}</span>
              </div>
            </div>
            <div data-slot="apply-patch-trigger-actions">
              {props.actions}
              <Icon name="chevron-grabber-vertical" />
            </div>
          </div>
        }
      >
        <Show when={!props.defer || disclosure.mounted()}>{props.children}</Show>
      </FileAccordionItem>
    </FileAccordionGroup>
  )
}

export function ToolDisplay(
  props: ToolProps & {
    id: string
    error?: string
    /** Images the call returned. A group of calls shows its calls' images itself. */
    images?: readonly ToolImage[]
    /** Drawn inside a group, which shows the call's MCP App itself. */
    grouped?: boolean
  },
) {
  const data = useData()
  const i18n = useI18n()

  if (props.tool === "todowrite") return null
  const hideQuestion = () => props.tool === "question" && (props.status === "streaming" || props.status === "running")

  const taskId = createMemo(() => {
    if (props.tool !== "subagent") return undefined

    return toolMetadata(props.metadata).sessionID || undefined
  })

  const taskHref = createMemo(() => sessionLink(taskId(), data.sessionHref))

  const taskSubtitle = createMemo(() => {
    if (props.tool !== "subagent") return undefined

    return toolInput(props.input).description || taskId()
  })

  const errorSubtitle = createMemo(() => toolErrorSubtitle(props, i18n))
  const error = createMemo(() => toolDisplayError(props))
  const stopped = createMemo(() => stoppedShell({ ...props, metadata: toolMetadata(props.metadata) }))
  const render = createMemo(() => ToolRegistry.render(props.tool) ?? GenericTool)

  return (
    <Show when={!hideQuestion()}>
      <div data-component="tool-part-wrapper" data-timeline-part-id={props.id}>
        <Switch>
          <Match when={stopped()}>
            {(stopped) => (
              <>
                <Dynamic component={render()} {...props} output={stopped().output} />
                <ToolErrorCard tool={props.tool} error={stopped().notice} subtitle={errorSubtitle()} />
              </>
            )}
          </Match>
          <Match when={error()}>
            {(error) => {
              const cleaned = error().replace("Error: ", "")

              if (props.tool === "request_secret" && isCancelledSecretError(props.metadata, cleaned)) {
                return <SecretRequestTool {...props} />
              }

              if (props.tool === "question" && cleaned.includes("dismissed this question")) {
                return (
                  <div style="width: 100%; display: flex; justify-content: flex-end;">
                    <span class="text-13-regular text-v2-text-text-faint cursor-default">
                      {i18n.t("ui.messagePart.questions.dismissed")}
                    </span>
                  </div>
                )
              }

              return (
                <ToolErrorCard
                  tool={props.tool}
                  error={error()}
                  title={
                    props.tool === "websearch"
                      ? webSearchProviderLabel(toolMetadata(props.metadata).provider, i18n)
                      : undefined
                  }
                  defaultOpen={props.defaultOpen}
                  open={props.open}
                  onOpenChange={props.onOpenChange}
                  subtitle={taskSubtitle() ?? errorSubtitle()}
                  href={taskHref()}
                  onSubtitleClick={(event) => {
                    if (!data.navigateToSession) return

                    if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
                    const id = taskId()

                    if (!id) return
                    event.preventDefault()
                    data.navigateToSession(id)
                  }}
                />
              )
            }}
          </Match>
          <Match when={true}>
            <Dynamic component={render()} {...props} />
          </Match>
        </Switch>
        <Show when={!props.grouped}>
          <ToolMcpApp {...props} />
        </Show>
        <ToolResultImages images={props.images ?? []} onContentRendered={props.onContentRendered} />
      </div>
    </Show>
  )
}

// Each branch must stay in sync with its tool trigger's subtitle expression so
// failed rows read like their non-error counterparts ("Shell sleep 30").
export function toolErrorSubtitle(props: ToolProps, i18n: UiI18n) {
  const input = toolInput(props.input)
  const metadata = toolMetadata(props.metadata)

  if (props.tool === "shell") return input.command || metadata.command || undefined

  if (props.tool === "read" || props.tool === "edit" || props.tool === "write") return getFilename(input.path ?? "")

  if (props.tool === "list" || props.tool === "glob" || props.tool === "grep") return displayFolder(input.path)

  if (props.tool === "webfetch") return input.url || undefined

  if (props.tool === "websearch") return input.query || undefined

  if (props.tool === "skill") return skillToolName(input, metadata)

  if (props.tool === "invoke_subagent") return invokeSubagentSubtitle(passthroughToolInput(props))

  if (props.tool === "manage_subagents") return manageSubagentsSubtitle(passthroughToolInput(props))

  if (props.tool === "manage_task") return manageTaskSubtitle(passthroughToolInput(props))

  if (props.tool === "patch") {
    const count = new Set((metadata.files ?? []).flatMap((file) => (changedFileDiff(file) ? [file.file] : []))).size

    if (count === 0) return undefined

    return `${count} ${i18n.plural("ui.common.file", count)}`
  }

  if (props.tool === "question") {
    const count = questions(input).length

    if (count === 0) return undefined

    return `${count} ${i18n.plural("ui.common.question", count)}`
  }

  return undefined
}

export function toolDisplayError(props: ToolProps & { error?: string }) {
  // Code Mode failures render inline in the execution's call list.
  if (props.tool === "execute") return undefined

  if (props.status === "error") return props.error

  return undefined
}

ToolRegistry.register({
  name: "read",
  render(props) {
    const data = useData()
    const i18n = useI18n()
    const image = createMemo(() => (props.status === "completed" ? readImagePath(props.input) : undefined))

    const loaded = createMemo(() => {
      if (props.status !== "completed") return []

      return (toolMetadata(props.metadata).loaded ?? []).flatMap((path) => Option.toArray(decodeString(path)))
    })

    const paths = createMemo(() =>
      loaded().map((filepath) => {
        const relative = relativizeProjectPath(filepath, data.directory)

        return relative === filepath ? relative : relative.replace(/^[/\\]/, "")
      }),
    )

    const marker = "__OPENCODE_LOADED_PATH__"
    const parts = createMemo(() => i18n.t("ui.tool.loadedFile", { path: marker }).split(marker))

    return (
      <>
        <BasicTool
          {...props}
          icon="glasses"
          hasContent={!!image()}
          defer
          onOpenChange={(open) => {
            props.onOpenChange?.(open)
            props.onContentRendered?.()
          }}
          trigger={{
            title: i18n.t("ui.tool.read"),
            subtitle: getFilename(toolInput(props.input).path ?? ""),
            args: readArgs(toolInput(props.input)),
          }}
        >
          <Show when={image()} keyed>
            {(path) => <ReadImage path={path} onContentRendered={props.onContentRendered} />}
          </Show>
        </BasicTool>
        <Show when={paths().length > 0}>
          <div
            data-component="tool-loaded-item"
            aria-label={i18n.t("ui.tool.loadedFile", { path: paths().join(", ") })}
          >
            <span data-slot="tool-loaded-label" aria-hidden="true">
              {parts()[0]?.trim()}
            </span>
            <span data-slot="tool-loaded-value" aria-hidden="true">
              {paths().join(", ")}
            </span>
            <Show when={parts()[1]?.trim()}>
              {(suffix) => (
                <span data-slot="tool-loaded-kind" aria-hidden="true">
                  {suffix()}
                </span>
              )}
            </Show>
          </div>
        </Show>
      </>
    )
  },
})

function ReadImage(props: { path: string; onContentRendered?: () => void }) {
  const markdown = useMarkdown()
  const previewImages = createImagePreview()
  let root!: HTMLDivElement
  createEffect(() => {
    previewImages(root)

    if (!markdown?.readImage) return
    const images = createMarkdownImages(markdown.readImage)
    images.update(root)
    onCleanup(() => images.dispose())
  })
  onMount(() => props.onContentRendered?.())

  return (
    <div ref={root} data-component="read-image">
      <img
        data-local-image={props.path}
        alt={getFilename(props.path)}
        onLoad={() => props.onContentRendered?.()}
        onError={() => props.onContentRendered?.()}
      />
    </div>
  )
}

ToolRegistry.register({
  name: "list",
  render(props) {
    const i18n = useI18n()

    return (
      <BasicTool
        {...props}
        icon="bullet-list"
        hasContent={!!props.output}
        trigger={{
          title: i18n.t("ui.tool.list"),
          subtitle: displayFolder(toolInput(props.input).path),
        }}
      >
        <Show when={props.output}>
          <div
            data-component="tool-output"
            data-scrollable
            tabIndex={-1}
            role="region"
            aria-label={i18n.t("ui.scrollView.ariaLabel")}
          >
            <Markdown text={props.output!} />
          </div>
        </Show>
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "glob",
  render(props) {
    const i18n = useI18n()
    const input = createMemo(() => toolInput(props.input))

    return (
      <BasicTool
        {...props}
        icon="magnifying-glass-menu"
        hasContent={!!props.output}
        trigger={{
          title: i18n.t("ui.tool.glob"),
          subtitle: displayFolder(input().path),
          args: input().pattern === undefined ? [] : ["pattern=" + input().pattern],
        }}
      >
        <Show when={props.output}>
          <div
            data-component="tool-output"
            data-scrollable
            tabIndex={-1}
            role="region"
            aria-label={i18n.t("ui.scrollView.ariaLabel")}
          >
            <Markdown text={props.output!} />
          </div>
        </Show>
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "grep",
  render(props) {
    const i18n = useI18n()
    const input = createMemo(() => toolInput(props.input))

    const args = () => [
      ...(input().pattern === undefined ? [] : ["pattern=" + input().pattern]),
      ...(input().include === undefined ? [] : ["include=" + input().include]),
    ]

    return (
      <BasicTool
        {...props}
        icon="magnifying-glass-menu"
        hasContent={!!props.output}
        trigger={{
          title: i18n.t("ui.tool.grep"),
          subtitle: displayFolder(input().path),
          args: args(),
        }}
      >
        <Show when={props.output}>
          <div
            data-component="tool-output"
            data-scrollable
            tabIndex={-1}
            role="region"
            aria-label={i18n.t("ui.scrollView.ariaLabel")}
          >
            <Markdown text={props.output!} />
          </div>
        </Show>
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "webfetch",
  render(props) {
    const i18n = useI18n()
    const pending = createMemo(() => props.status === "streaming" || props.status === "running")

    const url = createMemo(() => toolInput(props.input).url ?? "")

    return (
      <BasicTool
        {...props}
        hideDetails
        icon="select-element"
        trigger={
          <div data-slot="basic-tool-tool-info-structured">
            <div data-slot="basic-tool-tool-info-main">
              <span data-slot="basic-tool-tool-title">
                <TextShimmer text={i18n.t("ui.tool.webfetch")} active={pending()} />
              </span>
              <Show when={props.status !== "streaming" && url()}>
                <a
                  data-slot="basic-tool-tool-subtitle"
                  class="webfetch-link"
                  href={url()}
                  target="_blank"
                  rel="noopener noreferrer"
                  onClick={(event) => event.stopPropagation()}
                >
                  <span data-slot="webfetch-link-text">{url()}</span>
                  <Icon name="outline-square-arrow" class="webfetch-link-icon" />
                </a>
              </Show>
            </div>
          </div>
        }
      />
    )
  },
})

ToolRegistry.register({
  name: "websearch",
  render(props) {
    const i18n = useI18n()

    const query = createMemo(() => toolInput(props.input).query ?? "")

    const title = createMemo(() => webSearchProviderLabel(toolMetadata(props.metadata).provider, i18n))

    return (
      <BasicTool
        {...props}
        icon="select-element"
        trigger={{
          title: title(),
          subtitle: query(),
          subtitleClass: "exa-tool-query",
        }}
      >
        <ExaOutput output={props.output} />
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "subagent",
  render(props) {
    const data = useData()
    const i18n = useI18n()

    const input = createMemo(() => toolInput(props.input))
    const metadata = createMemo(() => toolMetadata(props.metadata))

    const childSessionId = createMemo(
      () => metadata().sessionID || taskSession(input().description, data.sessionID, data.store.session),
    )

    const title = createMemo(() => taskAgentName(input().agent, data.store.agent) ?? i18n.t("ui.tool.agent.default"))

    const run = createMemo((state: SubagentRunState) => {
      const id = childSessionId()
      const childBusy = !!id && (data.store.session_status[id]?.type ?? "idle") !== "idle"

      return transitionSubagentRun(state, {
        type: "sync",
        props: subagentRunProps({ status: props.status, metadata: metadata() }, childBusy),
      })
    }, INITIAL_SUBAGENT_RUN_STATE)

    const view = createMemo(() => viewSubagentRun(run()))

    const subtitle = createMemo(() => input().description || childSessionId())

    const href = createMemo(() => sessionLink(childSessionId(), data.sessionHref))
    const clickable = createMemo(() => !!(childSessionId() && (data.navigateToSession || href())))

    const open = () => {
      const id = childSessionId()

      if (!id) return
      data.navigateToSession?.(id)
    }

    const navigate = (event: MouseEvent) => {
      if (!data.navigateToSession) return

      if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
      event.preventDefault()
      open()
    }

    const navigateKey = (event: KeyboardEvent) => {
      if (!clickable() || href()) return

      if (event.key !== "Enter" && event.key !== " ") return
      event.preventDefault()
      open()
    }

    const trigger = () => (
      <div data-component="task-tool-card">
        <div data-component="task-tool-surface">
          <div data-slot="basic-tool-tool-info-structured">
            <div data-slot="basic-tool-tool-info-main">
              <Show when={view().running}>
                <SessionProgressIndicatorV2 />
              </Show>
              <span data-component="task-tool-title">{title()}</span>
              <Show when={subtitle()}>
                <span data-slot="basic-tool-tool-subtitle">{subtitle()}</span>
              </Show>
            </div>
            <Show when={clickable()}>
              <div data-component="task-tool-action">
                <Icon name="chevron-right" size="normal" />
              </div>
            </Show>
          </div>
        </div>
      </div>
    )

    return (
      <Show
        when={view().delegating}
        fallback={
          <BasicTool
            icon="task"
            status={view().basicStatus}
            trigger={trigger()}
            hideDetails
            triggerAsLink
            triggerHref={href()}
            clickable={clickable()}
            onTriggerClick={navigate}
            onTriggerKeyDown={navigateKey}
          />
        }
      >
        <div
          data-component="task-tool-delegating"
          class="flex h-9 w-fit max-w-full items-center gap-2 rounded-[8px] bg-v2-background-bg-layer-02 px-3 text-[13px] font-[530] leading-text-compact tracking-[-0.04px] text-v2-text-text-base"
        >
          <SessionProgressIndicatorV2 />
          <span class="min-w-0 truncate">{i18n.t("ui.tool.agent.delegating")}</span>
        </div>
      </Show>
    )
  },
})

export function ConsoleOutput(props: { command?: string; output: string }) {
  const i18n = useI18n()

  return (
    <div data-component="bash-output" data-variant="shell" dir="ltr">
      <div
        data-slot="bash-scroll"
        data-scrollable
        tabIndex={-1}
        role="region"
        aria-label={i18n.t("ui.scrollView.ariaLabel")}
      >
        <Show when={props.command}>
          {(command) => (
            <div data-slot="bash-command">
              <ConsoleCopy text={command()} label={i18n.t("ui.message.copy")} />
              <pre data-slot="bash-pre">
                <code>{command()}</code>
              </pre>
            </div>
          )}
        </Show>
        <Show when={props.output}>
          {(output) => (
            <div data-slot="bash-result">
              <ConsoleCopy text={output()} label={i18n.t("ui.message.copyOutput")} />
              <pre data-slot="bash-pre">
                <code>
                  <LinkedText text={output()} />
                </code>
              </pre>
            </div>
          )}
        </Show>
      </div>
    </div>
  )
}

// The button sits beside its section's <pre>, not inside it, so selecting and copying text never picks it up.
export function ConsoleCopy(props: { text: string; label: string }) {
  const i18n = useI18n()
  const copy = createCopyFeedback()
  const label = () => (copy.copied() ? i18n.t("ui.message.copied") : props.label)

  return (
    <div data-slot="bash-copy">
      <Tooltip value={label()} placement="top" forceOpen={copy.copied() || undefined}>
        <IconButton
          icon={<Icon name={copy.copied() ? "check" : "copy"} />}
          size="normal"
          variant="ghost-muted"
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => copy.copy(props.text)}
          aria-label={label()}
        />
      </Tooltip>
    </div>
  )
}

ToolRegistry.register({
  name: "execute",
  render(props) {
    const i18n = useI18n()
    const data = useData()
    const dialog = useDialog()
    const pending = () => props.status === "streaming" || props.status === "running"
    const count = createMemo(() => executeToolCallCount(props.metadata))
    const subtitle = createMemo(() => executeToolSubtitle(props.metadata))
    // `full_codemode` draws the flat layout: a static title over steps that always show, Output after its changes.
    const flat = () => data.flag("full_codemode")
    const code = createMemo(() => (toolInput(props.input).code ?? "").trimEnd())

    // A runtime failure shows its output on the failing row; a successful script shows its result below the calls.
    const error = createMemo(() => {
      if (props.status !== "error" && props.metadata.error !== true) return undefined
      const fallback = i18n.t("ui.toolErrorCard.failed")
      const text = stripAnsi((props.status === "error" ? props.error : undefined) || props.output || fallback)

      return text.replace(/^Error:\s*/, "").trim() || fallback
    })

    const output = createMemo(() => scriptOutputText(props.status, props.output, props.metadata))
    // When its changes are drawn right after it, its Output row follows them: steps, changes, then Output.
    const placement = useContext(ScriptOutputContext)
    const outputHere = () => !!output() && !(flat() && props.id && placement.afterChanges(props.id))

    // A runtime failure belongs to the call that raised it; scripts can also fail outside any call.
    const owner = createMemo(() => executeToolErrorIndex(props.metadata))

    // A script can make thousands of calls, and a row costs as much to style as a line of a diff, so the list shows the
    // latest and reveals earlier ones on request.
    const [shown, setShown] = createSignal(executeCallsShown)
    const hidden = createMemo(() => Math.max(0, count() - shown()))
    const visible = createMemo(() => executeToolCalls(props.metadata, hidden()))

    const reveal = (event: { currentTarget: HTMLElement }) => {
      const list = event.currentTarget.parentElement
      setShown((count) => count + executeCallsRevealed)

      // The button leaves with the last hidden call, so focus moves on to the first call rather than the page.
      if (hidden() === 0) list?.querySelector<HTMLElement>('[data-slot="execute-tool-call"][tabindex]')?.focus()
    }

    const sawPending = pending()
    // A shimmer is six elements; a group opens dozens of finished scripts, so only one that ran while shown gets it.
    const shimmered = createMemo((was: boolean) => was || pending(), false)

    // The script is complete once the call leaves streaming, so the dialog can show it while it runs.
    const viewable = () => props.status !== "streaming" && !!code()

    const openDetails = () =>
      dialog.show(() => <ExecuteDetails code={code()} output={output()} error={error()} status={props.status} />)

    // Flat, the title is static and the calls always show under it: the block never collapses, whatever the timeline asks.
    return (
      <BasicTool
        {...props}
        icon="terminal"
        rail={false}
        hasContent={count() > 0 || !!error() || outputHere()}
        compact
        allowOpenWhilePending
        locked={flat() || props.locked}
        open={flat() ? true : props.open}
        forceOpen={flat() || props.forceOpen}
        onOpenChange={flat() ? undefined : props.onOpenChange}
        trigger={(open) => (
          <div data-slot="basic-tool-tool-info-structured">
            <div data-slot="basic-tool-tool-info-main">
              <span data-slot="basic-tool-tool-title" data-execute-title={flat() ? "" : undefined}>
                <Show when={shimmered()} fallback={i18n.t("ui.tool.execute")}>
                  <TextShimmer text={i18n.t("ui.tool.execute")} active={pending()} />
                </Show>
              </span>
              <Show when={!flat() && !open() && subtitle()}>
                {(text) => <ShellSubmessage text={text()} animate={sawPending} />}
              </Show>
            </div>
          </div>
        )}
        action={
          viewable() ? (
            <Tooltip value={i18n.t("ui.tool.execute.viewCode")} placement="top">
              <IconButton
                icon={<Icon name="code" />}
                size="normal"
                variant="ghost"
                aria-label={i18n.t("ui.tool.execute.viewCode")}
                aria-haspopup="dialog"
                onClick={openDetails}
              />
            </Tooltip>
          ) : undefined
        }
      >
        <div data-component="execute-tool-calls" data-execute-layout={flat() ? "flat" : undefined}>
          <Show when={hidden()}>
            {(count) => (
              <button type="button" data-slot="execute-tool-call-more" onClick={reveal}>
                {i18n.plural("ui.common.moreCount", count())}
              </button>
            )}
          </Show>
          <Index each={visible()}>
            {(item) => (
              <ExecuteCallRow call={item().call} error={item().index === owner() ? error() : undefined} flat={flat()} />
            )}
          </Index>
          {/* A failure with no call, or one that belongs to a call still hidden above, shows on its own. */}
          <Show when={owner() < hidden() && error()}>{(text) => <ExecuteCallRow error={text()} flat={flat()} />}</Show>
          <Show when={outputHere() && output()}>{(value) => <ExecuteOutputRow output={value()} flat={flat()} />}</Show>
        </div>
      </BasicTool>
    )
  },
})

const executeCallsShown = 10

const executeCallsRevealed = 50

export function ExecuteDetails(props: { code: string; output: string; error?: string; status?: string }) {
  const i18n = useI18n()
  const fileComponent = useFileComponent()
  const lineCount = (text: string) => text.split("\n").length

  // Code Mode returns structured results as compact JSON; show those indented, and highlight a bare JSON result.
  const output = createMemo(() => formatExecuteOutput(props.output))

  // Code and output/error share one number gutter, sized to the longer block, so their content starts on the same column.
  const numberDigits = () =>
    String(
      Math.max(
        lineCount(props.code),
        props.error ? lineCount(props.error) : props.output ? lineCount(output().text) : 0,
      ),
    ).length

  const statusLabel = () =>
    props.error
      ? i18n.t("ui.toolErrorCard.failed")
      : props.status === "running"
        ? i18n.t("ui.tool.execute.running")
        : i18n.t("ui.tool.execute.completed")

  return (
    <Dialog size="large" fit>
      <DialogHeader>
        <div data-slot="execute-details-title">
          <DialogTitle>{i18n.t("ui.tool.execute")}</DialogTitle>
          <Badge variant={props.error ? "danger" : "neutral"}>{statusLabel()}</Badge>
        </div>
      </DialogHeader>
      <DialogBody class="min-h-0">
        <div data-component="execute-details" style={{ "--execute-details-number-width": `${numberDigits()}ch` }}>
          <ExecuteDetailsSection
            label={i18n.t("ui.tool.execute.code")}
            copy={props.code}
            copyLabel={i18n.t("ui.tool.execute.copyCode")}
          >
            <Dynamic
              component={fileComponent}
              mode="text"
              file={{ name: "execute.js", contents: props.code, cacheKey: checksum(props.code) }}
              overflow="wrap"
              lineHoverHighlight="disabled"
            />
          </ExecuteDetailsSection>
          <Show
            when={props.error}
            fallback={
              <Show when={props.output}>
                <ExecuteDetailsSection
                  label={i18n.t("ui.tool.execute.output")}
                  copy={output().text}
                  copyLabel={i18n.t("ui.tool.execute.copyOutput")}
                >
                  <Dynamic
                    component={fileComponent}
                    mode="text"
                    file={{
                      name: output().json !== undefined && output().rest === undefined ? "output.json" : "output.txt",
                      contents: output().text,
                      cacheKey: checksum(output().text),
                    }}
                    overflow="wrap"
                    lineHoverHighlight="disabled"
                  />
                </ExecuteDetailsSection>
              </Show>
            }
          >
            {(error) => (
              <ExecuteDetailsSection
                label={i18n.t("ui.tool.execute.error")}
                copy={error()}
                copyLabel={i18n.t("ui.toolErrorCard.copyError")}
              >
                <div data-tone="danger">
                  <Dynamic
                    component={fileComponent}
                    mode="text"
                    file={{ name: "error.txt", contents: error(), cacheKey: checksum(error()) }}
                    overflow="wrap"
                    lineHoverHighlight="disabled"
                  />
                </div>
              </ExecuteDetailsSection>
            )}
          </Show>
        </div>
      </DialogBody>
    </Dialog>
  )
}

function ExecuteDetailsSection(props: { label: string; copy: string; copyLabel: string; children: JSX.Element }) {
  const i18n = useI18n()
  const copy = createCopyFeedback()

  return (
    <section data-slot="execute-details-section">
      <header data-slot="execute-details-section-header">
        <span data-slot="execute-details-section-label">{props.label}</span>
        <Tooltip
          value={copy.copied() ? i18n.t("ui.message.copied") : props.copyLabel}
          placement="top"
          forceOpen={copy.copied() || undefined}
        >
          <IconButton
            icon={<Icon name={copy.copied() ? "check" : "copy"} />}
            size="normal"
            variant="ghost-muted"
            aria-label={copy.copied() ? i18n.t("ui.message.copied") : props.copyLabel}
            onClick={() => copy.copy(props.copy)}
          />
        </Tooltip>
      </header>
      <div data-slot="execute-details-source">{props.children}</div>
    </section>
  )
}

// Whether the press that ends on `row` selected text in it, which the row keeps rather than toggling. A selection that
// neither starts nor ends in the row is not that press's: a text field keeps its selection after focus leaves it, and a
// press on a row the host made non-selectable clears nothing.
function selectsRowText(row: HTMLElement) {
  const selection = window.getSelection()

  if (!selection || selection.isCollapsed) return false

  return row.contains(selection.anchorNode) || row.contains(selection.focusNode)
}

function ExecuteOutputRow(props: { output: string; flat?: boolean }) {
  const i18n = useI18n()
  const [open, setOpen] = createSignal(false)
  const text = createMemo(() => formatExecuteOutput(props.output).text)

  const toggle = (event: { currentTarget: HTMLElement }) => {
    if (selectsRowText(event.currentTarget)) return
    setOpen((value) => !value)
  }

  return (
    <div data-slot="execute-tool-call-item">
      <div
        data-slot="execute-tool-call"
        data-kind="output"
        role="button"
        tabIndex={0}
        aria-expanded={open()}
        onClick={toggle}
        onKeyDown={(event) => {
          if (event.key !== "Enter" && event.key !== " ") return
          event.preventDefault()
          toggle(event)
        }}
      >
        <Show when={!props.flat}>
          <span data-slot="execute-tool-call-marker">
            <span data-slot="execute-tool-call-arrow">›</span>
          </span>
        </Show>
        <span data-slot="execute-tool-call-name">{i18n.t("ui.tool.execute.output")}</span>
        <span data-slot="execute-tool-call-args">
          {i18n.plural("ui.tool.execute.lines", text().split("\n").length)}
        </span>
      </div>
      <Show when={open()}>
        <div data-slot="execute-tool-output">
          <ConsoleOutput output={text()} />
        </div>
      </Show>
    </div>
  )
}

function ExecuteCallRow(props: { call?: ExecuteToolCall; error?: string; flat?: boolean }) {
  const [open, setOpen] = createSignal(false)
  const args = createMemo(() => (props.call ? executeToolCallArgs(props.call) : []))
  const input = createMemo(() => Object.entries(props.call?.input ?? {}))
  const failed = () => !props.call || props.call.status === "error"
  const expandable = () => input().length > 0 || !!props.error
  const summary = () => (props.call ? args().join(", ") : props.error?.split("\n", 1)[0])
  // Only a call that ran while shown gets a shimmer, kept so it fades out when the call finishes.
  const shimmered = createMemo((was: boolean) => was || props.call?.status === "running", false)

  const toggle = (event: { currentTarget: HTMLElement }) => {
    if (!expandable() || selectsRowText(event.currentTarget)) return
    setOpen((value) => !value)
  }

  return (
    <div data-slot="execute-tool-call-item">
      <div
        data-slot="execute-tool-call"
        data-status={failed() ? "error" : props.call?.status}
        data-expanded={open() ? "true" : undefined}
        dir="ltr"
        role={expandable() ? "button" : undefined}
        tabIndex={expandable() ? 0 : undefined}
        aria-expanded={expandable() ? open() : undefined}
        onClick={toggle}
        onKeyDown={(event) => {
          if (event.key !== "Enter" && event.key !== " ") return
          event.preventDefault()
          toggle(event)
        }}
      >
        <Show when={!props.flat}>
          <Show when={failed()} fallback={<span data-slot="execute-tool-call-marker">›</span>}>
            <span data-slot="execute-tool-call-marker">
              <Icon name="outline-hexagonal-warning" size="small" />
            </span>
          </Show>
        </Show>
        <Show when={props.call}>
          {(call) => (
            <span data-slot="execute-tool-call-name">
              <Show when={shimmered()} fallback={call().tool}>
                <TextShimmer text={call().tool} active={call().status === "running"} />
              </Show>
            </span>
          )}
        </Show>
        {/* Flat, after the name, so every call's name lines up with the title; a failure without a call leads with it. */}
        <Show when={props.flat && failed()}>
          <span data-slot="execute-tool-call-marker">
            <Icon name="outline-hexagonal-warning" size="small" />
          </span>
        </Show>
        <Show when={!open() && summary()}>
          {(text) => (
            <span data-slot="execute-tool-call-args" title={text()}>
              {props.call ? `[${text()}]` : text()}
            </span>
          )}
        </Show>
        <Show when={props.error}>
          <span data-slot="execute-tool-call-arrow">›</span>
        </Show>
      </div>
      <Show when={open()}>
        <Show when={input().length > 0}>
          <dl data-slot="execute-tool-call-input" dir="ltr">
            <For each={input()}>
              {([key, value]) => (
                <div data-slot="execute-tool-call-input-entry">
                  <dt>{key}:</dt>
                  <dd>{Option.getOrElse(decodeString(value), () => JSON.stringify(value, null, 2))}</dd>
                </div>
              )}
            </For>
          </dl>
        </Show>
        <Show when={props.error}>
          {(error) => (
            <div data-slot="execute-tool-error" dir="ltr">
              <LinkedText text={error()} />
            </div>
          )}
        </Show>
      </Show>
    </div>
  )
}

ToolRegistry.register({
  name: "shell",
  render(props) {
    const i18n = useI18n()
    const data = useData()

    const runProps = () =>
      shellRunProps(
        {
          status: props.status,
          input: toolInput(props.input),
          metadata: toolMetadata(props.metadata),
          output: props.output,
        },
        (id) => data.shellRunning?.(id) === true,
      )

    const [run, setRun] = createSignal(createShellRunState(untrack(runProps)))

    const dispatch = (event: ShellRunEvent) => {
      const next = transitionShellRun(untrack(run), event)

      if (next !== untrack(run)) setRun(next)
    }

    // Synchronous, so the row never renders a pass with the previous phase.
    createComputed(on(runProps, (value) => dispatch({ type: "sync", props: value }), { defer: true }))
    const view = createMemo(() => viewShellRun(run()))
    // The trigger animates the command in only when the row mounted while the model was still writing it.
    const animateCommand = untrack(run).status === "writing"

    function Output() {
      const followID = createMemo(() => view().follow?.id)
      const followRunning = createMemo(() => view().follow?.running === true)

      createEffect(() => {
        const id = followID()
        const load = data.shellOutput

        if (id === undefined || !load) return

        const follower = createShellFollower({
          id,
          directory: data.directory,
          running: untrack(followRunning),
          load,
          onOutput: (output) => dispatch({ type: "output.received", shellID: id, output }),
        })

        createEffect(on(followRunning, (running) => follower.setRunning(running), { defer: true }))
        onCleanup(follower.dispose)
      })

      return <ConsoleOutput command={view().command} output={view().output} />
    }

    return (
      <BasicTool
        {...props}
        status={view().basicStatus}
        icon="terminal"
        rail={false}
        hasContent
        compact
        allowOpenWhilePending
        trigger={(open) => (
          <div data-slot="basic-tool-tool-info-structured">
            <div data-slot="basic-tool-tool-info-main">
              <span data-slot="basic-tool-tool-title">
                <TextShimmer text={i18n.t("ui.tool.shell")} active={view().pending} />
              </span>
              <Show when={!open()}>
                <Show
                  when={view().command}
                  fallback={
                    <Show when={view().writingPlaceholder}>
                      <span data-slot="basic-tool-tool-subtitle">{i18n.t("ui.tool.shell.writingCommand")}</span>
                    </Show>
                  }
                >
                  {(command) => <ShellSubmessage text={command()} animate={animateCommand} />}
                </Show>
              </Show>
            </div>
          </div>
        )}
      >
        <Output />
      </BasicTool>
    )
  },
})

export function SessionShellMessage(props: {
  message: SessionMessageShell
  defaultOpen?: boolean
  open?: boolean
  onOpenChange?: (open: boolean) => void
}) {
  const i18n = useI18n()
  const render = ToolRegistry.render("shell") ?? GenericTool

  const error = createMemo(() => {
    const message = props.message

    if (message.status === "timeout") return i18n.t("ui.tool.shell.timeout")

    if (message.status === "killed") return i18n.t("ui.tool.shell.cancelled")

    if (message.status !== "exited" || message.exit === undefined || message.exit === 0) return

    return i18n.t("ui.tool.shell.exit", { code: message.exit })
  })

  return (
    <div data-component="session-shell-message" data-timeline-part-id={props.message.id}>
      <Dynamic
        component={render}
        tool="shell"
        input={{ command: props.message.command }}
        metadata={{
          shellID: props.message.shellID,
          status: props.message.status,
          exit: props.message.exit,
          truncated: props.message.output?.truncated,
        }}
        output={props.message.output?.output}
        status={props.message.status === "running" ? "running" : "completed"}
        defaultOpen={props.defaultOpen}
        open={props.open}
        onOpenChange={props.onOpenChange}
      />
      <Show when={error()}>
        {(error) => <ToolErrorCard tool="shell" error={error()} subtitle={props.message.command} />}
      </Show>
    </div>
  )
}

ToolRegistry.register({
  name: "edit",
  render(props) {
    const i18n = useI18n()
    const fileComponent = useFileComponent()
    const input = createMemo(() => toolInput(props.input))
    const metadata = createMemo(() => toolMetadata(props.metadata))
    const inputPath = () => input().path ?? ""
    const diff = createMemo(() => metadata().files?.find(changedFileDiff))
    const diagnostics = createMemo(() => getDiagnostics(metadata().diagnostics, inputPath()))
    const path = createMemo(() => diff()?.file ?? inputPath())

    const pending = () => props.status === "streaming" || props.status === "running"

    const diffSource = createMemo(
      () => {
        const source = diff()

        if (!source) return undefined

        return { file: source.file, patch: source.patch }
      },
      undefined,
      {
        equals: (a, b) => a?.file === b?.file && a?.patch === b?.patch,
      },
    )

    const fileCompProps = createMemo(() => {
      try {
        const source = diffSource()

        if (source) {
          const fileDiff = resolveFileDiff(source)

          if (fileDiff) return { fileDiff, hunkSeparators: fileDiff.isPartial ? "simple" : "line-info-basic" }
        }
      } catch {}

      return {
        before: {
          name: path(),
          contents: input().oldString ?? "",
        },
        after: {
          name: path(),
          contents: input().newString ?? "",
        },
      }
    })

    return (
      <div data-component="edit-tool">
        <FileTool {...props} title={i18n.t("ui.messagePart.title.edit")} count={path() ? 1 : 0}>
          <Show when={path()}>
            <ToolFileAccordion
              path={path()}
              defaultOpen={props.defaultOpen}
              open={props.open}
              onOpenChange={props.onOpenChange}
              forceOpen={props.forceOpen}
              defer={props.deferContent !== false}
              actions={
                <Show when={!pending() ? diff() : undefined}>
                  {(diff) => <DiffChanges appearance="standard" changes={diff()} />}
                </Show>
              }
            >
              <div data-component="edit-content">
                <Dynamic
                  component={fileComponent}
                  mode="diff"
                  virtualize={props.virtualizeDiff}
                  onRendered={props.onContentRendered}
                  {...fileCompProps()}
                />
              </div>
            </ToolFileAccordion>
          </Show>
          <DiagnosticsDisplay diagnostics={diagnostics()} />
        </FileTool>
      </div>
    )
  },
})

ToolRegistry.register({
  name: "write",
  render(props) {
    const fileComponent = useFileComponent()
    const path = createMemo(() => toolInput(props.input).path ?? "")
    const content = createMemo(() => toolInput(props.input).content ?? "")
    const diagnostics = createMemo(() => getDiagnostics(toolMetadata(props.metadata).diagnostics, path()))

    return (
      <div data-component="write-tool">
        <Show when={content() && path()}>
          <ToolFileAccordion
            path={path()}
            defaultOpen={props.defaultOpen}
            open={props.open}
            onOpenChange={props.onOpenChange}
            forceOpen={props.forceOpen}
            defer={props.deferContent !== false}
          >
            <div data-component="write-content">
              <Dynamic
                component={fileComponent}
                mode="text"
                file={{
                  name: path(),
                  contents: content(),
                  cacheKey: checksum(content()),
                }}
                overflow="scroll"
                onRendered={props.onContentRendered}
              />
            </div>
          </ToolFileAccordion>
        </Show>
        <DiagnosticsDisplay diagnostics={diagnostics()} />
      </div>
    )
  },
})

ToolRegistry.register({
  name: "patch",
  render(props) {
    const i18n = useI18n()
    const fileComponent = useFileComponent()

    const files = createMemo(
      () =>
        props.pendingFiles?.map((path) => ({
          path,
          type: "update" as const,
          additions: 0,
          deletions: 0,
          views: [],
        })) ?? patchFileGroups(props.metadata.files),
    )

    const title = createMemo(() => {
      if (props.tool === "edit") return i18n.t("ui.messagePart.title.edit")

      if (props.tool === "write") return i18n.t("ui.messagePart.title.write")

      return i18n.t("ui.tool.patch")
    })

    return (
      <div data-component="apply-patch-tool">
        <Show when={files().length > 0} fallback={<FileTool {...props} title={title()} count={0} />}>
          <FileAccordionGroup>
            <Index each={files()}>
              {(file) => {
                // Each file opens on its own: the owner's `fileOpen` controls it, otherwise it keeps its own state.
                const disclosure = createDisclosure({
                  open: () => (props.fileOpen ? props.fileOpen(file().path) === true : undefined),
                  defer: () => props.deferContent !== false,
                  onOpenChange: (open) => props.onFileOpenChange?.(file().path, open),
                })

                return (
                  <FileAccordionItem
                    open={disclosure.open()}
                    onOpenChange={disclosure.setOpen}
                    type={file().type}
                    header={
                      <div data-slot="apply-patch-trigger-content">
                        <div data-slot="apply-patch-file-info">
                          <FileIcon node={{ path: file().path, type: "file" }} />
                          <div data-slot="apply-patch-file-name-container">
                            <Show when={file().path.includes("/")}>
                              <span data-slot="apply-patch-directory">{`\u202A${displayDirectory(file().path)}\u202C`}</span>
                            </Show>
                            <span data-slot="apply-patch-filename">{getFilename(file().path)}</span>
                          </div>
                        </div>
                        <div data-slot="apply-patch-trigger-actions">
                          <Switch>
                            <Match when={file().type === "add"}>
                              <span data-slot="apply-patch-change" data-type="added">
                                {i18n.t("ui.patch.action.created")}
                              </span>
                            </Match>
                            <Match when={file().type === "delete"}>
                              <span data-slot="apply-patch-change" data-type="removed">
                                {i18n.t("ui.patch.action.deleted")}
                              </span>
                            </Match>
                            <Match when={true}>
                              <DiffChanges
                                appearance="standard"
                                changes={{ additions: file().additions, deletions: file().deletions }}
                              />
                            </Match>
                          </Switch>
                          <Icon name="chevron-grabber-vertical" />
                        </div>
                      </div>
                    }
                  >
                    <Show when={disclosure.mounted()}>
                      <For each={file().views}>
                        {(view) => (
                          <div data-component="apply-patch-file-diff">
                            <Dynamic
                              component={fileComponent}
                              mode="diff"
                              virtualize={props.virtualizeDiff}
                              fileDiff={view.fileDiff}
                              hunkSeparators={view.fileDiff.isPartial ? "simple" : "line-info-basic"}
                              onRendered={props.onContentRendered}
                            />
                          </div>
                        )}
                      </For>
                    </Show>
                  </FileAccordionItem>
                )
              }}
            </Index>
          </FileAccordionGroup>
        </Show>
      </div>
    )
  },
})

ToolRegistry.register({
  name: "question",
  render(props) {
    const i18n = useI18n()

    const items = createMemo(() => questions(toolInput(props.input)))

    const answers = createMemo(() =>
      (toolMetadata(props.metadata).answers ?? []).flatMap((answer) => Option.toArray(decodeAnswer(answer))),
    )

    const completed = createMemo(() => answers().length > 0)

    const subtitle = createMemo(() => {
      const count = items().length

      if (count === 0) return ""

      if (completed()) return i18n.t("ui.question.subtitle.answered", { count })

      return `${count} ${i18n.plural("ui.common.question", count)}`
    })

    return (
      <BasicTool
        {...props}
        defaultOpen={completed()}
        icon="comment"
        trigger={{
          title: i18n.t("ui.tool.questions"),
          subtitle: subtitle(),
        }}
      >
        <Show when={completed()}>
          <div data-component="question-answers">
            <For each={items()}>
              {(q, i) => {
                const answer = () => answers()[i()] ?? []

                return (
                  <div data-slot="question-answer-item">
                    <div data-slot="question-text">
                      <LinkedText text={q.question} />
                    </div>
                    <div data-slot="answer-text">{answer().join(", ") || i18n.t("ui.question.answer.none")}</div>
                  </div>
                )
              }}
            </For>
          </div>
        </Show>
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "skill",
  render(props) {
    const i18n = useI18n()
    const name = createMemo(() => skillToolName(toolInput(props.input), toolMetadata(props.metadata)))
    const running = createMemo(() => props.status === "streaming" || props.status === "running")
    const marker = "__OPENCODE_LOADED_SKILL__"
    const parts = createMemo(() => i18n.t("ui.tool.loadedSkill", { name: marker }).split(marker))

    return (
      <Show when={name()} fallback={<TextShimmer text={i18n.t("ui.tool.skill")} active={running()} />}>
        {(name) => (
          <div data-component="tool-loaded-item" aria-label={i18n.t("ui.tool.loadedSkill", { name: name() })}>
            <span data-slot="tool-loaded-label" aria-hidden="true">
              {parts()[0].trim()}
            </span>
            <span data-slot="tool-loaded-value" aria-hidden="true">
              <TextShimmer as="span" text={name()} active={running()} />
            </span>
            <Show when={parts()[1]?.trim()}>
              {(suffix) => (
                <span data-slot="tool-loaded-kind" aria-hidden="true">
                  {suffix()}
                </span>
              )}
            </Show>
          </div>
        )}
      </Show>
    )
  },
})

function ScrollableToolOutput(props: { text: string }) {
  const i18n = useI18n()

  return (
    <div
      data-component="tool-output"
      data-scrollable
      tabIndex={-1}
      role="region"
      aria-label={i18n.t("ui.scrollView.ariaLabel")}
    >
      <Markdown text={props.text} />
    </div>
  )
}

function formatSectionList(sections: readonly (string | undefined)[]) {
  const present = sections.flatMap((section) => {
    const trimmed = section?.trim()

    return trimmed ? [trimmed] : []
  })

  return present.length > 0 ? present.join("\n\n---\n\n") : undefined
}

function invokeSubagentSubtitle(input: ToolInput) {
  if (input.role && input.type) return `${input.role} (${input.type})`

  return input.role || input.type || undefined
}

function manageSubagentsSubtitle(input: ToolInput) {
  const count = input.conversationIds?.length ?? 0

  if (input.action && count > 0) return `${input.action} · ${count}`

  return input.action || undefined
}

function manageTaskSubtitle(input: ToolInput) {
  const parts = [input.action, input.taskId].filter((value): value is string => Boolean(value))

  return parts.length > 0 ? parts.join(" · ") : undefined
}

function passthroughToolInput(props: Pick<ToolProps, "input" | "metadata">): ToolInput {
  const input = toolInput(props.input)
  const extra = toolMetadata(props.metadata).acpInput

  if (!extra) return input

  return { ...toolInput(extra), ...input }
}

ToolRegistry.register({
  name: "invoke_subagent",
  render(props) {
    const i18n = useI18n()
    const input = createMemo(() => passthroughToolInput(props))

    const args = createMemo(() => {
      const current = input()

      return [
        ...(current.model && current.model !== "inherit" ? [`model=${current.model}`] : []),
        ...(current.workspace && current.workspace !== "inherit" ? [`workspace=${current.workspace}`] : []),
      ]
    })

    const body = createMemo(() => formatSectionList([input().prompt, props.output]))

    return (
      <BasicTool
        {...props}
        icon="task"
        hasContent={!!body()}
        trigger={{
          title: i18n.t("ui.tool.launchSubagent"),
          subtitle: invokeSubagentSubtitle(input()),
          args: args(),
        }}
      >
        <Show when={body()}>{(text) => <ScrollableToolOutput text={text()} />}</Show>
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "manage_subagents",
  render(props) {
    const i18n = useI18n()
    const input = createMemo(() => passthroughToolInput(props))

    const body = createMemo(() => {
      const ids = (input().conversationIds ?? []).flatMap((id) => Option.toArray(decodeString(id)))

      return formatSectionList([ids.length > 0 ? ids.map((id) => `- \`${id}\``).join("\n") : undefined, props.output])
    })

    return (
      <BasicTool
        {...props}
        icon="task"
        hasContent={!!body()}
        trigger={{
          title: i18n.t("ui.tool.manageSubagents"),
          subtitle: manageSubagentsSubtitle(input()),
        }}
      >
        <Show when={body()}>{(text) => <ScrollableToolOutput text={text()} />}</Show>
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "manage_task",
  render(props) {
    const i18n = useI18n()
    const input = createMemo(() => passthroughToolInput(props))

    const body = createMemo(() => {
      const payload = input().input

      const serialized =
        payload === undefined
          ? undefined
          : Option.getOrElse(decodeString(payload), () => `\`\`\`json\n${JSON.stringify(payload, null, 2)}\n\`\`\``)

      return formatSectionList([serialized, props.output])
    })

    return (
      <BasicTool
        {...props}
        icon="console"
        hasContent={!!body()}
        trigger={{
          title: i18n.t("ui.tool.manageTask"),
          subtitle: manageTaskSubtitle(input()),
        }}
      >
        <Show when={body()}>{(text) => <ScrollableToolOutput text={text()} />}</Show>
      </BasicTool>
    )
  },
})

ToolRegistry.register({
  name: "request_secret",
  render: SecretRequestTool,
})

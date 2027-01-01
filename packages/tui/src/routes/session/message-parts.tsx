import { createMemo, createSignal, Match, Show, Switch } from "solid-js"
import { RGBA, TextAttributes, type BoxRenderable, type MouseEvent } from "@opentui/core"
import { useRenderer, type JSX } from "@opentui/solid"
import type {
  SessionMessageAssistant,
  SessionMessageAssistantReasoning,
  SessionMessageAssistantText,
} from "@opencode/client"
import { viewerMedia, type MediaItem } from "../../component/media/model"
import { MediaStrip } from "../../component/media/strip"
import { useTranscriptMedia } from "../../config/flag"
import { Spinner } from "../../component/spinner"
import { useMedia } from "../../context/media"
import { createSyntaxStyleMemo, useTheme, useThemes } from "../../context/theme"
import { reasoningSummary } from "../../context/thinking"
import { useOptionalPlugin, usePlugin } from "../../plugin/context"
import { SplitBorder } from "../../ui/border"
import { Locale } from "../../util/locale"
import { inPart } from "./gallery"
import { use } from "./render-context"
import { generateThinkingSyntax } from "./thinking-syntax"
import { canonicalToolName } from "../../util/tool-display"
import { useSessionLinks } from "../../ui/session-link"
import { createInlineMath, useInlineMath } from "../../ui/inline-math"
import { useFindHighlight } from "./find-view"
import { executionTimestamp, type ExecutionTime } from "./timestamp"

export const INLINE_TOOL_ICON_WIDTH = 2

const toolDisplays = new Set([
  "shell",
  "glob",
  "read",
  "grep",
  "webfetch",
  "websearch",
  "write",
  "edit",
  "subagent",
  "execute",
  "patch",
  "todowrite",
  "question",
  "skill",
])

export function toolDisplay(tool: string) {
  const normalized = canonicalToolName(tool)
  return toolDisplays.has(normalized) ? normalized : "generic"
}

export function ReasoningPart(props: {
  last: boolean
  part: SessionMessageAssistantReasoning
  message: SessionMessageAssistant
}) {
  const theme = useTheme()
  const ctx = use()
  // Collapsed by default in hide mode: a single line throughout, so the
  // layout never shifts. Click to open the full markdown block, click to close.
  const [expanded, setExpanded] = createSignal(false)

  const content = createMemo(() => reasoningContent(props.part))
  const isDone = createMemo(
    () => props.part.time?.completed !== undefined || props.message.time.completed !== undefined,
  )
  const inMinimal = createMemo(() => ctx.thinkingMode() === "hide")
  const duration = createMemo(() => {
    const end = props.part.time?.completed ?? props.message.time.completed
    const start = props.part.time?.created ?? props.message.time.created
    return end === undefined ? 0 : Math.max(0, end - start)
  })
  const summary = createMemo(() => reasoningSummary(content()))
  const toggle = () => {
    if (!inMinimal()) return
    setExpanded((prev) => !prev)
  }

  return (
    <Show when={content()}>
      <box paddingLeft={3} flexDirection="column" flexShrink={0}>
        <box
          border={!inMinimal() || expanded() ? ["left"] : undefined}
          customBorderChars={SplitBorder.customBorderChars}
          borderColor={theme.decrease(theme.background.base)}
          paddingLeft={!inMinimal() || expanded() ? 1 : 0}
        >
          <box onMouseUp={toggle}>
            <TimedRow time={ctx.config.session.timestamps ? props.part.time : undefined}>
              <ReasoningHeader
                toggleable={inMinimal()}
                open={!inMinimal() || expanded()}
                done={isDone()}
                title={inMinimal() && !expanded() ? summary().title : null}
                duration={isDone() ? Locale.duration(duration()) : undefined}
              />
            </TimedRow>
          </box>
        </box>
        <Show when={!inMinimal() || expanded()}>
          <box marginTop={1}>
            <box
              border={["left"]}
              customBorderChars={SplitBorder.customBorderChars}
              borderColor={theme.decrease(theme.background.base)}
              paddingLeft={inMinimal() ? 3 : 1}
            >
              <ReasoningBody content={content()} streaming={!isDone()} sourceStreaming={true} />
            </box>
          </box>
        </Show>
      </box>
    </Show>
  )
}

/**
 * Reasoning in the reasoning colors. Rendered mode draws it with OpenTUI's native Markdown, as answers are drawn, so
 * none of it goes to the highlighter; source mode keeps the highlighted Markdown source.
 */
export function ReasoningBody(props: { content: string; streaming: boolean; sourceStreaming: boolean }) {
  const ctx = use()
  const theme = useTheme()
  const { currentSyntax: syntax } = useThemes()
  const renderer = useRenderer()
  const thinkingSyntax = createSyntaxStyleMemo(() =>
    generateThinkingSyntax(syntax(), theme.text.muted, renderer.nativeScene),
  )
  const plugins = useOptionalPlugin()
  const math = createInlineMath(() => plugins?.inlineMath())
  return (
    <Show
      when={ctx.markdownMode() === "rendered"}
      fallback={
        <code
          filetype="markdown"
          drawUnstyledText={false}
          streaming={props.sourceStreaming}
          syntaxStyle={thinkingSyntax()}
          content={props.content}
          conceal={false}
          fg={theme.text.muted}
        />
      }
    >
      {/* Configure custom nodes before parsing; apply content before streaming so completion keeps the final tokens. */}
      <markdown
        ref={math}
        syntaxStyle={thinkingSyntax()}
        renderBlock={plugins?.markdown()}
        content={props.content}
        streaming={props.streaming}
        tableOptions={{ style: "grid", cellPaddingX: 1, borderColor: theme.border.base }}
        conceal={true}
        fg={theme.text.muted}
      />
    </Show>
  )
}

export function reasoningContent(part: SessionMessageAssistantReasoning) {
  // OpenRouter encrypts some reasoning blocks; drop the placeholder.
  return part.text.replace("[REDACTED]", "").trim()
}

function ReasoningHeader(props: {
  toggleable: boolean
  open: boolean
  done: boolean
  title: string | null
  duration?: string
}) {
  const theme = useTheme()
  const fg = () =>
    props.open
      ? RGBA.fromValues(
          theme.text.feedback.warning.base.r,
          theme.text.feedback.warning.base.g,
          theme.text.feedback.warning.base.b,
          0.6,
        )
      : theme.text.feedback.warning.base

  return (
    <Switch>
      <Match when={!props.done}>
        <box flexDirection="row">
          <Spinner color={fg()}>{props.title ? "Thinking: " + props.title : "Thinking"}</Spinner>
        </box>
      </Match>
      <Match when={true}>
        <text fg={fg()} wrapMode="none">
          <Show when={props.toggleable}>
            <span>{props.open ? "- " : "+ "}</span>
          </Show>
          <span>Thought</span>
          <Show when={props.title || props.duration}>
            <span>: </span>
          </Show>
          <Show when={props.title}>
            <span>{props.title}</span>
          </Show>
          <Show when={props.duration}>
            <span>
              {props.title ? " · " : ""}
              {props.duration}
            </span>
          </Show>
        </text>
      </Match>
    </Switch>
  )
}

export function TextPart(props: {
  last: boolean
  part: SessionMessageAssistantText
  partID: string
  message: SessionMessageAssistant
}) {
  const ctx = use()
  const theme = useTheme()
  const { currentSyntax: syntax } = useThemes()
  const plugins = usePlugin()
  const links = useSessionLinks()
  const math = useInlineMath()
  const find = useFindHighlight(() => ({
    messageID: props.message.id,
    partID: props.partID,
    text: props.part.text.trim(),
  }))
  return (
    <Show when={props.part.text.trim()}>
      <box paddingLeft={3} flexShrink={0}>
        {/* Configure custom nodes before parsing; apply content before streaming so completion keeps the final tokens. */}
        <markdown
          ref={(renderable) => {
            links(renderable)
            math(renderable)
            find(renderable)
          }}
          syntaxStyle={syntax()}
          renderBlock={plugins.markdown()}
          content={props.part.text.trim()}
          // The text is final once the provider response ends, even while tools in the same step still run.
          streaming={props.message.time.streamed === undefined && props.message.time.completed === undefined}
          tableOptions={{ style: "grid", cellPaddingX: 1, borderColor: theme.border.base }}
          conceal={ctx.markdownMode() === "rendered"}
          fg={theme.markdown.text}
          bg={ctx.raised?.() ? theme.background.raised.base : theme.background.base}
        />
      </box>
      <SessionMedia match={inPart(props.message.id, props.partID)} />
    </Show>
  )
}

// The gallery items `match` selects. A tile opens the viewer over the whole session's gallery at that item, while the
// transcript shows media.
export function SessionMedia(props: { match: (item: MediaItem) => boolean; paddingLeft?: number }) {
  const ctx = use()
  const media = useMedia()
  const gallery = () => ctx.media?.() ?? []
  const transcriptMedia = useTranscriptMedia()
  const items = createMemo(() => (transcriptMedia() ? gallery().filter(props.match) : []))
  const paddingLeft = () => props.paddingLeft ?? 3

  return (
    <Show when={items().length > 0}>
      <box flexShrink={0} paddingTop={1} paddingLeft={paddingLeft()} paddingRight={2} paddingBottom={1}>
        <MediaStrip
          items={items()}
          // The left border of a user message takes one more cell.
          width={ctx.width - paddingLeft() - 3}
          height={Math.max(4, Math.min(8, Math.floor(ctx.terminal.height / 4)))}
          onOpen={(index) => {
            const view = viewerMedia(gallery(), items()[index])
            media.openViewer(view.items, view.index)
          }}
        />
      </box>
    </Show>
  )
}

export function TimedRow(props: { time?: ExecutionTime; children: JSX.Element }) {
  return (
    <Show when={props.time} fallback={props.children}>
      {(time) => {
        const theme = useTheme()
        const [width, setWidth] = createSignal(0)
        return (
          <box flexDirection="row">
            <box maxWidth="100%" flexShrink={0}>
              {props.children}
            </box>
            {/* Only consume space left by the actual label, including any spinner and status badges. */}
            <box
              flexBasis={0}
              flexGrow={1}
              onSizeChange={function (this: BoxRenderable) {
                setWidth(this.width)
              }}
            >
              <Show when={executionTimestamp(time(), width() - 3)}>
                {(clock) => <text fg={theme.text.muted} wrapMode="none">{` · ${clock()}`}</text>}
              </Show>
            </box>
          </box>
        )
      }}
    </Show>
  )
}

export function InlineToolRow(props: {
  icon: string
  iconColor?: RGBA
  color?: RGBA
  errorColor?: RGBA
  failed?: boolean
  denied?: boolean
  error?: string
  errorExpanded?: boolean
  timestamp?: ExecutionTime
  complete: unknown
  pending: string
  failure?: string
  spinner?: boolean
  status?: JSX.Element
  children: JSX.Element
  onMouseOver?: () => void
  onMouseOut?: () => void
  onMouseUp?: (event: MouseEvent) => void
}) {
  const row = (
    <TimedRow time={props.timestamp}>
      <Switch>
        <Match when={props.spinner}>
          <Show when={props.status} fallback={<Spinner color={props.color} children={props.children} />}>
            {(status) => (
              <box flexDirection="row" gap={1}>
                <Spinner color={props.color} />
                <InlineToolLabel color={props.color} status={status()}>
                  {props.children}
                </InlineToolLabel>
              </box>
            )}
          </Show>
        </Match>
        <Match when={true}>
          <Show fallback={<Spinner color={props.color}>{props.pending}</Spinner>} when={props.complete || props.failed}>
            <box flexDirection="row">
              <text
                width={INLINE_TOOL_ICON_WIDTH}
                fg={props.failed ? props.errorColor : (props.iconColor ?? props.color)}
                attributes={props.denied ? TextAttributes.STRIKETHROUGH : undefined}
              >
                {props.icon}
              </text>
              <Show
                when={props.status}
                fallback={
                  <text
                    flexGrow={1}
                    fg={props.failed ? props.errorColor : props.color}
                    attributes={props.denied ? TextAttributes.STRIKETHROUGH : undefined}
                  >
                    {props.failed && !props.complete ? (props.failure ?? props.children) : props.children}
                  </text>
                }
              >
                {(status) => (
                  <InlineToolLabel
                    color={props.failed ? props.errorColor : props.color}
                    denied={props.denied}
                    status={status()}
                  >
                    {props.failed && !props.complete ? (props.failure ?? props.children) : props.children}
                  </InlineToolLabel>
                )}
              </Show>
            </box>
          </Show>
        </Match>
      </Switch>
    </TimedRow>
  )
  return (
    <box paddingLeft={3} onMouseOver={props.onMouseOver} onMouseOut={props.onMouseOut} onMouseUp={props.onMouseUp}>
      {row}
      <Show when={props.failed && props.errorExpanded}>
        <box paddingLeft={INLINE_TOOL_ICON_WIDTH}>
          <text fg={props.errorColor}>{props.error}</text>
        </box>
      </Show>
    </box>
  )
}

function InlineToolLabel(props: { color?: RGBA; denied?: boolean; status: JSX.Element; children: JSX.Element }) {
  return (
    <box flexDirection="row" flexWrap="wrap" columnGap={1} flexGrow={1}>
      <text
        maxWidth="100%"
        flexShrink={0}
        fg={props.color}
        attributes={props.denied ? TextAttributes.STRIKETHROUGH : undefined}
      >
        {props.children}
      </text>
      {props.status}
    </box>
  )
}

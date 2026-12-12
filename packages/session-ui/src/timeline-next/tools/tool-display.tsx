import type { SessionMessageAssistantTool } from "@opencode/client/promise"
import { useI18n } from "@opencode/ui/context/i18n"
import { createMemo, Match, Show, splitProps, Switch, type Component } from "solid-js"
import { Dynamic } from "solid-js/web"
import { GenericTool } from "../../components/basic-tool"
import { useData } from "../../context"
import { stoppedShell } from "../../tools/run-machine"
import {
  sessionLink,
  toolDisplayError,
  toolErrorSubtitle,
  toolInput,
  toolMetadata,
  ToolRegistry,
  type ToolProps,
} from "../../tools/tool-renderer"
import { ToolMcpApp } from "../../tools/mcp-app-view"
import { ToolResultImages, type ToolImage } from "../../tools/tool-result-images"
import { CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, repeatCountOf, splitToolNamespace } from "../codemode"
import { CodeModeLlmTool, CodeModeSearchTool, McpTool, RepeatBadge, RepeatedReadTool } from "./codemode-tools"
import { ErrorCard } from "./error-card"
import { GlobTool, GrepTool, ListTool, WebFetchTool, WebSearchTool } from "./explore"
import { PatchTool } from "./patch"
import { canViewExecuteCode, ExecuteCodeAction, ScriptTool } from "./script"
import { isCancelledSecretError, SecretRequestTool } from "../../tools/secret"
import { ShellTool } from "./shell"

/** The tools the New timeline draws its own way. Every other tool draws as it does in the current timeline. */
const tools = new Map<string, Component<ToolProps>>([
  ["list", ListTool],
  ["glob", GlobTool],
  ["grep", GrepTool],
  ["webfetch", WebFetchTool],
  ["websearch", WebSearchTool],
  ["shell", ShellTool],
  ["patch", PatchTool],
  ["execute", ScriptTool],
  [CODEMODE_SEARCH_TOOL, CodeModeSearchTool],
  [CODEMODE_LLM_TOOL, CodeModeLlmTool],
  ["request_secret", SecretRequestTool],
])

/**
 * One call. A call that failed shows as an error card. One the user stopped (`stopped`, from the rules) shows as one
 * that ran does, a shell saying it was stopped on its row. `tool` is the tool's current name, from the rules.
 */
export function ToolDisplay(
  props: ToolProps & {
    id: string
    error?: string
    stopped?: boolean
    /** Images the call returned. A group of calls shows its calls' images itself. */
    images?: readonly ToolImage[]
    /** Drawn inside a group, which shows the call's MCP App itself. */
    grouped?: boolean
    /** Flatten Code Mode scripts into native rows even when `full_codemode` is on. */
    flattenCodeMode?: boolean
    /** Parent `execute` tool that emitted this flattened row, used for the hover-only `</>` button. */
    sourceExecute?: SessionMessageAssistantTool
  },
) {
  const [local, toolProps] = splitProps(props, ["flattenCodeMode", "sourceExecute", "grouped"])
  const data = useData()
  const i18n = useI18n()

  if (toolProps.tool === "todowrite") return null

  const hideQuestion = () =>
    toolProps.tool === "question" && (toolProps.status === "streaming" || toolProps.status === "running")

  const flatExecuteBlock = () => data.flag("full_codemode") && !local.flattenCodeMode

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
  const scriptError = () => props.tool === "execute" && props.metadata.scriptError === true
  const error = createMemo(() => (scriptError() ? props.error : toolDisplayError(props)))
  const repeat = createMemo(() => repeatCountOf(props.metadata))
  const stopped = createMemo(() => stoppedShell({ ...props, metadata: toolMetadata(props.metadata) }))

  const ownsRepeat = () =>
    tools.has(props.tool) || splitToolNamespace(props.tool) !== undefined || (props.tool === "read" && !!repeat())

  const render = createMemo(
    () =>
      (toolProps.tool === "read" && repeat() ? RepeatedReadTool : undefined) ??
      (toolProps.tool === "execute" && flatExecuteBlock() ? undefined : tools.get(toolProps.tool)) ??
      (splitToolNamespace(toolProps.tool) ? McpTool : undefined) ??
      ToolRegistry.render(toolProps.tool) ??
      GenericTool,
  )

  const codeAction = () => {
    if (!local.flattenCodeMode) return undefined

    const source = local.sourceExecute

    if (toolProps.tool === "execute" && !scriptError()) return undefined

    if (!canViewExecuteCode(source)) return undefined

    return <ExecuteCodeAction tool={source} />
  }

  return (
    <Show when={!hideQuestion()}>
      <div data-component="tool-part-wrapper" data-timeline-part-id={toolProps.id}>
        <Switch>
          <Match when={stopped()}>
            {(stopped) => (
              <Dynamic component={render()} {...toolProps} output={stopped().output} action={codeAction()} />
            )}
          </Match>
          <Match when={toolProps.stopped}>
            {/* A call the user stopped ran rather than failed; a flat Execute block draws as one that finished. */}
            <Dynamic
              component={render()}
              {...toolProps}
              status={toolProps.tool === "execute" && flatExecuteBlock() ? "completed" : toolProps.status}
              error={undefined}
              metadata={
                toolProps.tool === "shell" || toolProps.tool === "execute"
                  ? { ...toolProps.metadata, interrupted: true }
                  : toolProps.metadata
              }
              action={codeAction()}
            />
          </Match>
          <Match when={error()}>
            {(error) => {
              if (toolProps.tool === "request_secret" && isCancelledSecretError(toolProps.metadata, error())) {
                return <SecretRequestTool {...toolProps} />
              }

              if (toolProps.tool === "question" && error().replace("Error: ", "").includes("dismissed this question")) {
                return (
                  <div style="width: 100%; display: flex; justify-content: flex-end;">
                    <span class="text-13-regular text-v2-text-text-faint cursor-default">
                      {i18n.t("ui.messagePart.questions.dismissed")}
                    </span>
                  </div>
                )
              }

              return (
                <ErrorCard
                  tool={toolProps.tool}
                  title={scriptError() ? i18n.t("ui.timeline.script.title") : undefined}
                  error={error()}
                  count={repeat()}
                  defaultOpen={toolProps.defaultOpen}
                  open={toolProps.open}
                  onOpenChange={toolProps.onOpenChange}
                  subtitle={taskSubtitle() ?? errorSubtitle()}
                  href={taskHref()}
                  action={codeAction()}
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
          <Match when={repeat() && !ownsRepeat()}>
            <div data-slot="codemode-repeated-row">
              <Dynamic component={render()} {...toolProps} action={codeAction()} />
              <RepeatBadge count={repeat()} />
            </div>
          </Match>
          <Match when={true}>
            <Dynamic component={render()} {...toolProps} action={codeAction()} />
          </Match>
        </Switch>
        <Show when={!local.grouped}>
          <ToolMcpApp {...toolProps} />
        </Show>
        <ToolResultImages images={toolProps.images ?? []} onContentRendered={toolProps.onContentRendered} />
      </div>
    </Show>
  )
}

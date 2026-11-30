import { Badge } from "@opencode/ui/badge"
import { useDialog } from "@opencode/ui/context/dialog"
import { type UiI18n, useI18n } from "@opencode/ui/context/i18n"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { Tooltip } from "@opencode/ui/tooltip"
import { createMemo, Show } from "solid-js"
import { BasicTool } from "../../components/basic-tool"
import { executeToolCallCount, executeToolOmittedCount } from "../../message/current-tool-state"
import { stripAnsi } from "../../tools/ansi"
import { ExecuteDetails, toolInput, type ToolProps } from "../../tools/tool-renderer"
import {
  CODEMODE_LLM_TOOL,
  CODEMODE_SEARCH_TOOL,
  collapseExecuteCallsFromMetadata,
  splitToolNamespace,
} from "../codemode"

/**
 * The New timeline's `Script` row, used when a Code Mode `execute` call stays unflattened
 * (0-call pure-JS scripts, streaming scripts, or > K fan-out loops).
 *
 * Shows a single clean row with a concise summary and a `</>` button to inspect the JS code
 * and return output / error inside the modal. Never dumps an inline Output row in the timeline.
 */
export function ScriptTool(props: ToolProps) {
  const i18n = useI18n()
  const dialog = useDialog()
  const pending = () => props.status === "streaming" || props.status === "running"
  const code = createMemo(() => (toolInput(props.input).code ?? "").trimEnd())

  const error = createMemo(() => {
    if (props.status !== "error" && props.metadata.error !== true) return undefined
    const fallback = i18n.t("ui.toolErrorCard.failed")
    const text = stripAnsi((props.status === "error" ? props.error : undefined) || props.output || fallback)

    return text.replace(/^Error:\s*/, "").trim() || fallback
  })

  const output = createMemo(() => {
    if (props.status !== "completed" || props.metadata.error === true) return ""
    const text = (props.output ?? "").trimEnd()

    return text && text !== "undefined" ? text : ""
  })

  const summary = createMemo(() => scriptSummary(props.metadata, props.status, i18n))
  const viewable = () => props.status !== "streaming" && !!code()

  const openDetails = () =>
    dialog.show(() => <ExecuteDetails code={code()} output={output()} error={error()} status={props.status} />)

  return (
    <div data-component="script-tool-row">
      <BasicTool
        {...props}
        icon="terminal"
        rail={false}
        compact
        hasContent={false}
        trigger={
          <div data-slot="basic-tool-tool-info-structured">
            <div data-slot="basic-tool-tool-info-main">
              <span data-slot="basic-tool-tool-title">
                <TextShimmer text={i18n.t("ui.timeline.script.title")} active={pending()} />
              </span>
              <Show when={summary()}>{(text) => <span data-slot="basic-tool-tool-subtitle">{text()}</span>}</Show>
              <Show when={error()}>
                <Badge variant="danger">{i18n.t("ui.toolErrorCard.failed")}</Badge>
              </Show>
            </div>
          </div>
        }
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
      />
    </div>
  )
}

function scriptSummary(metadata: ToolProps["metadata"], status: ToolProps["status"], i18n: UiI18n): string | undefined {
  if (metadata.jobID !== undefined || (status === "completed" && metadata.background === true))
    return i18n.t("ui.timeline.script.backgrounded")

  const omitted = executeToolOmittedCount(metadata)
  const total = executeToolCallCount(metadata) + omitted

  if (total === 0) return undefined
  if (omitted) return i18n.plural("ui.tool.execute.calls", total)

  const collapsed = collapseExecuteCallsFromMetadata(metadata)

  if (collapsed.length === 0) return i18n.plural("ui.tool.execute.calls", total)

  let reads = 0
  let searches = 0
  let commands = 0
  let modelCalls = 0
  let subagents = 0
  let edits = 0
  const namespaces = new Set<string>()

  collapsed.forEach((call) => {
    const n = call.count

    if (call.tool === "read") {
      reads += n

      return
    }

    if (call.tool === "glob" || call.tool === "grep" || call.tool === "list" || call.tool === CODEMODE_SEARCH_TOOL) {
      searches += n

      return
    }

    if (call.tool === "shell") {
      commands += n

      return
    }

    if (call.tool === CODEMODE_LLM_TOOL) {
      modelCalls += n

      return
    }

    if (call.tool === "subagent") {
      subagents += n

      return
    }

    if (call.tool === "edit" || call.tool === "write" || call.tool === "patch") {
      edits += n

      return
    }

    const ns = splitToolNamespace(call.tool)?.namespace

    if (ns) namespaces.add(ns)
  })

  const parts = [
    ...(reads > 0 ? [i18n.plural("ui.timeline.activity.reads", reads)] : []),
    ...(searches > 0 ? [i18n.plural("ui.timeline.activity.searches", searches)] : []),
    ...(commands > 0 ? [i18n.plural("ui.timeline.activity.commands", commands)] : []),
    ...(modelCalls > 0 ? [i18n.plural("ui.timeline.activity.modelCalls", modelCalls)] : []),
    ...(subagents > 0 ? [i18n.plural("ui.timeline.activity.subagents", subagents)] : []),
    ...(edits > 0 ? [i18n.plural("ui.timeline.activity.editedFiles", edits)] : []),
    ...[...namespaces],
  ]

  if (parts.length > 0) return parts.join(", ")

  return i18n.plural("ui.tool.execute.calls", total)
}

import type { SessionMessageAssistant, SessionMessageAssistantTool, SessionMessageUser } from "@opencode/client/promise"
import { Match, Switch, type ComponentProps } from "solid-js"
import type { SessionUserActions, SessionUserAttachmentReference, SessionUserComment } from "../actions"
import { AssistantReasoningContent, AssistantTextContent, CurrentUserMessageDisplay } from "./message-content"
import {
  CurrentContextToolGroup,
  CurrentFileToolGroup,
  CurrentReadToolGroup,
  ToolDisplay,
} from "../tools/tool-renderer"
import {
  currentToolError,
  currentToolImages,
  currentToolInput,
  currentToolMetadata,
  currentToolOutput,
} from "./current-tool-state"
import type { UserRun } from "../timeline/user-runs"
import type { TurnSources } from "../sources/sources"
import type { TurnMediaFiles } from "../media/turn-media"

export type { SessionUserActions, SessionUserAttachmentReference, SessionUserComment } from "../actions"

export { SessionShellMessage } from "../tools/tool-renderer"

export { currentContentDefaultOpen } from "./current-tool-state"

export function SessionUserMessage(props: {
  sessionID: string
  message: SessionMessageUser
  displayText?: string
  comments?: SessionUserComment[]
  references?: SessionUserAttachmentReference[]
  voice?: boolean
  historicalAgent: string
  historicalModel: SessionMessageAssistant["model"]
  actions?: SessionUserActions
  run?: UserRun
  /** The newest delivered prompt, whose revert undoes the last turn. */
  latest?: boolean
  runSnaps?: () => boolean
  runHovered?: boolean
  onMenuOpenChange?: (open: boolean) => void
  fold?: boolean
  showTimestamp?: boolean
  expanded?: boolean
  onExpandedChange?: (expanded: boolean) => void
}) {
  return (
    <CurrentUserMessageDisplay
      sessionID={props.sessionID}
      message={props.message}
      text={props.displayText ?? props.message.text}
      comments={props.comments}
      references={props.references}
      voice={props.voice}
      agent={props.historicalAgent}
      model={props.historicalModel}
      actions={props.actions}
      run={props.run}
      latest={props.latest}
      runSnaps={props.runSnaps}
      runHovered={props.runHovered}
      onMenuOpenChange={props.onMenuOpenChange}
      fold={props.fold}
      showTimestamp={props.showTimestamp}
      expanded={props.expanded}
      onExpandedChange={props.onExpandedChange}
    />
  )
}

export function SessionAssistantContent(props: {
  message: SessionMessageAssistant
  content: SessionMessageAssistant["content"][number]
  contentID: string
  showAssistantCopyPartID?: string | null
  keepCopyVisible?: boolean
  showTimestamp?: boolean
  turnDurationMs?: number | null
  turnTokensPerSecond?: number
  sources?: TurnSources
  onOpenSources?: () => void
  media?: TurnMediaFiles
  defaultOpen?: boolean
  reasoningDefaultOpen?: boolean
  toolOpen?: boolean
  onToolOpenChange?: (open: boolean) => void
  onContentRendered?: () => void
}) {
  return (
    <Switch>
      <Match when={props.content.type === "text" ? props.content : undefined}>
        {(content) => (
          <AssistantTextContent
            id={props.contentID}
            text={content().text}
            message={props.message}
            showCopy={props.showAssistantCopyPartID === props.contentID}
            keepCopyVisible={props.keepCopyVisible}
            showTimestamp={
              props.showTimestamp &&
              props.message.content.findLast((part) => part.type === "text" && !!part.text) === content()
            }
            turnDurationMs={props.turnDurationMs}
            turnTokensPerSecond={props.turnTokensPerSecond}
            sources={props.sources}
            onOpenSources={props.onOpenSources}
            media={props.media}
          />
        )}
      </Match>
      <Match when={props.content.type === "reasoning" ? props.content : undefined}>
        {(content) => (
          <AssistantReasoningContent
            id={props.contentID}
            content={content()}
            streaming={false}
            defaultOpen={props.reasoningDefaultOpen}
            open={props.toolOpen}
            onOpenChange={props.onToolOpenChange}
            onContentRendered={props.onContentRendered}
          />
        )}
      </Match>
      <Match when={props.content.type === "tool" ? props.content : undefined}>
        {(tool) => (
          <ToolDisplay
            id={props.contentID}
            tool={tool().name}
            input={currentToolInput(tool())}
            metadata={currentToolMetadata(tool())}
            output={currentToolOutput(tool())}
            images={currentToolImages(tool())}
            status={tool().state.status}
            error={currentToolError(tool())}
            defaultOpen={props.defaultOpen}
            open={props.toolOpen}
            onOpenChange={props.onToolOpenChange}
            deferContent
            virtualizeDiff={false}
            onContentRendered={props.onContentRendered}
          />
        )}
      </Match>
    </Switch>
  )
}

export function SessionContextToolGroup(props: ComponentProps<typeof CurrentContextToolGroup>) {
  return <CurrentContextToolGroup {...props} />
}

export function SessionReadToolGroup(props: ComponentProps<typeof CurrentReadToolGroup>) {
  return <CurrentReadToolGroup {...props} />
}

export function SessionFileToolGroup(props: {
  tools: SessionMessageAssistantTool[]
  fileOpen: (path: string) => boolean | undefined
  onFileOpenChange: (path: string, open: boolean) => void
  onSizeChange?: () => void
}) {
  return (
    <CurrentFileToolGroup
      tools={props.tools}
      fileOpen={props.fileOpen}
      onFileOpenChange={props.onFileOpenChange}
      onSizeChange={props.onSizeChange}
    />
  )
}

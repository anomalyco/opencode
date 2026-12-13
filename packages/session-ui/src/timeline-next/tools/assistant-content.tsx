import type { SessionMessageAssistant } from "@opencode/client/promise"
import { Match, Switch } from "solid-js"
import { AssistantTextContent } from "../../message/message-content"
import {
  currentToolError,
  currentToolImages,
  currentToolInput,
  currentToolMetadata,
  currentToolOutput,
} from "../../message/current-tool-state"
import type { TurnSources } from "../../sources/sources"
import { findSourceExecute } from "../codemode"
import { toolRule } from "../rules"
import { toolStopped } from "../../timeline/facts"
import { ThoughtRow } from "./thought"
import { ToolDisplay } from "./tool-display"
import type { TurnMediaFiles } from "../../media/turn-media"

/** One part of an assistant message on its own row: the agent's words, a thought, or a call. */
export function AssistantContent(props: {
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
  flattenCodeMode?: boolean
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
          <ThoughtRow
            parts={[{ ...content(), id: props.contentID }]}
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
            tool={toolRule(tool()).name}
            input={currentToolInput(tool())}
            metadata={currentToolMetadata(tool())}
            output={currentToolOutput(tool())}
            images={currentToolImages(tool())}
            status={tool().state.status}
            error={currentToolError(tool())}
            stopped={toolStopped(tool())}
            defaultOpen={props.defaultOpen}
            open={props.toolOpen}
            onOpenChange={props.onToolOpenChange}
            deferContent
            virtualizeDiff={false}
            onContentRendered={props.onContentRendered}
            flattenCodeMode={props.flattenCodeMode}
            sourceExecute={findSourceExecute(props.message.content, tool())}
          />
        )}
      </Match>
    </Switch>
  )
}

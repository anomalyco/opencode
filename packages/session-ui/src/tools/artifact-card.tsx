import { Button } from "@opencode/ui/button"
import { useI18n } from "@opencode/ui/context/i18n"
import { Icon } from "@opencode/ui/icon"
import { createMemo, For, Show } from "solid-js"
import type { SessionMessageAssistantTool } from "@opencode/client/promise"
import { useData } from "../context"
import { currentToolInput, currentToolMetadata } from "../message/current-tool-state"
import { toolArtifacts, type ToolArtifact } from "./artifact"
import type { ToolProps } from "./tool-renderer"

/** The artifacts a call published, each as a card under its row that opens it. */
export function ToolArtifacts(props: ToolProps) {
  const artifacts = createMemo(() => toolArtifacts(props))

  return <For each={artifacts()}>{(artifact) => <ArtifactCard artifact={artifact} />}</For>
}

/** The artifacts a group's calls published, under the group, as its MCP Apps are. */
export function GroupArtifacts(props: { tools: readonly SessionMessageAssistantTool[] }) {
  return (
    <For each={props.tools}>
      {(tool) => (
        <ToolArtifacts
          tool={tool.name}
          status={tool.state.status}
          input={currentToolInput(tool)}
          metadata={currentToolMetadata(tool)}
        />
      )}
    </For>
  )
}

function ArtifactCard(props: { artifact: ToolArtifact }) {
  const data = useData()
  const i18n = useI18n()
  // A local artifact's link is relative to the server, so only the session's browser can open it.
  const web = () => /^https?:\/\//i.test(props.artifact.url)

  const meta = () =>
    [
      props.artifact.visibility && i18n.t(`ui.artifact.${props.artifact.visibility}`),
      web() && new URL(props.artifact.url).host,
    ]
      .filter(Boolean)
      .join(" · ")

  return (
    <div data-component="artifact-card">
      <span data-slot="artifact-card-icon">
        <Icon name="globe" />
      </span>
      <span data-slot="artifact-card-text">
        <span data-slot="artifact-card-title">{props.artifact.title}</span>
        <Show when={meta()}>
          <span data-slot="artifact-card-meta">{meta()}</span>
        </Show>
      </span>
      {/* Opens in the session's browser, which also serves a local artifact's page, drawn there as the artifact. */}
      <Show
        when={data.openLink}
        fallback={
          <a
            data-component="button-v2"
            data-size="small"
            data-variant="neutral"
            href={props.artifact.url}
            target="_blank"
            rel="noreferrer"
          >
            {i18n.t("ui.artifact.open")}
          </a>
        }
      >
        {(openLink) => (
          <Button
            size="small"
            variant="neutral"
            onClick={() => {
              const url = props.artifact.url

              // The artifact viewer where the app has one, else as the session's other links, else the system browser.
              if (openLink()(url, "artifact") || openLink()(url)) return

              if (web()) data.openExternal?.(url)
            }}
          >
            {i18n.t("ui.artifact.open")}
          </Button>
        )}
      </Show>
      <Show when={web() && data.openExternal}>
        {(openExternal) => (
          <Button size="small" variant="ghost" icon="arrow-up-right" onClick={() => openExternal()(props.artifact.url)}>
            {i18n.t("ui.artifact.openExternal")}
          </Button>
        )}
      </Show>
    </div>
  )
}

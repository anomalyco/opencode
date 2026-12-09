import { CurrentSessionProviders } from "../lab/current-session-lab"
import { labDocument, labTool } from "../lab/current-session-scenarios"
import { ToolArtifacts } from "./artifact-card"
import { ToolDisplay } from "./tool-renderer"

export default {
  title: "OpenCode/Work/Artifact card",
  id: "artifact-card",
  component: ToolArtifacts,
}

const artifact = (input: { id: string; title: string; url: string; provider: string; visibility: string }) => ({
  ...input,
  entry: "index.html",
  time: { created: 1, updated: 1 },
})

const consoleReport = artifact({
  id: "art_q3report",
  title: "Q3 latency report",
  url: "https://opencode.ai/workspace/anomaly/artifacts/q3-latency-report",
  provider: "console",
  visibility: "private",
})

const localNotes = artifact({
  id: "art_localnotes",
  title: "Migration notes",
  url: "/api/experimental/artifacts/art_localnotes/view/index.html",
  provider: "local",
  visibility: "local",
})

const created = labTool(
  "artifact_created",
  "artifact_create",
  "completed",
  { title: consoleReport.title, directory: "report" },
  {
    output: `Published ${consoleReport.title} (${consoleReport.id} via console): ${consoleReport.url}`,
    metadata: { artifact: consoleReport },
  },
)

// A Code Mode script that published two artifacts and updated one of them: each shows once, at its latest.
const script = labTool(
  "artifact_script",
  "execute",
  "completed",
  { code: "await tools.opencode.artifact_create(...); await tools.opencode.artifact_update(...)" },
  {
    output: "Published both",
    metadata: {
      toolCalls: [
        { tool: "opencode.artifact_create", status: "completed", artifact: { ...consoleReport, title: "Draft" } },
        { tool: "opencode.artifact_create", status: "completed", artifact: localNotes },
        { tool: "opencode.artifact_update", status: "completed", artifact: consoleReport },
      ],
    },
  },
)

const Story = (props: { part: typeof created }) => (
  <section style={{ width: "100%", "max-width": "720px", padding: "24px" }}>
    <CurrentSessionProviders
      document={labDocument([props.part])}
      openExternal={(url) => window.open(url, "_blank", "noopener")}
    >
      <ToolDisplay
        id={props.part.id}
        tool={props.part.name}
        status="completed"
        input={props.part.state.input}
        output={
          props.part.state.status === "completed" && props.part.state.content[0].type === "text"
            ? props.part.state.content[0].text
            : ""
        }
        metadata={props.part.state.metadata ?? {}}
      />
    </CurrentSessionProviders>
  </section>
)

export const Created = { render: () => <Story part={created} /> }

export const CodeModeScript = { render: () => <Story part={script} /> }

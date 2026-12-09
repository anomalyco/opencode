import { describe, expect, test } from "bun:test"
import { toolArtifacts } from "./artifact"

const report = {
  id: "art_a",
  title: "Report",
  url: "https://opencode.ai/a",
  provider: "console",
  visibility: "private" as const,
}

describe("artifact cards", () => {
  test("read the artifact a finished call published", () => {
    expect(toolArtifacts({ tool: "artifact_create", status: "completed", metadata: { artifact: report } })).toEqual([
      report,
    ])
    expect(toolArtifacts({ tool: "artifact_create", status: "running", metadata: { artifact: report } })).toEqual([])
    expect(
      toolArtifacts({ tool: "artifact_create", status: "completed", metadata: { artifact: { id: "art_a" } } }),
    ).toEqual([])
    // A visibility from a newer server still shows the card.
    expect(
      toolArtifacts({
        tool: "artifact_create",
        status: "completed",
        metadata: { artifact: { ...report, visibility: "team" } },
      }),
    ).toEqual([{ id: "art_a", title: "Report", url: "https://opencode.ai/a", provider: "console" }])
  })

  test("show each artifact a script's calls published once, at its latest", () => {
    const notes = { id: "art_b", title: "Notes", url: "/api/experimental/artifacts/art_b/view/", provider: "local" }

    expect(
      toolArtifacts({
        tool: "execute",
        status: "running",
        metadata: {
          toolCalls: [
            { tool: "opencode.artifact_create", status: "completed", artifact: { ...report, title: "Draft" } },
            { tool: "opencode.artifact_create", status: "completed", artifact: notes },
            { tool: "opencode.artifact_update", status: "completed", artifact: report },
            { tool: "opencode.artifact_create", status: "running" },
          ],
        },
      }),
    ).toEqual([report, notes])
  })
})
